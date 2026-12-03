//! The graph view (⌘⇧G; spec §7, ADR 0073): the spawned-by tree of every
//! agent, full window, in place of the sidebar and panes.
//!
//! Cards are ordinary gpui elements, absolutely positioned, built only for
//! those in the viewport. One `canvas` paints the boxes and every edge.
//! The layout ([`crate::core::graph_layout`]) is computed again only when
//! its [`Signature`] changes (the tree, collapse, filter result), never on
//! activity; activity redraws the cards in view only.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use fleet_client::tree::Tree;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext, BorderStyle, Bounds, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, PathBuilder, Pixels, Point, PromptButton,
    PromptLevel, Render, ScrollDelta, ScrollWheelEvent, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Window, canvas, div, point, px, quad,
};

use super::app_state::AppState;
use super::controls::{self, Tip, with_tip};
use super::graph_lines::{self, GraphLines};
use super::graph_panel::PanelSlot;
use super::icons;
use super::keymap::{OpenAgentPanel, OpenInMainView, ToggleChildren};
use super::sidebar_view::tab_title;
use super::status_dot::dot_color;
use super::text_field::TextField;
use super::theme::{Theme, Typography};
use crate::core::graph::{
    CardContent, CardDot, DotFill, card_content, filter_shown, git_root_with, project_title,
    removable, remove_question, stop_order, stop_question, tree_by_id, tree_of,
};
use crate::core::graph_layout::{
    BoxKind, Card, GraphLayout, LayoutInput, Signature, Step, Viewport, ZOOM_STEP, layout, step,
};
use crate::core::graph_panel::{GraphEscape, graph_escape};
use crate::core::icons::Icon;
use crate::core::layout::Rect;
use crate::core::peek::{HOVER_HOLD, HoverHold};
use crate::core::session::AgentRow;
use crate::core::sidebar::ended;
use crate::core::status::status_tip;
use crate::core::style::{chrome, radius, space, text};
use crate::core::target::Target;
use crate::core::zoom::Zoom;

/// Key context of the graph.
pub const GRAPH_CONTEXT: &str = "Graph";
/// The strip above the graph (filter field, hints).
const HEADER_HEIGHT: f32 = 44.0;
/// Below this zoom a card shows its name and dot only.
const COMPACT_ZOOM: f32 = 0.6;
/// A scroll with ⌘ or ⌃ held zooms by `exp(-dy * this)`.
const SCROLL_ZOOM: f32 = 0.01;

/// What the graph asks the workspace to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphEvent {
    /// ⏎ or a click: back to the panes with this agent focused.
    Open(u64),
    /// Esc: back to the panes.
    Close,
    /// Reply… on a card with a question: the Answer sheet, in the graph
    /// (ADR 0078).
    Answer(u64),
    /// The pointer rested on a card: peek at its agent (ADR 0103).
    Peek(u64),
    /// A card's right-click, or the terminal panel's Actions…: the
    /// agent's row menu (ADR 0094, 0105).
    Menu(u64),
}

pub struct GraphView {
    app: Entity<AppState>,
    focus: FocusHandle,
    pub(super) filter: Entity<TextField>,
    /// Each agent's children folded away as finished (ADR 0194).
    finished: HashMap<u64, usize>,
    /// Agents whose children are hidden (for the session).
    collapsed: HashSet<u64>,
    selected: Option<u64>,
    viewport: Viewport,
    /// Where the graph area was last painted (window coordinates).
    area: Rc<Cell<Bounds<Pixels>>>,
    layout: Rc<GraphLayout>,
    signature: Option<Signature>,
    /// The forest the layout was built from.
    forest: Rc<Tree>,
    /// Each agent's project, as of the last layout.
    projects: HashMap<u64, String>,
    /// Git roots found for a cwd (local target only).
    git_roots: HashMap<String, Option<String>>,
    /// A background drag: the last mouse position.
    drag: Option<Point<Pixels>>,
    /// Layouts computed so far (tests check activity does not lay out).
    pub(super) layouts: usize,
    /// The cards the last frame built (tests check culling).
    pub(super) built: Vec<u64>,
    /// Redraws while a new child's highlight shows (ADR 0079).
    new_child_timer: controls::RedrawTimer,
    /// The card the pointer rests on, and the timer that peeks at it.
    hover: HoverHold,
    hover_timer: Option<gpui::Task<()>>,
    /// The terminal panel (ADR 0105; `graph_panel.rs`).
    pub(super) panel: PanelSlot,
    /// Message lines: routes, hover, tooltip (ADR 0106).
    lines: GraphLines,
    _subs: Vec<Subscription>,
}

