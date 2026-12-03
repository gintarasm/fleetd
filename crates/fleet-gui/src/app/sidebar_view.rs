//! The sidebar: vertical tabs, one per agent, grouped by project or
//! directory. (New agent and Clear exited live in the unified bar.)
//! A click shows the agent in the focused pane; ⌘-click and ⇧-click pick
//! rows for Send to Selected… (ADR 0083); a right-click opens the row's
//! native menu (`core::menus::row_menu`). Above the tabs, a filter
//! field and status filters; a click on a group's header collapses it
//! (issue #40, ADR 0060), and a right-click offers grouping by folder or
//! by git repository (ADR 0085). A row's second line shows its git
//! checkout and branch when the node reports one.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use fleet_client::names::name_of;
use fleet_proto::{AgentState, PendingSpawn};
use gpui::prelude::FluentBuilder;
use gpui::{
    Action, Context, Div, Entity, ExternalPaths, FocusHandle, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, canvas, div, px,
};

use super::agent_mark::{MARK_SLOT, agent_mark};
use super::controls::{self, ButtonKind, Tip};
use super::keymap::{DismissFinished, Kill, Remove, RemoveExited, Restart};
use super::question_view::{Click, QuestionClicks, QuestionView, question_block};
use super::status_dot::{dot_color, status_dot};
use super::tail_text::{head_text, tail_text};
use super::text_field::TextField;
use super::theme::{Theme, Typography};
use super::workspace::Workspace;
use crate::core::approval::pending_text;
use crate::core::finished::{
    Finish, FinishedEntry, FinishedList, FinishedPrefs, ago, badged, finish_of, first_link,
    link_label, note_without, result_note,
};
use crate::core::git;
use crate::core::icons::Icon;
use crate::core::kill::{AgentButtons, agent_buttons};
use crate::core::labels::{ChipTarget, chips_that_fit};
use crate::core::layout::MAX_PANES;
use crate::core::question::{Answered, ShownQuestion, Surface};
use crate::core::row_preview::{activity_line, row_meta};
use crate::core::session::AgentRow;
use crate::core::sidebar::ended;
pub use crate::core::sidebar::program_name;
use crate::core::sidebar::{SidebarGroup, StatusFilter, label_chips, program_and_id};
use crate::core::sidebar_tree::{Disclosure, RowLayout};
use crate::core::status::{AgentStatus, bell_tint, dot_fill};
use crate::core::style::{chrome, radius, space, text};

/// The state mark of a row: ● running, ○ exited `✕code`, `?` lost.
pub fn state_mark(row: &AgentRow) -> String {
    match row.info.state() {
        AgentState::Running => "●".to_owned(),
        AgentState::Exited => match row.info.exit_code {
            Some(code) => format!("○ ✕{code}"),
            None => "○".to_owned(),
        },
        AgentState::Lost | AgentState::Unspecified => "?".to_owned(),
    }
}

/// The state mark's tooltip: "Running", "Exited 2", "Lost".
pub fn state_tip(row: &AgentRow) -> String {
    match row.info.state() {
        AgentState::Running => "Running".to_owned(),
        AgentState::Exited => match row.info.exit_code {
            Some(code) => format!("Exited {code}"),
            None => "Exited".to_owned(),
        },
        AgentState::Lost | AgentState::Unspecified => "Lost".to_owned(),
    }
}

/// How a tab relates to the panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabMark {
    /// Shown in the focused pane: highlighted, with the accent bar.
    Focused,
    /// Shown in another pane: a subtle marker.
    Shown,
    None,
}

/// Each shown agent's [`TabMark`], one slot per pane: a frame's marks
/// without a heap map (#147).
#[derive(Clone, Copy, Debug)]
pub struct TabMarks {
    slots: [(u64, TabMark); MAX_PANES],
    len: usize,
}

impl Default for TabMarks {
    fn default() -> Self {
        Self {
            slots: [(0, TabMark::None); MAX_PANES],
            len: 0,
        }
    }
}

impl TabMarks {
    /// Marks `id`; [`TabMark::Focused`] wins over [`TabMark::Shown`] when
    /// the agent is in more than one pane.
    pub fn set(&mut self, id: u64, mark: TabMark) {
        if let Some(slot) = self.slots[..self.len].iter_mut().find(|(i, _)| *i == id) {
            if mark == TabMark::Focused {
                slot.1 = mark;
            }
        } else if self.len < MAX_PANES {
            self.slots[self.len] = (id, mark);
            self.len += 1;
        }
    }

    /// `id`'s mark; [`TabMark::None`] when no pane shows it.
    pub fn get(&self, id: u64) -> TabMark {
        self.slots[..self.len]
            .iter()
            .find(|(i, _)| *i == id)
            .map_or(TabMark::None, |(_, m)| *m)
    }
}