impl EventEmitter<GraphEvent> for GraphView {}

impl GraphView {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextField::new(String::new(), "Filter (name, status, label)", cx));
        let subs = vec![
            cx.observe(&filter, |_, _, cx| cx.notify()),
            cx.observe(&app, |_, _, cx| cx.notify()),
        ];
        GraphView {
            panel: PanelSlot::new(app.clone()),
            app,
            focus: cx.focus_handle(),
            filter,
            finished: HashMap::new(),
            collapsed: HashSet::new(),
            selected: None,
            viewport: Viewport::default(),
            area: Rc::new(Cell::new(Bounds::default())),
            layout: Rc::default(),
            signature: None,
            forest: Rc::default(),
            projects: HashMap::new(),
            git_roots: HashMap::new(),
            drag: None,
            layouts: 0,
            built: Vec::new(),
            new_child_timer: controls::RedrawTimer::default(),
            hover: HoverHold::default(),
            hover_timer: None,
            lines: GraphLines::default(),
            _subs: subs,
        }
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    pub fn selected(&self) -> Option<u64> {
        self.selected
    }

    pub fn layout(&self) -> &GraphLayout {
        &self.layout
    }

    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    /// The message line under the pointer: its pair `(a, b)`, `a < b`.
    pub fn hovered_line(&self) -> Option<(u64, u64)> {
        self.lines.hovered_line()
    }

    /// The nearest `.git` above `cwd`, looked up once per cwd and only for
    /// a local fleetd (a remote one's files are not on this Mac).
    fn git_root(&mut self, cwd: &str, local: bool) -> Option<String> {
        if !local {
            return None;
        }
        self.git_roots
            .entry(cwd.to_owned())
            .or_insert_with(|| git_root_with(cwd, &|p: &Path| p.exists()))
            .clone()
    }

    /// Lays out again if the tree, collapse or filter result changed.
    fn refresh_layout(&mut self, cx: &App) {
        let app = self.app.read(cx);
        // A project's view shows its trees only (projects spec §4).
        let mut rows = app.shown_agents().to_vec();
        // Finished agents fold away here as in the sidebar (ADR 0194):
        // their parent's card counts them. A typed filter shows them all,
        // as the sidebar's does.
        let query = self.filter.read(cx).text().to_owned();
        let finishing = app.finishing(0);
        let folds = if query.trim().is_empty() {
            crate::core::finished::Folds::of(
                finishing.all,
                &|id| finishing.dismissed.contains(&id),
                finishing.prefs,
            )
        } else {
            crate::core::finished::Folds::with(&[], Default::default())
        };
        self.finished = folds.finished_children(super::workspace::now_ms());
        if !folds.gone.is_empty() {
            rows.retain(|r| !folds.gone.contains(&r.info.id));
        }
        let local = *app.target() == Target::Local;
        let home = app.home.clone();
        let machine = machine_title(app.target());
        let titles = app.titles.clone();
        let statuses = app.statuses.clone();
        let forest = match super::bench::synthetic_parents(&rows) {
            Some(nodes) => tree_by_id(nodes),
            None => tree_of(&rows),
        };
        let mut projects = HashMap::with_capacity(rows.len());
        for r in &rows {
            // A named project's box first (`project_of`), else ADR 0073's
            // label, git root or folder.
            let title = match app.membership().project_of(r.info.id) {
                Some(p) => p.to_owned(),
                None => {
                    let root = self.git_root(&r.info.cwd, local);
                    project_title(&r.info, &home, &|_| root.clone())
                }
            };
            projects.insert(r.info.id, title);
        }
        let shown = filter_shown(
            &forest,
            &rows,
            &query,
            &home,
            &|r| tab_title(r, &titles),
            &|id| statuses.get(&id).map(|s| s.label()),
        );
        // A tree goes in its root's project box.
        let project = |id: u64| {
            projects
                .get(&forest.root_of(id))
                .cloned()
                .unwrap_or_default()
        };
        let sig = Signature::new(&machine, &forest, &project, &self.collapsed, shown.as_ref());
        if self.signature.as_ref() != Some(&sig) {
            self.layout = Rc::new(layout(&LayoutInput {
                forest: &forest,
                machine: &machine,
                project: &project,
                collapsed: &self.collapsed,
                shown: shown.as_ref(),
            }));
            self.signature = Some(sig);
            self.forest = Rc::new(forest);
            self.layouts += 1;
        }
        self.projects = projects;
        if self
            .selected
            .is_none_or(|id| self.layout.card(id).is_none())
        {
            self.selected = self.layout.cards.first().map(|c| c.id);
        }
    }

    /// The graph area's size: as last painted, else the window below the
    /// bar and the header.
    fn area_size(&self, window: &Window) -> (f32, f32) {
        let b = self.area.get();
        if b.size.width > px(0.) && b.size.height > px(0.) {
            return (f32::from(b.size.width), f32::from(b.size.height));
        }
        let v = window.viewport_size();
        (
            f32::from(v.width),
            (f32::from(v.height) - chrome::BAR_HEIGHT - HEADER_HEIGHT).max(0.0),
        )
    }

    fn select(&mut self, id: u64, window: &Window, cx: &mut Context<Self>) {
        self.selected = Some(id);
        if let Some(card) = self.layout.card(id) {
            let size = self.area_size(window);
            self.viewport.reveal(&card.rect, size);
        }
        self.panel_follow(cx);
        cx.notify();
    }

    fn step(&mut self, dir: Step, window: &Window, cx: &mut Context<Self>) {
        let next = match self.selected {
            Some(at) => step(&self.layout, at, dir),
            None => self.layout.cards.first().map(|c| c.id),
        };
        if let Some(id) = next {
            self.select(id, window, cx);
        }
    }

    /// C: hides or shows the selected agent's children.
    pub fn toggle_collapse(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        if self.forest.children(id).is_empty() {
            return;
        }
        if !self.collapsed.remove(&id) {
            self.collapsed.insert(id);
        }
        cx.notify();
    }

    fn rows_by_id(&self, cx: &App) -> HashMap<u64, AgentRow> {
        self.app
            .read(cx)
            .agents
            .iter()
            .map(|r| (r.info.id, r.clone()))
            .collect()
    }

    fn name_of(&self, id: u64, cx: &App) -> String {
        let app = self.app.read(cx);
        app.agents
            .iter()
            .find(|r| r.info.id == id)
            .map_or_else(|| format!("agent {id}"), |r| tab_title(r, &app.titles))
    }

    /// ⌫: stops the selected agent's subtree after asking: a `KillAgent`
    /// per running agent, deepest first (ADR 0071's escalation applies to
    /// each).
    pub fn stop_subtree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.selected else { return };
        let rows = self.rows_by_id(cx);
        let running = |id: u64| rows.get(&id).is_some_and(|r| !ended(r));
        let ids = stop_order(&self.forest, root, &running);
        if ids.is_empty() {
            return;
        }
        let question = stop_question(&self.name_of(root, cx), ids.len());
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            Some("Each is stopped, deepest first. Ended agents stay until removed."),
            &[PromptButton::new("Stop"), PromptButton::cancel("Cancel")],
            cx,
        );
        let app = self.app.clone();
        cx.spawn(async move |_, cx| {
            if answer.await == Ok(0) {
                let _ = app.update(cx, |a, _| {
                    for id in ids {
                        a.kill(id);
                    }
                });
            }
        })
        .detach();
    }

    /// ⇧⌫: removes the selected subtree when everything in it has ended
    /// (asking first when it is more than one agent).
    pub fn remove_subtree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.selected else { return };
        let rows = self.rows_by_id(cx);
        let is_ended = |id: u64| rows.get(&id).is_some_and(ended);
        let Some(ids) = removable(&self.forest, root, &is_ended) else {
            return;
        };
        let app = self.app.clone();
        match remove_question(&self.name_of(root, cx), ids.len()) {
            None => app.read(cx).forget_many(ids),
            Some(question) => {
                let answer = window.prompt(
                    PromptLevel::Warning,
                    &question,
                    Some("Their history and scrollback are deleted."),
                    &[PromptButton::new("Remove"), PromptButton::cancel("Cancel")],
                    cx,
                );
                cx.spawn(async move |_, cx| {
                    if answer.await == Ok(0) {
                        let _ = app.update(cx, |a, _| a.forget_many(ids));
                    }
                })
                .detach();
            }
        }
    }

    /// ⌘+ / ⌘− / ⌘0 while the graph is shown, about the area's centre.
    pub fn zoom(&mut self, zoom: Zoom, window: &Window, cx: &mut Context<Self>) {
        let (w, h) = self.area_size(window);
        let centre = (w / 2.0, h / 2.0);
        let factor = match zoom {
            Zoom::In => ZOOM_STEP,
            Zoom::Out => 1.0 / ZOOM_STEP,
            Zoom::Reset => 1.0 / self.viewport.zoom,
        };
        self.zoom_at(centre, factor, window, cx);
    }

    /// A pinch (`factor` > 1 zooms in) at `at`, window coordinates.
    pub fn magnify(
        &mut self,
        at: Point<Pixels>,
        factor: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let local = self.to_area(at);
        self.zoom_at(local, factor, window, cx);
    }

    fn zoom_at(&mut self, at: (f32, f32), factor: f32, window: &Window, cx: &mut Context<Self>) {
        self.viewport.zoom_at(at, factor);
        let size = self.area_size(window);
        self.viewport
            .clamp((self.layout.width, self.layout.height), size);
        cx.notify();
    }

    fn to_area(&self, p: Point<Pixels>) -> (f32, f32) {
        let o = self.area.get().origin;
        (f32::from(p.x - o.x), f32::from(p.y - o.y))
    }

    /// The pointer entered or left card `id`: once it rests there for
    /// [`HOVER_HOLD`] (no button held), the graph asks for a peek.
    fn card_hover(&mut self, id: u64, hovered: bool, cx: &mut Context<Self>) {
        if !hovered {
            self.hover.leave(id);
            return;
        }
        if self.drag.is_some() {
            return;
        }
        let Some(token) = self.hover.enter(id) else {
            return;
        };
        self.hover_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_HOLD).await;
            let _ = this.update(cx, |this, cx| {
                if this.drag.is_none()
                    && let Some(id) = this.hover.fire(token)
                {
                    cx.emit(GraphEvent::Peek(id));
                }
            });
        }));
    }

    fn open(&mut self, id: u64, cx: &mut Context<Self>) {
        self.hover.cancel();
        self.selected = Some(id);
        cx.emit(GraphEvent::Open(id));
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        if m.platform || m.control || m.alt || !self.focus.is_focused(window) {
            return;
        }
        let key = ev.keystroke.key.as_str();
        match (key, m.shift) {
            ("left", _) => self.step(Step::Left, window, cx),
            ("right", _) => self.step(Step::Right, window, cx),
            ("up", _) => self.step(Step::Up, window, cx),
            ("down", _) => self.step(Step::Down, window, cx),
            ("backspace", false) | ("delete", false) => self.stop_subtree(window, cx),
            ("backspace", true) | ("delete", true) => self.remove_subtree(window, cx),
            ("/", _) => window.focus(self.filter.read(cx).focus_handle()),
            ("escape", _) => {
                let filter_empty = self.filter.read(cx).text().is_empty();
                match graph_escape(self.panel.is_open(), filter_empty) {
                    GraphEscape::ClosePanel => self.close_panel(window, cx),
                    GraphEscape::ClearFilter => self
                        .filter
                        .update(cx, |f, cx| f.set_text(String::new(), cx)),
                    GraphEscape::Leave => cx.emit(GraphEvent::Close),
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// In the filter: Esc clears it (then gives the keys back to the
    /// graph), ⏎ goes back to the graph on the first match.
    fn filter_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "escape" => {
                if self.filter.read(cx).text().is_empty() {
                    window.focus(&self.focus);
                } else {
                    self.filter
                        .update(cx, |f, cx| f.set_text(String::new(), cx));
                }
            }
            "enter" | "down" => {
                self.refresh_layout(cx);
                window.focus(&self.focus);
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn scroll(&mut self, ev: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (dx, dy) = match ev.delta {
            ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
            ScrollDelta::Lines(l) => (l.x * 20.0, l.y * 20.0),
        };
        if ev.modifiers.platform || ev.modifiers.control {
            let at = self.to_area(ev.position);
            self.zoom_at(at, (dy * SCROLL_ZOOM).exp(), window, cx);
        } else {
            self.viewport.pan_by((dx, dy));
            let size = self.area_size(window);
            self.viewport
                .clamp((self.layout.width, self.layout.height), size);
            cx.notify();
        }
        cx.stop_propagation();
    }

    /// `fresh`: the new-child highlight's strength, 0 to 1 (ADR 0079).
    fn render_card(
        &self,
        card: &Card,
        c: CardContent,
        fresh: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = card.id;
        let z = self.viewport.zoom;
        let r = self.viewport.rect_to_screen(&card.rect);
        let selected = self.selected == Some(id);
        let size = |s: f32| px(s * z);
        let compact = z < COMPACT_ZOOM;
        let border = if selected {
            theme.accent
        } else if fresh > 0.0 {
            theme.accent.opacity(0.4 + 0.6 * fresh)
        } else if c.waiting {
            theme.warning
        } else {
            theme.border
        };
        let line = |t: crate::core::style::TextStyle| (size(t.size), size(t.line_height));
        let (head, head_lh) = line(text::HEADLINE);
        let (cap, cap_lh) = line(text::CAPTION);
        let dot = c.dot.map(|d| card_dot(id, d, z, theme));
        let name_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(size(space::XS))
            .children(dot)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(head)
                    .line_height(head_lh)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(c.name)),
            )
            .children(c.run_time.map(|t| {
                div()
                    .flex_none()
                    .text_size(cap)
                    .line_height(cap_lh)
                    .text_color(theme.secondary)
                    .child(SharedString::from(t))
            }));
        let role = c.role.clone();
        let meta = (!compact).then(|| {
            div()
                .flex()
                .flex_row()
                .gap(size(space::XS))
                .min_w_0()
                .text_size(cap)
                .line_height(cap_lh)
                .children(role.map(|r| {
                    // Its role (ADR 0135), in the accent.
                    div()
                        .debug_selector(move || format!("graph-role-{id}"))
                        .flex_none()
                        .text_color(theme.accent)
                        .child(SharedString::from(r))
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.secondary)
                        .child(SharedString::from(format!("{} · {}", c.program, c.project))),
                )
        });
        let asked = c.question.is_some();
        let activity = (!compact && !asked && !c.activity.is_empty()).then(|| {
            div()
                .truncate()
                .text_size(cap)
                .line_height(cap_lh)
                .text_color(theme.tertiary)
                .child(SharedString::from(c.activity))
        });
        // The open question in place of the last line, and Reply… opening
        // the Answer sheet (ADR 0078): the card's size is fixed, so the
        // choices are in the sheet, and the whole text is its tooltip. An
        // answer on its way shows "Sent" for Reply… (ADR 0190).
        let sent = c
            .question_id
            .is_some_and(|q| self.app.read(cx).answer_sent(id, q).is_some());
        let question = (!compact).then(|| c.question.clone()).flatten().map(|q| {
            let shown = q.clone();
            let text = SharedString::from(q);
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(size(space::XS))
                .child(
                    div()
                        .flex_none()
                        .w(size(3.))
                        .h(cap_lh)
                        .rounded(size(2.))
                        .bg(theme.warning),
                )
                .child(
                    with_tip(
                        div().id(("graph-question", id)),
                        Tip::new(text.clone()),
                        theme,
                    )
                    .debug_selector(move || format!("graph-question-{id}-{shown}"))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(cap)
                    .line_height(cap_lh)
                    .text_color(theme.text)
                    .child(text),
                )
                .child(if sent {
                    div()
                        .id(("graph-sent", id))
                        .debug_selector(move || format!("graph-sent-{id}"))
                        .flex_none()
                        .px(size(space::XS))
                        .text_size(cap)
                        .line_height(cap_lh)
                        .text_color(theme.secondary)
                        .child("✓ Sent")
                } else {
                    div()
                        .id(("graph-reply", id))
                        .debug_selector(move || format!("graph-reply-{id}"))
                        .flex_none()
                        .px(size(space::XS))
                        .rounded(size(radius::SM))
                        .bg(theme.accent)
                        .text_size(cap)
                        .line_height(cap_lh)
                        .text_color(theme.on_accent)
                        .cursor_pointer()
                        .child("Reply…")
                        .map(|d| with_tip(d, Tip::new("Answer its question"), theme))
                        // Not the card's click, which opens the agent.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = Some(id);
                            cx.emit(GraphEvent::Answer(id));
                            cx.stop_propagation();
                        }))
                })
        });
        let hidden = c.hidden.map(|h| {
            let tip = Tip::keyed(format!("{h} hidden"), ToggleChildren);
            with_tip(div().id(("graph-hidden", id)), tip, theme)
                .absolute()
                .right(size(space::SM))
                .bottom(size(space::XS))
                .px(size(space::XS))
                .rounded(size(radius::SM))
                .bg(theme.selected)
                .text_size(cap)
                .line_height(cap_lh)
                .text_color(theme.secondary)
                .child(SharedString::from(format!("▸ {h}")))
        });
        let finished = c.finished.map(|f| {
            div()
                .debug_selector(move || format!("graph-card-{id}-finished"))
                .absolute()
                .left(size(space::SM))
                .bottom(size(space::XS))
                .px(size(space::XS))
                .rounded(size(radius::SM))
                .bg(theme.selected)
                .text_size(cap)
                .line_height(cap_lh)
                .text_color(theme.tertiary)
                .child(SharedString::from(f))
        });
        div()
            .id(("graph-card", id))
            .debug_selector(move || format!("graph-card-{id}"))
            .absolute()
            .left(px(r.x))
            .top(px(r.y))
            .w(px(r.w))
            .h(px(r.h))
            .flex()
            .flex_col()
            .gap(size(space::XXS))
            .p(size(space::SM))
            .rounded(size(radius::LG))
            .overflow_hidden()
            .bg(if fresh > 0.0 {
                theme.card.blend(theme.accent_tint.opacity(fresh))
            } else if c.waiting {
                theme.card.blend(theme.warning_tint)
            } else {
                theme.card
            })
            .when(fresh > 0.0, |d| {
                d.debug_selector(move || format!("graph-card-{id}-new"))
            })
            .border_color(border)
            .when(selected, |d| d.border_2())
            .when(!selected, |d| d.border_1())
            .when(c.ended, |d| d.opacity(0.5))
            .text_color(theme.text)
            .cursor_pointer()
            .hover(|s| s.border_color(theme.accent.opacity(0.6)))
            // Not a pan; no peek after a press.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.hover.cancel();
                    cx.stop_propagation();
                }),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                this.card_hover(id, *hovered, cx);
            }))
            // A click selects (an open panel follows); a double-click opens
            // in the main view (ADR 0105).
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                if ev.click_count() >= 2 {
                    this.open(id, cx);
                } else {
                    this.focus(window);
                    this.select(id, window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(GraphEvent::Menu(id));
                }),
            )
            .child(name_row)
            .children(meta)
            .children(activity)
            .children(question)
            .children(hidden)
            .children(finished)
            .into_any_element()
    }
}