/// What the sidebar draws, gathered from the app state.
pub struct SidebarData<'a> {
    pub rows: &'a [AgentRow],
    /// Every agent, in every project: who asks in a spawn request.
    pub all_rows: &'a [AgentRow],
    pub now_ms: i64,
    /// OSC titles of agents shown in panes.
    pub titles: &'a HashMap<u64, String>,
    pub marks: TabMarks,
    /// Each non-shell agent's status (ADR 0042).
    pub statuses: &'a HashMap<u64, AgentStatus>,
    /// Agents that rang the bell unseen: their row is tinted.
    pub bells: &'a HashSet<u64>,
    pub reduce_motion: bool,
    /// `[gui] agent_emoji`: each row shows its agent's emoji, not its
    /// colour (ADR 0064).
    pub agent_emoji: bool,
    /// The groups to draw, filtered and collapsed (`core::sidebar::sidebar_groups`).
    pub groups: Vec<SidebarGroup>,
    pub filter_field: Entity<TextField>,
    pub status_filter: StatusFilter,
    /// The tabs' focus: a key typed while it has it goes to the filter.
    pub focus: FocusHandle,
    /// The keyboard row's ring, while the tabs have the focus (ADR 0172).
    pub ring: Option<SidebarRing>,
    /// The tabs' scroll, which follows the ring.
    pub scroll: CursorScroll,
    /// The rows picked with ⌘-click and ⇧-click (ADR 0083).
    pub selected: &'a [u64],
    /// Agents' spawns waiting for the user's approval (ADR 0079).
    pub pending: &'a [PendingSpawn],
    /// New children's highlight strength, 0 to 1 (ADR 0079).
    pub fresh: &'a HashMap<u64, f32>,
    /// Each agent's role chip text (ADR 0135).
    pub role_chips: &'a HashMap<u64, SharedString>,
    /// Each agent's open question, shown (ADRs 0078, 0190).
    pub questions: &'a HashMap<u64, Arc<ShownQuestion>>,
    /// The answers on their way (ADR 0190).
    pub answered: &'a Answered,
    /// The questions whose More was clicked, as `(agent, question)`.
    pub expanded: &'a HashSet<(u64, u64)>,
    /// What decides a badged finish (ADR 0194).
    pub finished_prefs: FinishedPrefs,
    /// Badged finishes the user dismissed.
    pub dismissed: &'a BTreeSet<u64>,
}

/// What has the sidebar's keyboard focus ring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarRing {
    Row(u64),
    /// The header of a collapsed group hiding the keyboard row.
    Group(String),
}

/// The tabs' scroll, and whether it has yet to follow a keyboard move.
/// Only a move scrolls, so scrolling by hand is left alone.
#[derive(Clone, Default)]
pub struct CursorScroll {
    handle: ScrollHandle,
    wanted: Rc<Cell<bool>>,
}

impl CursorScroll {
    /// The next frame brings the ringed element into view.
    pub fn request(&self) {
        self.wanted.set(true);
    }
}

/// The ring drawn over the keyboard row or header: a border, so nothing
/// moves. A wanted scroll to it happens once its bounds are known.
fn ring(selector: String, scroll: CursorScroll, theme: &Theme) -> Div {
    div()
        .debug_selector(move || selector.clone())
        .absolute()
        .inset_0()
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(radius::MD))
                .border_2()
                .border_color(theme.accent.opacity(0.7)),
        )
        // The element's own bounds, for the scroll.
        .child(
            canvas(
                move |bounds, window, cx| {
                    if !scroll.wanted.replace(false) {
                        return;
                    }
                    let view = scroll.handle.bounds();
                    let by = if bounds.top() < view.top() {
                        view.top() - bounds.top()
                    } else if bounds.bottom() > view.bottom() {
                        view.bottom() - bounds.bottom()
                    } else {
                        return;
                    };
                    let mut offset = scroll.handle.offset();
                    offset.y += by;
                    scroll.handle.set_offset(offset);
                    // This frame is already laid out: draw one more.
                    window.defer(cx, |window, _| window.refresh());
                },
                |_, _, _, _| {},
            )
            .size_full(),
        )
}

/// A tab's title: the agent's name (ADR 0052), else its OSC title if a
/// pane knows it, else the program.
pub fn tab_title(row: &AgentRow, titles: &HashMap<u64, String>) -> String {
    if let Some(name) = name_of(&row.info) {
        return name.to_owned();
    }
    titles
        .get(&row.info.id)
        .filter(|t| !t.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| program_name(&row.info.program))
}

pub fn render_sidebar(
    mut data: SidebarData<'_>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> impl IntoElement + use<> {
    let groups: Vec<_> = std::mem::take(&mut data.groups)
        .into_iter()
        .map(|group| render_group(group, &data, theme, cx))
        .collect();
    let empty = if data.rows.is_empty() {
        Some(("sidebar-empty", "No agents yet. Press ⌘N to start one."))
    } else if groups.is_empty() {
        Some(("sidebar-no-match", "No agents match."))
    } else {
        None
    };
    let empty = empty.map(|(selector, message)| {
        div()
            .debug_selector(move || selector.to_owned())
            .px(px(space::SM))
            .pt(px(space::MD))
            .type_style(text::CALLOUT)
            .text_color(theme.tertiary)
            .child(message)
    });
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(chrome::SIDEBAR_WIDTH))
        .h_full()
        .text_color(theme.text)
        .type_style(text::BODY)
        .child(render_filter(&data, theme, cx))
        .children(render_pending(
            data.pending,
            data.all_rows,
            data.titles,
            theme,
            cx,
        ))
        .child(
            div()
                .id("tabs")
                .debug_selector(|| "sidebar".to_owned())
                .track_focus(&data.focus)
                .track_scroll(&data.scroll.handle)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.focus_sidebar(window, cx)),
                )
                .on_key_down(cx.listener(Workspace::sidebar_key_down))
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .px(px(space::SM))
                .pb(px(space::SM))
                .overflow_y_scroll()
                .children(empty)
                .children(groups),
        )
}

/// Agents' spawns waiting for approval (ADR 0079): a card each, with who
/// asks, the command, its folder and labels, and Deny / Approve. Above the
/// agents, so a request is never scrolled out of sight.
/// The graph view shows the same block over the graph.
/// Who asks for spawn `p`: its parent's title, looked up in `rows` (every
/// agent, whichever project is shown).
pub fn pending_asker(
    rows: &[AgentRow],
    p: &fleet_proto::PendingSpawn,
    titles: &HashMap<u64, String>,
) -> Option<String> {
    rows.iter()
        .find(|r| r.info.id == p.parent)
        .map(|r| tab_title(r, titles))
}

pub fn render_pending(
    pending: &[PendingSpawn],
    rows: &[AgentRow],
    titles: &HashMap<u64, String>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> Option<Div> {
    if pending.is_empty() {
        return None;
    }
    let cards: Vec<_> = pending
        .iter()
        .map(|p| {
            let id = p.id;
            let asker = pending_asker(rows, p, titles);
            let t = pending_text(p, asker.as_deref());
            let labels = (!t.labels.is_empty()).then(|| {
                div()
                    .type_style(text::CAPTION)
                    .text_color(theme.tertiary)
                    .truncate()
                    .child(SharedString::from(t.labels.join("  ")))
            });
            div()
                .id(("pending-spawn", id))
                .debug_selector(move || format!("pending-spawn-{id}"))
                .flex()
                .flex_col()
                .gap(px(space::XXS))
                .p(px(space::SM))
                .rounded(px(radius::MD))
                .border_1()
                .border_color(theme.accent.opacity(0.6))
                .bg(theme.accent_wash)
                .child(
                    div()
                        .type_style(text::CAPTION)
                        .text_color(theme.secondary)
                        .child(SharedString::from(t.title)),
                )
                .child(
                    div()
                        .debug_selector(move || format!("pending-spawn-{id}-command"))
                        .type_style(text::SUBHEADLINE)
                        .text_color(theme.text)
                        .child(SharedString::from(t.command)),
                )
                .child(
                    div()
                        .type_style(text::CAPTION)
                        .text_color(theme.tertiary)
                        .child(tail_text(format!("in {}", t.cwd))),
                )
                .children(labels)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap(px(space::XS))
                        .pt(px(space::XXS))
                        .child(
                            controls::button(
                                ("pending-deny", id),
                                "Deny",
                                theme,
                                ButtonKind::Secondary,
                                true,
                            )
                            .debug_selector(move || format!("pending-spawn-{id}-deny"))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.decide_spawn(id, false, cx);
                                },
                            )),
                        )
                        .child(
                            controls::button(
                                ("pending-approve", id),
                                "Approve",
                                theme,
                                ButtonKind::Primary,
                                true,
                            )
                            .debug_selector(move || format!("pending-spawn-{id}-approve"))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.decide_spawn(id, true, cx);
                                },
                            )),
                        ),
                )
        })
        .collect();
    Some(
        div()
            .debug_selector(|| "pending-spawns".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(space::XS))
            .px(px(space::SM))
            .pt(px(space::SM))
            .child(
                div()
                    .px(px(space::XS))
                    .type_style(text::SECTION)
                    .text_color(theme.secondary)
                    .child("Spawn requests"),
            )
            .children(cards),
    )
}

/// The filter field and, under it, the status filters.
fn render_filter(
    data: &SidebarData<'_>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> impl IntoElement + use<> {
    let chips: Vec<_> = StatusFilter::ALL
        .into_iter()
        .map(|f| {
            let on = f == data.status_filter;
            div()
                .id(SharedString::from(format!("status-filter-{}", f.label())))
                .debug_selector(move || format!("status-filter-{}", f.label()))
                .px(px(space::XS + space::XXS))
                .py(px(space::XXS))
                .rounded(px(radius::SM))
                .type_style(text::CAPTION)
                .cursor_pointer()
                .text_color(if on { theme.text } else { theme.secondary })
                .when(on, |d| d.bg(theme.selected))
                .when(!on, |d| d.hover(|d| d.bg(theme.hover)))
                .child(f.label())
                .on_click(cx.listener(move |this, _, _, cx| this.set_status_filter(f, cx)))
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(space::XS))
        .px(px(space::SM))
        .pt(px(space::SM))
        .child(
            div()
                .debug_selector(|| "sidebar-filter".to_owned())
                .capture_key_down(cx.listener(Workspace::filter_capture_key_down))
                .on_key_down(cx.listener(Workspace::filter_key_down))
                .child(data.filter_field.clone()),
        )
        .child(div().flex().flex_row().gap(px(space::XXS)).children(chips))
}

/// A group's header (a click collapses or expands it), then its tabs.
fn render_group(
    mut group: SidebarGroup,
    data: &SidebarData<'_>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> impl IntoElement + use<> {
    let tabs: Vec<_> = group
        .agents
        .iter()
        .zip(
            group
                .layout
                .iter()
                .copied()
                .chain(std::iter::repeat(RowLayout::FLAT)),
        )
        .map(|(row, layout)| render_tab(row, layout, data, theme, cx))
        .collect();
    let finished = std::mem::take(&mut group.finished);
    let finished = (finished.count > 0)
        .then(|| render_finished(&group.title, group.finished_open, finished, data, theme, cx));
    let title = group.title.clone();
    let selector = format!("group-{}", group.title);
    let count = group.collapsed.then(|| {
        let selector = format!("group-count-{}", group.title);
        let exact = format!("{selector}-{}", group.count);
        div()
            .flex_none()
            .debug_selector(move || selector.clone())
            .child(
                div()
                    .debug_selector(move || exact.clone())
                    .type_style(text::CAPTION)
                    .text_color(theme.tertiary)
                    .child(SharedString::from(group.count.to_string())),
            )
    });
    let ringed =
        matches!(&data.ring, Some(SidebarRing::Group(t)) if *t == group.title).then(|| {
            let selector = format!("group-{}-focus", group.title);
            ring(selector, data.scroll.clone(), theme)
        });
    let header = div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::XS))
        .px(px(space::SM))
        .pt(px(space::MD))
        .pb(px(space::XS))
        .cursor_pointer()
        .type_style(text::SECTION)
        .text_color(theme.secondary)
        .child(
            div()
                .flex_none()
                .w(px(space::SM + space::XXS))
                .text_color(theme.tertiary)
                .child(if group.collapsed { "▸" } else { "▾" }),
        )
        .child(div().flex_1().min_w_0().child(tail_text(group.title)))
        .children(count)
        .children(ringed)
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(&title, cx)))
        // Group by folder or repository (ADR 0085).
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, _, _, cx| this.open_group_menu(cx)),
        );
    div()
        .flex()
        .flex_col()
        .gap(px(space::XXS))
        .child(header)
        .children(tabs)
        .children(finished)
}