/// The machine box's title.
fn machine_title(target: &Target) -> String {
    match target {
        Target::Local => "This Mac".to_owned(),
        Target::Ssh { dest } => dest.clone(),
    }
}

/// A status dot: hollow for an inferred status, solid for a reported one
/// (M3-D). Its tooltip names the status.
fn card_dot(id: u64, d: CardDot, zoom: f32, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let colour = dot_color(d.status, theme);
    let tip = Tip::new(status_tip(d.status, d.fill));
    let dot = with_tip(div().id(("graph-dot", id)), tip, theme)
        .flex_none()
        .size(px(8.0 * zoom))
        .rounded_full();
    match d.fill {
        DotFill::Solid => dot.bg(colour),
        DotFill::Hollow if zoom >= 1.5 => dot.border_2().border_color(colour),
        DotFill::Hollow => dot.border_1().border_color(colour),
    }
}

fn to_px(o: Point<Pixels>, p: (f32, f32)) -> Point<Pixels> {
    point(o.x + px(p.0), o.y + px(p.1))
}

fn bounds_of(o: Point<Pixels>, r: &Rect) -> Bounds<Pixels> {
    Bounds::new(to_px(o, (r.x, r.y)), gpui::size(px(r.w), px(r.h)))
}

impl Render for GraphView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_layout(cx);
        super::bench::graph_rendered(window);
        let app = self.app.read(cx);
        let theme = app.theme;
        let now = super::workspace::now_ms();
        let size = self.area_size(window);
        let view = self.viewport.world_rect(size);
        let vp = self.viewport;
        let layout = self.layout.clone();

        // Boxes and edges, in screen coordinates relative to the area.
        let boxes: Vec<(BoxKind, Rect)> = layout
            .boxes_in(&view)
            .map(|b| (b.kind, vp.rect_to_screen(&b.rect)))
            .collect();
        let rows: HashMap<u64, &AgentRow> = app.agents.iter().map(|r| (r.info.id, r)).collect();
        let mut live_edges = Vec::new();
        let mut ended_edges = Vec::new();
        for e in layout.edges_in(&view) {
            let pts = e.points.map(|p| vp.to_screen(p));
            if rows.get(&e.child).is_some_and(|r| ended(r)) {
                ended_edges.push(pts);
            } else {
                live_edges.push(pts);
            }
        }
        // Message lines (ADRs 0089, 0106, 0164): lit tree edges and curves.
        let msg_lines =
            self.lines
                .prepare(self.layouts, &layout, &app.message_edges, now, &view, vp);
        let line_badges = msg_lines.badges(&theme);
        let msg_colour = theme.accent;
        let area = self.area.clone();
        let (box_fill, box_border, edge, edge_ended) = (
            theme.hover.opacity(0.35),
            theme.separator,
            theme.secondary.opacity(0.7),
            theme.tertiary.opacity(0.4),
        );
        let z = vp.zoom;
        let paint = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let old = area.replace(bounds);
                if old.size != bounds.size && old.size.width > px(0.) {
                    // Culling used the old size.
                    window.refresh();
                }
                let o = bounds.origin;
                for (kind, r) in &boxes {
                    let corner = px(radius::LG * z);
                    let fill = match kind {
                        BoxKind::Machine => box_fill.opacity(0.0),
                        BoxKind::Project => box_fill,
                    };
                    window.paint_quad(quad(
                        bounds_of(o, r),
                        corner,
                        fill,
                        px(1.),
                        box_border,
                        match kind {
                            BoxKind::Machine => BorderStyle::Dashed,
                            BoxKind::Project => BorderStyle::Solid,
                        },
                    ));
                }
                for (lines, colour) in [(&ended_edges, edge_ended), (&live_edges, edge)] {
                    if lines.is_empty() {
                        continue;
                    }
                    let mut path = PathBuilder::stroke(px((1.5 * z).max(1.0)));
                    for pts in lines.iter() {
                        path.move_to(to_px(o, pts[0]));
                        for &p in &pts[1..] {
                            path.line_to(to_px(o, p));
                        }
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, colour);
                    }
                }
                msg_lines.paint(o, z, msg_colour, window);
            },
        )
        .absolute()
        .size_full();

        let titles: Vec<AnyElement> = layout
            .boxes_in(&view)
            .map(|b| {
                let r = vp.rect_to_screen(&b.rect);
                let (pad, ts) = (space::SM * z, text::CAPTION);
                div()
                    .absolute()
                    .left(px(r.x + pad))
                    .top(px(r.y + pad / 2.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space::XS * z))
                    .text_size(px(ts.size * z))
                    .line_height(px(ts.line_height * z))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.secondary)
                    .when(b.kind == BoxKind::Machine, |d| {
                        d.child(
                            icons::sized(Icon::Server, space::MD * z).text_color(theme.secondary),
                        )
                    })
                    .child(SharedString::from(b.title.clone()))
                    .into_any_element()
            })
            .collect();

        let statuses = app.statuses.clone();
        let titles_by_id = app.titles.clone();
        let contents: Vec<(Card, CardContent)> = layout
            .cards_in(&view)
            .filter_map(|card| {
                let row = rows.get(&card.id)?;
                let mut content = card_content(
                    row,
                    tab_title(row, &titles_by_id),
                    self.projects.get(&card.id).cloned().unwrap_or_default(),
                    statuses.get(&card.id).copied(),
                    card.collapsed.then_some(card.children),
                    now,
                );
                content.finished = self
                    .finished
                    .get(&card.id)
                    .map(|n| format!("✓ {n} finished"));
                Some((card.clone(), content))
            })
            .collect();
        self.built = contents.iter().map(|(c, _)| c.id).collect();
        let name = |id: u64| {
            rows.get(&id)
                .map_or_else(|| format!("agent {id}"), |r| tab_title(r, &titles_by_id))
        };
        let line_tip = self.lines.tooltip(&name, now, &theme);
        let empty = layout.is_empty();
        let filtering = !self.filter.read(cx).text().trim().is_empty();
        let (fresh, next) = {
            let app = self.app.read(cx);
            let (at, reduce) = (Instant::now(), controls::reduces_motion(cx));
            (
                app.new_children.strengths(at, reduce),
                app.new_children.next_change(at, reduce),
            )
        };
        let mut timer = std::mem::take(&mut self.new_child_timer);
        timer.schedule(next, window, cx);
        self.new_child_timer = timer;
        let cards: Vec<AnyElement> = contents
            .into_iter()
            .map(|(card, content)| {
                let f = fresh.get(&card.id).copied().unwrap_or(0.0);
                self.render_card(&card, content, f, &theme, cx)
            })
            .collect();
        let placeholder = empty.then(|| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .type_style(text::BODY)
                .text_color(theme.tertiary)
                .child(if filtering {
                    "No agent matches the filter"
                } else {
                    "No agents"
                })
        });
        // Painted last: the end of the graph's frame (bench).
        let end = canvas(
            |_, _, _| {},
            |_, _, window, _| super::bench::graph_painted(window),
        )
        .absolute()
        .w(px(0.))
        .h(px(0.));

        let header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(space::MD))
            .h(px(HEADER_HEIGHT))
            .px(px(space::LG))
            .border_b_1()
            .border_color(theme.separator)
            .child(
                div()
                    .w(px(chrome::SIDEBAR_WIDTH))
                    .on_key_down(cx.listener(Self::filter_key_down))
                    .child(self.filter.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(text::CAPTION)
                    .text_color(theme.tertiary)
                    .child(
                        "Arrows move · Space terminal · ⌘⏎ open · C collapse · ⌫ stop subtree · ⇧⌫ remove ended · / filter · Esc back",
                    ),
            )
            .child(graph_lines::legend(&theme))
            .child(
                div()
                    .flex_none()
                    .type_style(text::CAPTION)
                    .text_color(theme.secondary)
                    .child(SharedString::from(format!("{:.0}%", vp.zoom * 100.0))),
            );

        let area = div()
            .id("graph-area")
            .debug_selector(|| "graph-area".to_owned())
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_scroll_wheel(cx.listener(Self::scroll))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.hover.cancel();
                    window.focus(&this.focus);
                    // A click on a message line selects its newest sender.
                    if let Some(from) = this.lines.hovered_sender() {
                        this.select(from, window, cx);
                        return;
                    }
                    this.drag = Some(ev.position);
                }),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered && this.lines.pointer_left() {
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                let Some(last) = this.drag else {
                    let at = this.to_area(ev.position);
                    if this.lines.pointer_moved(&this.layout, this.viewport, at) {
                        cx.notify();
                    }
                    return;
                };
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.drag = None;
                    return;
                }
                let d = ev.position - last;
                this.drag = Some(ev.position);
                this.viewport.pan_by((f32::from(d.x), f32::from(d.y)));
                let size = this.area_size(window);
                this.viewport
                    .clamp((this.layout.width, this.layout.height), size);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .child(paint)
            .children(titles)
            .children(cards)
            .children(line_badges)
            .children(placeholder)
            .children(line_tip)
            .child(end);

        let graph = div()
            .id("graph")
            .key_context(GRAPH_CONTEXT)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(|this, _: &OpenAgentPanel, window, cx| {
                this.open_panel(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenInMainView, _, cx| {
                if let Some(id) = this.selected {
                    this.open(id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleChildren, _, cx| {
                this.toggle_collapse(cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(area);
        self.with_panel(graph, window, cx)
    }
}