/// A group's Finished list (ADR 0194): a header with the count and Clear,
/// then, while open, one compact line per finished agent under the live
/// agent that spawned it.
fn render_finished(
    title: &str,
    open: bool,
    list: FinishedList,
    data: &SidebarData<'_>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> Div {
    let toggle_title = title.to_owned();
    let selector = format!("finished-{title}");
    let count = list.count;
    let clear = controls::icon_button(
        SharedString::from(format!("finished-clear-{title}")),
        Icon::Trash,
        theme,
        true,
        Tip::new("Clear finished agents…"),
    )
    .debug_selector({
        let title = title.to_owned();
        move || format!("finished-{title}-clear")
    })
    .on_click(cx.listener(|_, _, window, cx| {
        // Not also the header's click.
        cx.stop_propagation();
        window.dispatch_action(Box::new(RemoveExited), cx);
    }));
    let header = div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::XS))
        .px(px(space::SM))
        .py(px(space::XXS))
        .rounded(px(radius::MD))
        .cursor_pointer()
        .type_style(text::CAPTION)
        .text_color(theme.tertiary)
        .hover(|s| s.bg(theme.hover))
        .child(
            div()
                .flex_none()
                .w(px(space::SM + space::XXS))
                .child(if open { "▾" } else { "▸" }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(SharedString::from(format!("Finished ({count})"))),
        )
        .child(clear)
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_finished(&toggle_title, cx)));
    let lines: Vec<gpui::AnyElement> = if open {
        list.owners
            .into_iter()
            .flat_map(|(owner, entries)| {
                let n = entries.iter().filter(|e| e.depth == 0).count();
                let owner_line = owner
                    .and_then(|o| data.all_rows.iter().find(|r| r.info.id == o))
                    .map(|r| {
                        let id = r.info.id;
                        div()
                            .debug_selector(move || format!("finished-owner-{id}"))
                            .pl(px(space::SM))
                            .pt(px(space::XXS))
                            .type_style(text::CAPTION)
                            .text_color(theme.tertiary)
                            .truncate()
                            .child(SharedString::from(format!(
                                "{} · {n} finished",
                                tab_title(r, data.titles)
                            )))
                            .into_any_element()
                    });
                owner_line.into_iter().chain(
                    entries
                        .into_iter()
                        .map(|e| finished_line(e, data, theme, cx)),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    div()
        .flex()
        .flex_col()
        .gap(px(space::XXS))
        .pt(px(space::XS))
        .child(header)
        .children(lines)
}

/// One finished agent: its mark, how it finished, name, role, how long
/// ago, and its last report's note with its link; a click peeks at it
/// (read-only, transient, ADR 0103).
fn finished_line(
    e: FinishedEntry,
    data: &SidebarData<'_>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> gpui::AnyElement {
    let id = e.row.info.id;
    let (glyph, color) = match e.finish {
        Finish::Clean => ("✓", theme.success),
        Finish::Unreported => ("!", theme.warning),
        Finish::Failed => ("✕", theme.danger),
    };
    let note = result_note(&e.row).to_owned();
    let link = first_link(&note).map(str::to_owned);
    let disclosure = (e.children > 0).then(|| {
        let open = e.open;
        let n = e.children;
        div()
            .id(("finished-disclose", id))
            .debug_selector(move || format!("finished-disclose-{id}"))
            .flex_none()
            .cursor_pointer()
            .child(SharedString::from(if open {
                "▾".to_owned()
            } else {
                format!("▸ {n}")
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_disclosure(id, open, cx);
                cx.stop_propagation();
            }))
    });
    let rest = match &link {
        Some(url) => note_without(&note, url),
        None => note,
    };
    let link_el = link.map(|url| {
        let shown = link_label(&url);
        div()
            .id(("finished-link", id))
            .debug_selector(move || format!("finished-{id}-link"))
            .flex_none()
            .max_w(px(chrome::SIDEBAR_WIDTH * 0.6))
            .truncate()
            .cursor_pointer()
            .text_color(theme.accent)
            .hover(|s| s.underline())
            .child(SharedString::from(shown))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_finished_link(&url, cx);
                cx.stop_propagation();
            }))
    });
    let role = data.role_chips.get(&id).cloned();
    div()
        .id(("finished", id))
        .debug_selector(move || format!("finished-{id}"))
        .flex()
        .flex_col()
        .px(px(space::SM))
        .py(px(space::XXS))
        .ml(px(TREE_INDENT * (e.depth as f32 + 1.0)))
        .rounded(px(radius::MD))
        .cursor_pointer()
        .type_style(text::CAPTION)
        .text_color(theme.tertiary)
        .hover(|s| s.bg(theme.hover))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::XS))
                .children(disclosure)
                .child(agent_mark(id, theme, data.agent_emoji))
                .child(
                    div()
                        .debug_selector(move || format!("finished-{id}-{glyph}"))
                        .flex_none()
                        .text_color(color)
                        .child(glyph),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .type_style(text::CALLOUT)
                        .text_color(theme.secondary)
                        .child(SharedString::from(tab_title(&e.row, data.titles))),
                )
                .children(role)
                .child(
                    div()
                        .flex_none()
                        .child(SharedString::from(ago(&e.row, data.now_ms))),
                ),
        )
        .when(!rest.is_empty() || link_el.is_some(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(space::XS))
                    .pl(px(MARK_SLOT + space::XS))
                    .children(link_el)
                    .when(!rest.is_empty(), |d| {
                        d.child(
                            div()
                                .debug_selector(move || format!("finished-{id}-note"))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(SharedString::from(rest)),
                        )
                    }),
            )
        })
        .on_click(cx.listener(move |this, _, window, cx| this.open_peek(id, window, cx)))
        .into_any_element()
}

fn render_tab(
    row: &AgentRow,
    layout: RowLayout,
    data: &SidebarData<'_>,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> impl IntoElement + use<> {
    let id = row.info.id;
    let state = row.info.state();
    let mark = data.marks.get(id);
    let running = state == AgentState::Running;
    let state_color = if running {
        theme.success
    } else {
        theme.tertiary
    };
    let title_color = if running { theme.text } else { theme.secondary };
    let status = data.statuses.get(&id).copied();
    let mark_el = match status {
        // A shell keeps its text mark.
        None => controls::with_tip(div().id("state-mark"), Tip::new(state_tip(row)), theme)
            .flex_none()
            .type_style(text::CAPTION)
            .text_color(state_color)
            .child(SharedString::from(state_mark(row)))
            .into_any_element(),
        // The exit code is on the right (`meta`).
        Some(s) => div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .debug_selector(move || format!("status-{id}-{}", s.label()))
            .child(status_dot(
                s,
                dot_fill(&row.info, s),
                theme,
                data.now_ms,
                data.reduce_motion,
            ))
            .into_any_element(),
    };
    let meta = row_meta(row, data.now_ms);
    let preview = activity_line(row, status);
    let rang = bell_tint(data.bells.contains(&id), status);
    let fresh = data.fresh.get(&id).copied().filter(|f| *f > 0.0);
    let picked = data.selected.contains(&id);
    let badge =
        finish_of(row).filter(|f| badged(*f, data.dismissed.contains(&id), data.finished_prefs));
    let mut buttons: Vec<RowButton> = match agent_buttons(true, ended(row)) {
        AgentButtons::None => Vec::new(),
        AgentButtons::Stop => vec![(
            "stop",
            Icon::Stop,
            Box::new(Kill { agent_id: id }),
            "Stop agent…",
        )],
        AgentButtons::RestartRemove => vec![
            (
                "restart",
                Icon::Restart,
                Box::new(Restart { agent_id: id }),
                "Restart agent",
            ),
            (
                "remove",
                Icon::Trash,
                Box::new(Remove { agent_id: id }),
                "Remove agent",
            ),
        ],
    };
    // A badged finish stays until dismissed (ADR 0194).
    if let Some(f) = badge {
        buttons.insert(
            0,
            (
                "dismiss",
                Icon::Check,
                Box::new(DismissFinished { agent_id: id }),
                match f {
                    Finish::Unreported => "Dismiss: ended without a report",
                    _ => "Dismiss the failure",
                },
            ),
        );
    }
    let children = layout.children;
    let compact = layout.compact();
    let disclosure = (layout.disclosure != Disclosure::Leaf).then(|| {
        let open = layout.disclosure == Disclosure::Open;
        // Folded: the most urgent status below bubbles up (ADR 0192).
        let below = layout.folded.map(|s| {
            div()
                .debug_selector(move || format!("disclose-{id}-{}", s.label()))
                .flex_none()
                .size(px(FOLDED_DOT))
                .rounded_full()
                .bg(dot_color(s, theme))
        });
        div()
            .id(("disclose", id))
            .debug_selector(move || format!("disclose-{id}"))
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(space::XXS))
            .cursor_pointer()
            .type_style(text::CAPTION)
            .text_color(theme.tertiary)
            .child(SharedString::from(if open {
                "▾".to_owned()
            } else {
                format!("▸ {children}")
            }))
            .children(below)
            .map(|d| {
                let tip = match (open, layout.folded) {
                    (true, _) => "Hide its children".to_owned(),
                    (false, Some(s)) => {
                        format!("Show its {children} children ({} below)", s.label())
                    }
                    (false, None) => format!("Show its {children} children"),
                };
                controls::with_tip(d, Tip::new(tip), theme)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_disclosure(id, open, cx);
                // Not also the row's click, which would focus a pane.
                cx.stop_propagation();
            }))
    });
    let role = data.role_chips.get(&id).cloned();
    // A helper's row is one line: its role sits after the name, in what
    // the name leaves (the chip is cut first: the buttons' room differs
    // from row to row, and the name tells the rows apart).
    let inline_role = compact.then(|| {
        div().flex().flex_1().min_w_0().overflow_hidden().children(
            role.clone()
                .map(|r| role_chip(id, r, theme, cx).flex_shrink().min_w_0()),
        )
    });
    let line1 = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::SM - space::XXS))
        .children(disclosure)
        .child(agent_mark(id, theme, data.agent_emoji))
        .child(mark_el)
        .child(
            div()
                .id(("agent-name", id))
                .debug_selector(move || format!("tab-{id}-name"))
                .map(|d| {
                    if compact {
                        d.flex_initial()
                    } else {
                        d.flex_1()
                    }
                })
                .min_w_0()
                .truncate()
                .when(compact, |d| d.type_style(text::CALLOUT))
                .text_color(if compact && running {
                    theme.secondary
                } else {
                    title_color
                })
                .when(mark == TabMark::Focused, |s| {
                    s.font_weight(gpui::FontWeight::MEDIUM)
                })
                .child(SharedString::from(tab_title(row, data.titles)))
                // A double-click renames; the row's click still shows it.
                .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                    if ev.click_count() == 2 {
                        this.open_rename(id, window, cx);
                        // Not also the row's click, which would focus a pane.
                        cx.stop_propagation();
                    }
                })),
        )
        .children(inline_role)
        .child({
            let shown = meta.text.clone();
            div()
                .relative()
                .flex_none()
                .flex()
                .justify_end()
                // Room for the buttons drawn over it.
                .min_w(px(chrome::ICON_BUTTON * buttons.len() as f32))
                .child(
                    div()
                        .type_style(text::CAPTION)
                        .text_color(if meta.failed {
                            theme.danger
                        } else {
                            theme.tertiary
                        })
                        .when(!buttons.is_empty(), |d| {
                            d.group_hover(ROW_GROUP, |s| s.invisible())
                        })
                        .debug_selector(move || format!("meta-{id}-{shown}"))
                        .child(SharedString::from(meta.text)),
                )
                .children(row_buttons(buttons, id, theme, cx))
        });
    // The git checkout and branch (ADR 0085), else `program · id`.
    let git = git::row_subtitle(&row.info);
    let line2 = (!compact).then(|| {
        div()
            .flex()
            .flex_row()
            .gap(px(space::XS))
            // Under the title: past the agent's mark and the status.
            .pl(px(ROW_INDENT))
            .type_style(text::SUBHEADLINE)
            .child(
                div()
                    .debug_selector(move || format!("tab-{id}-detail"))
                    .text_color(theme.tertiary)
                    .map(|d| match git {
                        // Long branch names give way to the last line, up to
                        // a point.
                        Some(git) => {
                            let shown = git.clone();
                            d.flex_shrink()
                                .min_w_0()
                                .max_w(px(chrome::SIDEBAR_WIDTH * 0.6))
                                .child(
                                    div()
                                        .debug_selector(move || format!("tab-{id}-git-{shown}"))
                                        .truncate()
                                        .child(SharedString::from(git)),
                                )
                        }
                        None => d
                            .flex_none()
                            .child(SharedString::from(program_and_id(&row.info))),
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(if running {
                        theme.secondary
                    } else {
                        theme.tertiary
                    })
                    .debug_selector({
                        let shown = preview.clone();
                        move || format!("preview-{id}-{shown}")
                    })
                    .child(head_text(preview)),
            )
    });
    let chips = label_chips(&row.info);
    // One line of chips: as many as fit, then "+N" (ADR 0162). Not on a
    // helper's compact row.
    let line3 = (!compact && (!chips.is_empty() || role.is_some())).then(|| {
        let lens: Vec<usize> = role
            .iter()
            .map(|r| r.chars().count())
            .chain(chips.iter().map(|(_, v)| v.chars().count()))
            .map(|l| l.min(CHIP_MAX_COLUMNS))
            .collect();
        let fit = chips_that_fit(&lens, chip_budget(layout.depth));
        let role_shown = role.is_some() && fit > 0;
        let labels_shown = fit - usize::from(role_shown);
        let rest: Vec<String> = role
            .iter()
            .filter(|_| !role_shown)
            .map(|r| ChipTarget::Role(r.to_string()).word())
            .chain(
                chips[labels_shown..]
                    .iter()
                    .map(|(k, v)| format!("{k}={v}")),
            )
            .collect();
        div()
            .flex()
            .flex_row()
            .overflow_hidden()
            .whitespace_nowrap()
            .gap(px(space::XXS))
            .pl(px(ROW_INDENT))
            .children(
                role.filter(|_| role_shown)
                    .map(|r| role_chip(id, r, theme, cx)),
            )
            .children(
                chips
                    .into_iter()
                    .take(labels_shown)
                    .map(|(k, v)| chip(id, k, v, theme, cx)),
            )
            .children((!rest.is_empty()).then(|| more_chip(id, rest, theme)))
    });
    // The agent's open question, with its choices as buttons (ADRs 0078,
    // 0190): shared strings, so nothing is allocated for it per frame.
    let question = data.questions.get(&id).map(|q| {
        let qid = q.id;
        let view = QuestionView {
            surface: Surface::Row,
            agent: id,
            q,
            sent: data.answered.pending(id, qid, data.now_ms).map(|s| &s.text),
            expanded: data.expanded.contains(&(id, qid)),
            keyed: data.ring == Some(SidebarRing::Row(id)),
        };
        let q = Arc::clone(q);
        let clicks = QuestionClicks {
            choice: |i| -> Click {
                let q = Arc::clone(&q);
                Box::new(cx.listener(move |this, _, _, cx| {
                    if let Some(c) = q.choices.get(i) {
                        this.answer_with(id, qid, c.label.to_string(), cx);
                    }
                    // Not also the row's click, which would focus a pane.
                    cx.stop_propagation();
                }))
            },
            reply: Box::new(cx.listener(move |this, _, window, cx| {
                this.open_answer(id, window, cx);
                cx.stop_propagation();
            })),
            more: Box::new(cx.listener(move |this, _, _, cx| {
                this.toggle_question_more(id, qid, cx);
                cx.stop_propagation();
            })),
        };
        question_block(view, theme, clicks).ml(px(ROW_INDENT))
    });
    let bar = div()
        .absolute()
        .left_0()
        .top(px(space::SM))
        .bottom(px(space::SM))
        .w(px(3.))
        .rounded(px(2.))
        .bg(match mark {
            TabMark::Focused => theme.accent,
            TabMark::Shown => theme.tertiary.opacity(0.6),
            TabMark::None => theme.tertiary.opacity(0.),
        });
    div()
        .id(("agent", id))
        .group(ROW_GROUP)
        .debug_selector(move || format!("tab-{id}"))
        .relative()
        .flex()
        .flex_col()
        .gap(px(space::XXS))
        .px(px(space::SM))
        .py(px(row_pad(compact)))
        .rounded(px(radius::MD))
        .cursor_pointer()
        // Children sit under their parent (ADR 0074), on its guide (ADR 0192).
        .ml(px(TREE_INDENT * layout.depth as f32))
        .children(tree_guides(id, layout, compact, theme))
        // An ancestor kept only for the filter's match.
        .when(layout.context, |s| s.opacity(0.55))
        .when(mark == TabMark::Focused, |s| s.bg(theme.selected))
        .when(rang && mark != TabMark::Focused, |s| {
            s.bg(theme.warning_tint)
        })
        // Spawned just now by another agent (ADR 0079): an accent tint
        // that fades.
        .when_some(fresh, |s, f| {
            s.debug_selector(move || format!("tab-{id}-new"))
                .bg(theme.accent_tint.opacity(f))
        })
        // Picked for Send to Selected…: an accent tint over the rest.
        .when(picked, |s| s.bg(theme.accent_tint))
        .hover(|s| s.bg(theme.hover))
        .active(|s| s.bg(theme.pressed))
        .child(bar)
        .child(line1)
        .children(line2)
        .children(line3)
        .children(question)
        .children(
            (data.ring == Some(SidebarRing::Row(id)))
                .then(|| ring(format!("tab-{id}-focus"), data.scroll.clone(), theme)),
        )
        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
            // A drag that ends on its own row is not a click.
            if this.pane_drag.is_click() {
                let m = ev.modifiers();
                this.row_click(id, m.platform, m.shift, window, cx);
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, _| {
                this.pane_drag.press_agent(id, ev.position);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _, _, cx| this.open_row_menu(id, cx)),
        )
        // Files from Finder: tinted while over the row (stronger than a
        // picked row's tint), typed into its agent when dropped (ADR 0081).
        .drag_over::<ExternalPaths>({
            let tint = theme.accent_strong;
            move |s, _, _, _| s.bg(tint)
        })
        .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
            this.drop_paths_on_agent(id, paths, cx);
        }))
}

/// A row's vertical padding: less on a helper's compact row.
fn row_pad(compact: bool) -> f32 {
    if compact {
        space::XXS + space::XXS
    } else {
        space::XS + space::XXS
    }
}

/// The tree guides left of a nested row (ADR 0192), in the indent its
/// ancestors leave: a line for each ancestor level that goes on below
/// this row, and the row's own elbow (├ or └) from its parent's line.
/// Drawn outside the row's box (negative offsets), over the gap above it,
/// so the lines join from row to row. Plain divs from the layout's bits:
/// nothing is allocated beyond the elements.
fn tree_guides(
    id: u64,
    layout: RowLayout,
    compact: bool,
    theme: &Theme,
) -> impl Iterator<Item = Div> + use<> {
    let color = theme.tertiary.opacity(GUIDE_OPACITY);
    let depth = layout.depth;
    // A guide's x for `level`, from this row's left edge.
    let x = move |level: usize| GUIDE_X + TREE_INDENT * (level as f32 - depth as f32);
    let elbow_y = row_pad(compact) + ELBOW_FROM_TOP;
    let line = move |left: f32| div().absolute().left(px(left)).w(px(GUIDE_WIDTH)).bg(color);
    let passing = (0..depth.saturating_sub(1))
        .filter(move |&l| layout.guide_at(l))
        .map(move |l| line(x(l)).top(px(-ROW_GAP)).bottom_0());
    let elbow = (depth > 0).then(|| {
        let own = x(depth - 1);
        let down = line(own)
            .debug_selector(move || format!("tab-{id}-elbow"))
            .top(px(-ROW_GAP))
            .map(|d| {
                if layout.last {
                    d.h(px(elbow_y + ROW_GAP))
                } else {
                    d.bottom_0()
                }
            });
        let across = div()
            .absolute()
            .left(px(own))
            .w(px(-own - ELBOW_GAP))
            .top(px(elbow_y))
            .h(px(GUIDE_WIDTH))
            .bg(color);
        [down, across]
    });
    passing.chain(elbow.into_iter().flatten())
}

/// Where a guide runs, from its ancestor row's left edge: in the gutter
/// before the row's content.
const GUIDE_X: f32 = space::XS;

/// A guide's stroke and strength: quiet, so it reads as structure.
const GUIDE_WIDTH: f32 = 1.0;
const GUIDE_OPACITY: f32 = 0.45;

/// The elbow meets the row's first line at its middle (a body line is 16
/// points high).
const ELBOW_FROM_TOP: f32 = 8.0;

/// The elbow stops short of the row's own box.
const ELBOW_GAP: f32 = 2.0;

/// The gap between rows (the group's `gap`), which the guides span.
const ROW_GAP: f32 = space::XXS;

/// The dot a folded parent shows for what is below it.
const FOLDED_DOT: f32 = 6.0;

/// Caption columns a row's chip line holds after its indent: an
/// estimate, as the chips are chosen before gpui lays the text out.
fn chip_budget(depth: usize) -> usize {
    let width = chrome::SIDEBAR_WIDTH - ROW_INDENT - 2.0 * space::SM - TREE_INDENT * depth as f32;
    (width.max(0.0) / CHIP_COLUMN) as usize
}

/// The width of a caption column, rounded up.
const CHIP_COLUMN: f32 = 6.5;

/// A chip is truncated at half the sidebar.
const CHIP_MAX_COLUMNS: usize = (chrome::SIDEBAR_WIDTH / 2.0 / CHIP_COLUMN) as usize;

/// What every chip does (ADR 0162): a plain click is the row's (shows the
/// agent; ⌘/⇧ pick rows); ⌥-click filters by it, a second ⌥-click takes
/// the filter out; a right-click opens its menu (Filter by, Copy).
fn chip_actions(
    el: gpui::Stateful<Div>,
    target: ChipTarget,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> gpui::Stateful<Div> {
    let menu_target = target.clone();
    let tip = Tip::new(target.tip());
    controls::with_tip(el, tip, theme)
        .cursor_pointer()
        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
            if ev.modifiers().alt {
                this.filter_by_chip(&target, cx);
                // Not also the row's click, which would show the agent.
                cx.stop_propagation();
            }
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _, _, cx| {
                // Not the row's menu.
                cx.stop_propagation();
                this.open_chip_menu(menu_target.clone(), cx);
            }),
        )
}

/// The "+N" chip after the chips that fit: its tooltip lists the rest; a
/// click is the row's.
fn more_chip(id: u64, rest: Vec<String>, theme: &Theme) -> impl IntoElement + use<> {
    let n = rest.len();
    controls::with_tip(
        div().id(("tab-chip-more", id)),
        Tip::new(rest.join("\n")),
        theme,
    )
    .debug_selector(move || format!("tab-{id}-chip-more"))
    .flex_none()
    .px(px(space::XS))
    .rounded(px(radius::SM))
    .type_style(text::CAPTION)
    .text_color(theme.tertiary)
    .child(
        div()
            .debug_selector(move || format!("tab-{id}-chip-more-{n}"))
            .child(SharedString::from(format!("+{n}"))),
    )
}

/// A label chip: the value, with `key=value` as its tooltip; see
/// [`chip_actions`].
fn chip(
    id: u64,
    key: String,
    value: String,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> impl IntoElement + use<> {
    let hover_theme = *theme;
    let selector = format!("tab-{id}-chip-{key}");
    let el = div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex_none()
        .px(px(space::XS))
        .rounded(px(radius::SM))
        .bg(theme.hover)
        .type_style(text::CAPTION)
        .text_color(theme.secondary)
        .max_w(px(chrome::SIDEBAR_WIDTH / 2.0))
        .truncate()
        .hover(move |s| s.bg(hover_theme.pressed).text_color(hover_theme.text))
        .child(SharedString::from(value.clone()));
    chip_actions(el, ChipTarget::Label { key, value }, theme, cx)
}

/// An agent's role (its `fleet.role`, ADR 0135) as a chip, in the accent
/// and apart from the user's label chips; see [`chip_actions`]. The text
/// is made when the list changes ([`AppState::role_chips`]); the tooltip
/// only on hover.
fn role_chip(
    id: u64,
    role: SharedString,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> gpui::Stateful<Div> {
    let target = ChipTarget::Role(role.to_string());
    let el = div()
        .id(("tab-role", id))
        .debug_selector(move || format!("tab-{id}-role"))
        .px(px(space::XS))
        .rounded(px(radius::SM))
        .border_1()
        .border_color(theme.accent.opacity(0.5))
        .bg(theme.accent_tint)
        .type_style(text::CAPTION)
        .text_color(theme.accent)
        .max_w(px(chrome::SIDEBAR_WIDTH / 2.0))
        .flex_none()
        .truncate()
        .child(role);
    chip_actions(el, target, theme, cx)
}

/// Where a row's second and third lines start: under the title, past
/// the agent's mark and the status.
const ROW_INDENT: f32 = MARK_SLOT + space::SM - space::XXS + space::LG;

/// How far each level of the tree moves a row to the right.
const TREE_INDENT: f32 = space::MD;

/// A row's hover group (its agent buttons show on hover).
const ROW_GROUP: &str = "agent-row";

/// A button on a row: its id, icon, the action it dispatches and its
/// tooltip.
type RowButton = (&'static str, Icon, Box<dyn Action>, &'static str);

/// The row's buttons, over its "since" (hidden meanwhile), invisible and
/// not clickable until the row is hovered.
fn row_buttons(
    buttons: Vec<RowButton>,
    agent_id: u64,
    theme: &Theme,
    cx: &Context<Workspace>,
) -> Option<Div> {
    if buttons.is_empty() {
        return None;
    }
    let buttons = buttons.into_iter().map(|(name, icon, action, tip)| {
        controls::icon_button(name, icon, theme, true, Tip::new(tip))
            .debug_selector(move || format!("tab-{agent_id}-{name}"))
            .invisible()
            .group_hover(ROW_GROUP, |s| s.visible())
            .on_click(cx.listener(move |_, _, window, cx| {
                // The row's own click (show the agent) does not run.
                cx.stop_propagation();
                window.dispatch_action(action.boxed_clone(), cx);
            }))
    });
    Some(
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .flex()
            .flex_row()
            .items_center()
            .children(buttons),
    )
}

#[cfg(test)]
mod tests {
    use super::{program_name, state_mark, state_tip};
    use crate::core::session::AgentRow;
    use fleet_proto::{AgentInfo, AgentState};

    fn row(state: AgentState, code: Option<i32>) -> AgentRow {
        let mut info = AgentInfo {
            exit_code: code,
            ..Default::default()
        };
        info.set_state(state);
        AgentRow {
            info,
            last_line: String::new(),
            last_output_unix_ms: None,
        }
    }

    #[test]
    fn marks_and_names() {
        assert_eq!(state_mark(&row(AgentState::Running, None)), "●");
        assert_eq!(state_mark(&row(AgentState::Exited, Some(2))), "○ ✕2");
        assert_eq!(state_mark(&row(AgentState::Lost, None)), "?");
        assert_eq!(state_tip(&row(AgentState::Running, None)), "Running");
        assert_eq!(state_tip(&row(AgentState::Exited, Some(2))), "Exited 2");
        assert_eq!(state_tip(&row(AgentState::Exited, None)), "Exited");
        assert_eq!(state_tip(&row(AgentState::Lost, None)), "Lost");
        assert_eq!(program_name("/bin/sh"), "sh");
        assert_eq!(program_name("claude"), "claude");
    }
}
