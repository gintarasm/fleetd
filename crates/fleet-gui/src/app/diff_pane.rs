//! The diff pane (ADR 0094): what an agent changed, read-only, in a split
//! beside its terminal. The same pane shows a view a Run Action… result
//! opened (a diff, a table or text), refreshed by running its call again. It asks `git-worktree.diff` for a `DiffView` on
//! open, on ⌘R or the refresh button, and once when its agent turns
//! waiting, done or ended while it is shown; never on a timer or output.
//! `core::diff` lays the view out once per refresh, and the pane draws
//! only the rows in its viewport (a uniform-height list).

use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use fleet_proto::action_result::Outcome;
use fleet_proto::{ActionResult, DiffView, RunAction, view};
use gpui::prelude::FluentBuilder;
use gpui::{
    App, BoxShadow, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable, Font,
    InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement, Pixels, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, actions, div, point, px,
    uniform_list,
};

use super::app_state::SessionApi;
use super::controls::{Tip, icon_button};
use super::theme::{Theme, Typography, current as theme};
use crate::core::diff::{DiffDoc, FileLoads, Row, RowKind, stat_text, table_lines, text_lines};
use crate::core::icons::Icon;
use crate::core::style::{radius, space, text};
use crate::core::worktree::{AGAINST, DIFF, diff_params};

actions!(diff_pane, [RefreshDiff, CopyDiff, SelectAllDiff]);

/// Key context of a diff pane: its ⌘R (refresh) and ⌘C (copy) win over the
/// workspace's ⌘R (restart) while it has the keyboard.
pub const DIFF_CONTEXT: &str = "DiffPane";

/// The diff pane's own keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-r", RefreshDiff, Some(DIFF_CONTEXT)),
        KeyBinding::new("cmd-c", CopyDiff, Some(DIFF_CONTEXT)),
        KeyBinding::new("cmd-a", SelectAllDiff, Some(DIFF_CONTEXT)),
    ]);
}

/// Width of the file list.
const FILE_LIST_WIDTH: f32 = 220.0;
/// The gutters' width in characters (line numbers up to 99,999).
const GUTTER_CHARS: f32 = 6.0;

/// What the pane tells the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffPaneEvent {
    /// Close the pane (its ✕).
    Close,
}

/// What the pane shows.
#[derive(Debug)]
enum Shown {
    Loading,
    Diff(DiffDoc),
    /// A table or text view, as lines.
    Text {
        title: String,
        lines: Vec<String>,
    },
    /// The action failed or refused: the reason.
    Failed(String),
}

pub struct DiffPane {
    /// The agent whose changes it shows (Show Changes); 0 for a view a
    /// Run Action… result opened, which `call` refreshes.
    pub agent_id: u64,
    call: Option<RunAction>,
    /// Index into [`AGAINST`].
    pub against: usize,
    /// The agent's name, for the header while loading.
    pub agent_name: String,
    shown: Shown,
    /// A refresh is on its way (the old diff stays shown meanwhile).
    pub loading: bool,
    /// Bumped by every whole-diff request; a reply for an older one is
    /// dropped.
    request: u64,
    /// Bumped by every one-file request (an omitted file opened).
    file_request: u64,
    /// The one-file requests not yet answered (issue #231).
    file_loads: FileLoads,
    /// How many diffs arrived (tests and the benchmark).
    pub loads: u64,
    session: Arc<dyn SessionApi>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    /// The file ↑/↓ moves through.
    pub selected_file: usize,
    /// Selected rows: anchor and head (shown-row indices).
    selection: Option<(usize, usize)>,
    /// The row the keys last scrolled to the top (hunk jumps, paging),
    /// until the rows change or the wheel scrolls; else the top row is
    /// read from the scroll offset.
    cursor: Option<usize>,
    dragging: bool,
    font: Font,
    font_size: Pixels,
    /// When the pane was asked to open (`gui_diff_open_ns`).
    pub(crate) opened_at: Option<Instant>,
}

impl EventEmitter<DiffPaneEvent> for DiffPane {}

impl Focusable for DiffPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DiffPane {
    pub fn new(
        agent_id: u64,
        agent_name: String,
        session: Arc<dyn SessionApi>,
        font: Font,
        font_size: Pixels,
        cx: &mut Context<Self>,
    ) -> Self {
        DiffPane {
            agent_id,
            call: None,
            against: 0,
            agent_name,
            shown: Shown::Loading,
            loading: false,
            request: 0,
            file_request: 0,
            file_loads: FileLoads::default(),
            loads: 0,
            session,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            files_scroll: UniformListScrollHandle::new(),
            selected_file: 0,
            selection: None,
            cursor: None,
            dragging: false,
            font,
            font_size,
            opened_at: None,
        }
    }

    /// A pane showing `result`'s view of `call` (Run Action…); a refresh
    /// runs `call` again.
    pub fn for_view(
        call: RunAction,
        title: String,
        result: ActionResult,
        session: Arc<dyn SessionApi>,
        font: Font,
        font_size: Pixels,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut p = DiffPane::new(0, title, session, font, font_size, cx);
        p.call = Some(call);
        p.request += 1;
        p.apply(Ok(result), cx);
        p
    }

    /// The lines of a table or text view.
    pub fn text(&self) -> Option<&[String]> {
        match &self.shown {
            Shown::Text { lines, .. } => Some(lines),
            _ => None,
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// The laid-out diff, once one arrived.
    pub fn doc(&self) -> Option<&DiffDoc> {
        match &self.shown {
            Shown::Diff(d) => Some(d),
            _ => None,
        }
    }

    /// Why there is no diff, when the action failed.
    pub fn failure(&self) -> Option<&str> {
        match &self.shown {
            Shown::Failed(e) => Some(e),
            _ => None,
        }
    }

    pub fn set_font(&mut self, font: Font, size: Pixels, cx: &mut Context<Self>) {
        self.font = font;
        self.font_size = size;
        cx.notify();
    }

    /// Asks for the diff again (the old one stays until the new arrives).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.request(cx);
    }

    /// Shows the diff against `AGAINST[i]`; files asked for under the old
    /// one are dropped when they come.
    pub fn set_against(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < AGAINST.len() && i != self.against {
            self.against = i;
            self.file_loads.clear();
            self.refresh(cx);
        }
    }

    /// Puts a diff in, as a reply to the newest request would (the
    /// benchmark and tests).
    pub fn show_view(&mut self, view: &DiffView, cx: &mut Context<Self>) {
        self.request += 1;
        self.apply(Ok(diff_result(view.clone())), cx);
    }

    /// Asks for the whole diff (or runs the view's call again).
    fn request(&mut self, cx: &mut Context<Self>) {
        self.request += 1;
        let request = self.request;
        self.loading = true;
        let call = self.call.clone().unwrap_or_else(|| RunAction {
            name: DIFF.to_owned(),
            params: diff_params(self.agent_id, AGAINST[self.against], None),
            cwd: String::new(),
        });
        let job = self.session.run_action(call);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |p, cx| {
                if request == p.request {
                    p.apply(result, cx);
                }
            });
        })
        .detach();
    }

    /// Asks for omitted file `key`'s hunks on their own. Its reply is
    /// matched by key, and dropped unless it is the newest for that key
    /// under the `against` shown (issue #231).
    fn request_file(&mut self, key: String, cx: &mut Context<Self>) {
        if self.call.is_some() {
            // A Run Action… view has no one-file call.
            if let Shown::Diff(doc) = &mut self.shown {
                doc.fail_file(&key, "too large to show in this view");
            }
            return;
        }
        self.file_request += 1;
        let (id, against) = (self.file_request, self.against);
        self.file_loads.ask(&key, id, against);
        let job = self.session.run_action(RunAction {
            name: DIFF.to_owned(),
            params: diff_params(self.agent_id, AGAINST[against], Some(&key)),
            cwd: String::new(),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |p, cx| p.apply_file(&key, id, result, cx));
        })
        .detach();
    }

    /// A one-file reply: its hunks, or a note saying why there are none.
    fn apply_file(
        &mut self,
        key: &str,
        id: u64,
        result: Result<ActionResult, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.file_loads.take(key, id, self.against) {
            return;
        }
        let Shown::Diff(doc) = &mut self.shown else {
            return;
        };
        let filled = match result.map(|r| r.outcome) {
            Ok(Some(Outcome::View(fleet_proto::View {
                kind: Some(view::Kind::Diff(v)),
            }))) => match v.files.first() {
                Some(f) => doc.fill_file(key, f),
                None => doc.fail_file(key, "the diff has no such file"),
            },
            other => doc.fail_file(key, &why(other)),
        };
        if filled {
            self.selection = None;
            self.cursor = None;
        }
        cx.notify();
    }

    /// A whole-diff reply (or the view a call answered).
    fn apply(&mut self, result: Result<ActionResult, String>, cx: &mut Context<Self>) {
        let view = match result.map(|r| r.outcome) {
            Ok(Some(Outcome::View(fleet_proto::View {
                kind: Some(view::Kind::Diff(d)),
            }))) => Ok(d),
            Ok(Some(Outcome::View(fleet_proto::View {
                kind: Some(view::Kind::Table(t)),
            }))) => {
                self.show_text(t.title.clone(), table_lines(&t), cx);
                return;
            }
            Ok(Some(Outcome::View(fleet_proto::View {
                kind: Some(view::Kind::Text(t)),
            }))) => {
                self.show_text(t.title.clone(), text_lines(&t.text), cx);
                return;
            }
            Ok(Some(Outcome::Data(d))) => {
                self.show_text(String::new(), text_lines(&d.json), cx);
                return;
            }
            other => Err(why(other)),
        };
        self.loading = false;
        self.loads += 1;
        self.selection = None;
        self.cursor = None;
        match view {
            Ok(v) => {
                let mut doc = DiffDoc::new(&v);
                // A refresh keeps what the user collapsed, and opens the
                // omitted files the user opened again.
                let ask = match &self.shown {
                    Shown::Diff(old) => doc.carry_over(old),
                    _ => Vec::new(),
                };
                self.selected_file = self.selected_file.min(doc.files().len().saturating_sub(1));
                self.shown = Shown::Diff(doc);
                for key in ask {
                    // One still on its way under this against fills it.
                    if !self.file_loads.is_pending(&key, self.against) {
                        self.request_file(key, cx);
                    }
                }
            }
            Err(e) => self.shown = Shown::Failed(e),
        }
        cx.notify();
    }

    fn show_text(&mut self, title: String, lines: Vec<String>, cx: &mut Context<Self>) {
        self.shown = Shown::Text { title, lines };
        self.selection = None;
        self.loading = false;
        self.loads += 1;
        cx.notify();
    }

    /// How many rows the list shows.
    fn row_count(&self) -> usize {
        match &self.shown {
            Shown::Diff(d) => d.len(),
            Shown::Text { lines, .. } => lines.len(),
            _ => 0,
        }
    }

    /// Collapses or expands file `i`; an omitted file is asked for.
    pub fn toggle_file(&mut self, i: usize, cx: &mut Context<Self>) {
        let Shown::Diff(doc) = &mut self.shown else {
            return;
        };
        self.selection = None;
        self.cursor = None;
        if doc.toggle(i) {
            let key = doc.files()[i].key.clone();
            self.request_file(key, cx);
        }
        cx.notify();
    }

    /// Collapses every file, or expands them all when all are collapsed
    /// (⌥Space, ⌥-click on a file header).
    pub fn toggle_all(&mut self, cx: &mut Context<Self>) {
        let Shown::Diff(doc) = &mut self.shown else {
            return;
        };
        doc.toggle_all();
        self.selection = None;
        self.cursor = None;
        if let Some(row) = self.doc().and_then(|d| d.header_row(self.selected_file)) {
            self.scroll_to(row, cx);
        }
        cx.notify();
    }

    /// The row at the top of the list: where the keys last scrolled, else
    /// read from the scroll offset.
    pub fn top_row(&self) -> usize {
        self.cursor.unwrap_or_else(|| self.offset_row())
    }

    /// The row the scroll offset puts at the top.
    fn offset_row(&self) -> usize {
        let row_h = self.row_height();
        let offset = -self.scroll.0.borrow().base_handle.offset().y;
        if row_h > px(0.) {
            (offset / row_h).floor().max(0.0) as usize
        } else {
            0
        }
    }

    /// Scrolls row `row` to the top (as far as the list goes).
    fn scroll_to(&mut self, row: usize, cx: &mut Context<Self>) {
        let n = self.row_count();
        if n == 0 {
            return;
        }
        let row = row.min(n - 1);
        self.scroll.scroll_to_item_strict(row, ScrollStrategy::Top);
        self.cursor = Some(row);
        if let Some(f) = self.doc().and_then(|d| d.file_at(row)) {
            self.selected_file = f;
            self.files_scroll.scroll_to_item(f, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// Scrolls the next (or previous) hunk header to the top (`n`/`p`,
    /// ⌥↓/⌥↑).
    pub fn jump_hunk(&mut self, next: bool, cx: &mut Context<Self>) {
        let top = self.top_row();
        let Some(doc) = self.doc() else { return };
        let to = if next {
            doc.next_hunk(top)
        } else {
            doc.prev_hunk(top)
        };
        if let Some(row) = to {
            self.scroll_to(row, cx);
        }
    }

    /// How many rows fit the viewport (at least one).
    fn page_rows(&self) -> usize {
        let h = self.scroll.0.borrow().base_handle.bounds().size.height;
        let row_h = self.row_height();
        if row_h > px(0.) {
            ((h / row_h).floor() as usize).max(1)
        } else {
            1
        }
    }

    /// Page Up / Page Down: a viewport up or down.
    pub fn page(&mut self, down: bool, cx: &mut Context<Self>) {
        let (top, page) = (self.top_row(), self.page_rows());
        let row = if down {
            top + page
        } else {
            top.saturating_sub(page)
        };
        self.scroll_to(row, cx);
    }

    /// Home / End: the first or last row.
    pub fn scroll_edge(&mut self, end: bool, cx: &mut Context<Self>) {
        let n = self.row_count();
        if n == 0 {
            return;
        }
        if end {
            self.scroll
                .scroll_to_item_strict(n - 1, ScrollStrategy::Bottom);
            self.cursor = Some(n.saturating_sub(self.page_rows()));
            cx.notify();
        } else {
            self.scroll_to(0, cx);
        }
    }

    /// Selects file `i` and scrolls its header to the top.
    pub fn select_file(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(doc) = self.doc() else { return };
        if i >= doc.files().len() {
            return;
        }
        if let Some(row) = doc.header_row(i) {
            self.scroll.scroll_to_item_strict(row, ScrollStrategy::Top);
            self.cursor = Some(row);
        }
        self.files_scroll.scroll_to_item(i, ScrollStrategy::Center);
        self.selected_file = i;
        cx.notify();
    }

    /// The selected rows' text, as a unified diff writes them.
    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection?;
        match &self.shown {
            Shown::Diff(d) => Some(d.copy_text(a, b)),
            Shown::Text { lines, .. } => {
                let (a, b) = (a.min(b), a.max(b).min(lines.len().checked_sub(1)?));
                let mut out = lines.get(a..=b)?.join("\n");
                out.push('\n');
                Some(out)
            }
            _ => None,
        }
    }

    /// What ⌘C copies: the selection, else the hunk under the top row.
    pub fn copy_text(&self) -> Option<String> {
        self.selected_text()
            .or_else(|| self.doc().and_then(|d| d.hunk_text(self.top_row())))
    }

    fn copy(&mut self, _: &CopyDiff, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.copy_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn select_all(&mut self, _: &SelectAllDiff, _: &mut Window, cx: &mut Context<Self>) {
        let n = self.row_count();
        if n > 0 {
            self.selection = Some((0, n - 1));
            cx.notify();
        }
    }

    fn refresh_action(&mut self, _: &RefreshDiff, _: &mut Window, cx: &mut Context<Self>) {
        self.refresh(cx);
    }

    fn key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        if m.platform || m.control || m.shift {
            return;
        }
        let key = ev.keystroke.key.as_str();
        // Paging works on any view; the rest on a diff with files.
        match (key, m.alt) {
            ("pagedown", false) => self.page(true, cx),
            ("pageup", false) => self.page(false, cx),
            ("home", false) => self.scroll_edge(false, cx),
            ("end", false) => self.scroll_edge(true, cx),
            _ => {
                let files = self.doc().map_or(0, |d| d.files().len());
                if files == 0 {
                    return;
                }
                match (key, m.alt) {
                    ("n", false) | ("down", true) => self.jump_hunk(true, cx),
                    ("p", false) | ("up", true) => self.jump_hunk(false, cx),
                    ("space", true) => self.toggle_all(cx),
                    ("up", false) => self.select_file(self.selected_file.saturating_sub(1), cx),
                    ("down", false) => {
                        self.select_file((self.selected_file + 1).min(files - 1), cx)
                    }
                    ("space", false) => {
                        let i = self.selected_file;
                        self.toggle_file(i, cx);
                        self.select_file(i, cx);
                    }
                    _ => return,
                }
            }
        }
        cx.stop_propagation();
    }

    fn press_row(
        &mut self,
        i: usize,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus);
        if let Some(row) = self.doc().and_then(|d| d.row(i)).cloned() {
            if row.kind == RowKind::File && !ev.modifiers.shift {
                self.selected_file = row.file;
                if ev.modifiers.alt {
                    self.toggle_all(cx);
                } else {
                    self.toggle_file(row.file, cx);
                }
                return;
            }
            self.selected_file = row.file;
        } else if i >= self.row_count() {
            return;
        }
        self.selection = match (self.selection, ev.modifiers.shift) {
            (Some((anchor, _)), true) => Some((anchor, i)),
            _ => Some((i, i)),
        };
        self.dragging = true;
        cx.notify();
    }

    fn drag_row(&mut self, i: usize, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.dragging || ev.pressed_button != Some(MouseButton::Left) {
            self.dragging = false;
            return;
        }
        if let Some((anchor, head)) = self.selection
            && head != i
        {
            self.selection = Some((anchor, i));
            cx.notify();
        }
    }

    /// `diff-scroll`: three rows further down, back to the top at the end.
    fn bench_scroll_step(&mut self) {
        let step = self.row_height() * 3.0;
        let total = self.row_height() * self.row_count() as f32;
        let handle = self.scroll.0.borrow().base_handle.clone();
        let offset = handle.offset();
        let mut y = offset.y - step;
        if -y > total - step * 20.0 {
            y = px(0.);
        }
        handle.set_offset(point(offset.x, y));
    }

    fn row_height(&self) -> Pixels {
        (self.font_size * 1.45).round()
    }

    fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (title, stats, from) = match &self.shown {
            Shown::Diff(d) => (
                if d.title.is_empty() {
                    self.agent_name.clone()
                } else {
                    d.title.clone()
                },
                format!(
                    "{} file{} · {}",
                    d.files_changed,
                    if d.files_changed == 1 { "" } else { "s" },
                    stat_text(d.additions, d.deletions)
                ),
                if d.from_label.is_empty() {
                    String::new()
                } else {
                    format!("{} \u{2192} {}", d.from_label, d.to_label)
                },
            ),
            Shown::Text { title, lines } => (
                if title.is_empty() {
                    self.agent_name.clone()
                } else {
                    title.clone()
                },
                format!(
                    "{} line{}",
                    lines.len(),
                    if lines.len() == 1 { "" } else { "s" }
                ),
                String::new(),
            ),
            _ => (self.agent_name.clone(), String::new(), String::new()),
        };
        let agent = self.call.is_none();
        let against = AGAINST.iter().enumerate().map(|(i, name)| {
            let on = i == self.against;
            let t = *theme;
            div()
                .id(("diff-against", i))
                .debug_selector(move || format!("diff-against-{name}"))
                .px(px(space::SM))
                .py(px(space::XXS))
                .rounded(px(radius::SM))
                .type_style(text::SUBHEADLINE)
                .cursor_pointer()
                .when(on, |d| d.bg(t.selected).text_color(t.text))
                .when(!on, |d| {
                    d.text_color(t.secondary).hover(move |s| s.bg(t.hover))
                })
                .child(*name)
                .on_click(cx.listener(move |p, _, _, cx| p.set_against(i, cx)))
        });
        div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::SM))
            .px(px(space::MD))
            .py(px(space::XS))
            .border_b_1()
            .border_color(theme.separator)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .type_style(text::HEADLINE)
                            .truncate()
                            .child(SharedString::from(title)),
                    )
                    .child(
                        div()
                            .type_style(text::SUBHEADLINE)
                            .text_color(theme.secondary)
                            .truncate()
                            .child(SharedString::from(
                                [from, stats]
                                    .into_iter()
                                    .filter(|s| !s.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                            )),
                    ),
            )
            .when(agent, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .gap(px(space::XXS))
                        .p(px(space::XXS))
                        .rounded(px(radius::MD))
                        .bg(theme.field)
                        .children(against),
                )
            })
            .child(
                icon_button(
                    "diff-refresh",
                    Icon::Restart,
                    theme,
                    true,
                    Tip::keyed("Refresh", RefreshDiff),
                )
                .debug_selector(|| "diff-refresh".to_owned())
                .when(self.loading, |b| b.opacity(0.5))
                .on_click(cx.listener(|p, _, _, cx| p.refresh(cx))),
            )
            .child(
                icon_button("diff-close", Icon::Close, theme, true, Tip::new("Close"))
                    .debug_selector(|| "diff-close".to_owned())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DiffPaneEvent::Close))),
            )
    }

    fn render_files(
        &self,
        doc: &DiffDoc,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = *theme;
        let count = doc.files().len();
        let row_h = px(22.0);
        div()
            .flex_none()
            .w(px(FILE_LIST_WIDTH))
            .h_full()
            .border_r_1()
            .border_color(theme.separator)
            .child(
                uniform_list(
                    "diff-files",
                    count,
                    cx.processor(move |p, range: Range<usize>, _, cx| {
                        let Some(doc) = p.doc() else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|i| {
                                let f = doc.files().get(i)?;
                                let on = i == p.selected_file;
                                let status_color = match f.status {
                                    'A' => t.success,
                                    'D' => t.danger,
                                    _ => t.warning,
                                };
                                Some(
                                    div()
                                        .id(("diff-file", i))
                                        .h(row_h)
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(space::XS))
                                        .px(px(space::SM))
                                        .type_style(text::CALLOUT)
                                        .cursor_pointer()
                                        .when(on, |d| d.bg(t.selected))
                                        .when(!on, |d| d.hover(move |s| s.bg(t.hover)))
                                        .child(
                                            div()
                                                .flex_none()
                                                .w(px(12.0))
                                                .text_color(status_color)
                                                .child(SharedString::from(f.status.to_string())),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .child(SharedString::from(f.path.clone())),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .type_style(text::CAPTION)
                                                .text_color(t.secondary)
                                                .child(SharedString::from(stat_text(
                                                    f.additions.into(),
                                                    f.deletions.into(),
                                                ))),
                                        )
                                        .on_click(cx.listener(move |p, _, window, cx| {
                                            window.focus(&p.focus);
                                            p.select_file(i, cx);
                                        })),
                                )
                            })
                            .collect()
                    }),
                )
                .track_scroll(self.files_scroll.clone())
                .size_full(),
            )
    }

    fn render_rows(
        &self,
        doc: &DiffDoc,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = *theme;
        let row_h = self.row_height();
        let char_w = self.font_size * 0.62;
        let gutter = char_w * GUTTER_CHARS;
        let font = self.font.clone();
        let font_size = self.font_size;
        let count = doc.len();
        // The sticky header: the file of the top row, unless that row is
        // its own header.
        let top = self.offset_row();
        let sticky = doc
            .file_at(top)
            .filter(|_| doc.row(top).is_some_and(|r| r.kind != RowKind::File))
            .and_then(|f| Some((f, doc.header_row(f)?)))
            .and_then(|(f, at)| Some((f, doc.row(at)?.clone())));
        let list = uniform_list(
            "diff-rows",
            count,
            cx.processor(move |p, range: Range<usize>, _, cx| {
                let Some(doc) = p.doc() else {
                    return Vec::new();
                };
                let sel = p.selection.map(|(a, b)| (a.min(b), a.max(b)));
                range
                    .filter_map(|i| {
                        let row = doc.row(i)?;
                        let selected = sel.is_some_and(|(a, b)| (a..=b).contains(&i));
                        let collapsed = doc.files().get(row.file).is_some_and(|f| f.collapsed);
                        Some(
                            row_element(row, collapsed, selected, row_h, gutter, &t)
                                .id(("diff-row", i))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |p, ev: &MouseDownEvent, window, cx| {
                                        p.press_row(i, ev, window, cx);
                                    }),
                                )
                                .on_mouse_move(cx.listener(move |p, ev: &MouseMoveEvent, _, cx| {
                                    p.drag_row(i, ev, cx);
                                }))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|p, _, _, _| p.dragging = false),
                                ),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(self.scroll.clone())
        .size_full();
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .font(font)
            .text_size(font_size)
            .line_height(row_h)
            .on_scroll_wheel(cx.listener(|p, _, _, cx| {
                p.cursor = None;
                cx.notify();
            }))
            .child(list)
            .children(sticky.map(|(f, row)| {
                let collapsed = doc.files().get(f).is_some_and(|f| f.collapsed);
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .debug_selector(|| "diff-sticky".to_owned())
                    .shadow(vec![BoxShadow {
                        color: t.shadow,
                        offset: point(px(0.), px(1.)),
                        blur_radius: px(space::XS),
                        spread_radius: px(0.),
                    }])
                    .child(
                        row_element(&row, collapsed, false, row_h, gutter, &t)
                            .id("diff-sticky-row")
                            .on_click(cx.listener(move |p, _, _, cx| {
                                p.toggle_file(f, cx);
                                p.select_file(f, cx);
                            })),
                    )
            }))
    }
}

impl DiffPane {
    fn render_text(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = *theme;
        let row_h = self.row_height();
        let count = self.row_count();
        let list = uniform_list(
            "view-lines",
            count,
            cx.processor(move |p, range: Range<usize>, _, cx| {
                let Some(lines) = p.text() else {
                    return Vec::new();
                };
                let sel = p.selection.map(|(a, b)| (a.min(b), a.max(b)));
                range
                    .filter_map(|i| {
                        let line = lines.get(i)?;
                        let selected = sel.is_some_and(|(a, b)| (a..=b).contains(&i));
                        Some(
                            div()
                                .id(("view-line", i))
                                .h(row_h)
                                .w_full()
                                .px(px(space::SM))
                                .flex()
                                .items_center()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_color(t.text)
                                .when(i == 0, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                                .when(selected, |d| d.bg(t.selection))
                                .child(SharedString::from(line.clone()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |p, ev: &MouseDownEvent, window, cx| {
                                        p.press_row(i, ev, window, cx);
                                    }),
                                )
                                .on_mouse_move(cx.listener(move |p, ev: &MouseMoveEvent, _, cx| {
                                    p.drag_row(i, ev, cx);
                                }))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|p, _, _, _| p.dragging = false),
                                ),
                        )
                    })
                    .collect()
            }),
        )
        .track_scroll(self.scroll.clone())
        .size_full();
        div()
            .flex_1()
            .min_h_0()
            .font(self.font.clone())
            .text_size(self.font_size)
            .line_height(row_h)
            .child(list)
    }
}

/// One display row: gutters, marker and text, on its colour.
fn row_element(
    row: &Row,
    collapsed: bool,
    selected: bool,
    height: Pixels,
    gutter: Pixels,
    t: &Theme,
) -> gpui::Div {
    let number = |n: Option<u32>| {
        div()
            .flex_none()
            .w(gutter)
            .pr(px(space::XS))
            .flex()
            .justify_end()
            .text_color(t.tertiary)
            .child(SharedString::from(
                n.map(|n| n.to_string()).unwrap_or_default(),
            ))
    };
    let (bg, fg, marker) = match row.kind {
        RowKind::Added => (Some(t.success.opacity(0.14)), t.text, "+"),
        RowKind::Removed => (Some(t.danger.opacity(0.14)), t.text, "-"),
        RowKind::Context => (None, t.text, " "),
        RowKind::Hunk => (Some(t.accent_wash), t.secondary, ""),
        RowKind::NoNewline | RowKind::Note => (None, t.secondary, ""),
        RowKind::File => (Some(t.raised), t.text, ""),
    };
    let base = div()
        .h(height)
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_color(fg)
        .when_some(bg, |d, bg| d.bg(bg))
        .when(selected, |d| d.bg(t.selection));
    match row.kind {
        RowKind::File => base
            .px(px(space::SM))
            .gap(px(space::XS))
            .border_b_1()
            .border_color(t.separator)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .cursor_pointer()
            .child(if collapsed { "\u{25B8}" } else { "\u{25BE}" })
            .child(SharedString::from(row.text.clone())),
        RowKind::Note => base
            .child(number(None))
            .child(number(None))
            .child(div().italic().child(SharedString::from(row.text.clone()))),
        _ => base
            .child(number(row.old))
            .child(number(row.new))
            .child(div().flex_none().w(px(12.0)).child(marker))
            .child(SharedString::from(row.text.clone())),
    }
}

/// Why a reply holds no view: the refusal, the message, or the error.
fn why(r: Result<Option<Outcome>, String>) -> String {
    match r {
        Ok(Some(Outcome::Refused(r))) => r.reason,
        Ok(Some(Outcome::Done(d))) => d.message,
        Ok(_) => "the diff action answered something else".to_owned(),
        Err(e) => e,
    }
}

/// A `view` result holding `view`.
pub fn diff_result(view: DiffView) -> ActionResult {
    ActionResult {
        outcome: Some(Outcome::View(fleet_proto::View {
            kind: Some(view::Kind::Diff(view)),
        })),
    }
}

impl Render for DiffPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let focused = self.focus.contains_focused(window, cx);
        if self.doc().is_some()
            && let Some(at) = self.opened_at.take()
        {
            super::bench::diff_opened(at, window);
        }
        if super::bench::diff_scrolling() {
            self.bench_scroll_step();
            super::bench::diff_frame(window);
        }
        let header = self.render_header(&theme, cx);
        let body = match &self.shown {
            Shown::Diff(doc) if doc.files().is_empty() => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .type_style(text::BODY)
                .text_color(theme.tertiary)
                .child("No changes")
                .into_any_element(),
            Shown::Diff(doc) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(self.render_files(doc, &theme, cx))
                .child(self.render_rows(doc, &theme, cx))
                .into_any_element(),
            Shown::Text { .. } => self.render_text(&theme, cx).into_any_element(),
            Shown::Loading => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .type_style(text::BODY)
                .text_color(theme.tertiary)
                .child("Loading changes…")
                .into_any_element(),
            Shown::Failed(e) => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(space::SM))
                .px(px(space::LG))
                .type_style(text::BODY)
                .text_color(theme.secondary)
                .debug_selector(|| "diff-failed".to_owned())
                .child("Cannot show the changes")
                .child(
                    div()
                        .type_style(text::CALLOUT)
                        .text_color(theme.tertiary)
                        .child(SharedString::from(e.clone())),
                )
                .into_any_element(),
        };
        div()
            .id("diff-pane")
            .debug_selector(|| "diff-pane".to_owned())
            .key_context(DIFF_CONTEXT)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::refresh_action))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::select_all))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|p, _, window, _| window.focus(&p.focus)),
            )
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(radius::LG))
            .overflow_hidden()
            // `theme.shadow`, not a fixed colour: gpui fills a shadow under
            // the whole card, so window glass clears it with the card (ADR 0176).
            .shadow(vec![BoxShadow {
                color: theme.shadow,
                offset: point(px(0.), px(1.)),
                blur_radius: px(space::XS),
                spread_radius: px(0.),
            }])
            .border_1()
            .border_color(if focused { theme.accent } else { theme.border })
            .bg(theme.card)
            .child(header)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Arc, Mutex};

    use fleet_proto::{FileDiff, FileStatus, Hunk, param_value::Value};
    use fleet_term::Palette;
    use gpui::{AppContext, Entity, TestAppContext, VisualTestContext, font, px};

    use super::*;
    use crate::app::app_state::{ActionJob, SessionApi};
    use crate::app::pane_view::InputSink;
    use crate::core::diff::RowKind;
    use crate::core::pane::PaneModel;
    use crate::core::session::{AgentRow, PaneId};
    use crate::core::spawn::SpawnRequest;

    /// A session answering actions from a queue, in the order asked.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<RunAction>>,
        answers: Mutex<VecDeque<Result<ActionResult, String>>>,
    }

    impl Fake {
        fn answer(&self, r: Result<ActionResult, String>) {
            self.answers.lock().unwrap().push_back(r);
        }
        fn calls(&self) -> Vec<RunAction> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl InputSink for Fake {
        fn input(&self, _: PaneId, _: Vec<u8>) {}
        fn resize(&self, _: PaneId, _: u16, _: u16) {}
    }

    impl SessionApi for Fake {
        fn agents(&self) -> Vec<AgentRow> {
            Vec::new()
        }
        fn spawn(&self, _: SpawnRequest, _: u16, _: u16, _: PaneId) -> Result<(), String> {
            Ok(())
        }
        fn kill(&self, _: u64) {}
        fn restart(&self, _: u64) {}
        fn restart_in_pane(&self, _: PaneId, _: u64, _: u16, _: u16) -> Result<(), String> {
            Ok(())
        }
        fn forget(&self, _: Vec<u64>) {}
        fn rename(&self, _: u64, _: String) {}
        fn clear_exited(&self) {}
        fn replaced(&self) -> HashMap<u64, u64> {
            HashMap::new()
        }
        fn open_pane(&self, _: PaneId, _: Option<u64>) -> Arc<Mutex<PaneModel>> {
            unreachable!()
        }
        fn attach(&self, _: PaneId, _: u64) {}
        fn close_pane(&self, _: PaneId) {}
        fn set_palette(&self, _: Palette) {}
        fn run_action(&self, call: RunAction) -> ActionJob {
            self.calls.lock().unwrap().push(call);
            let r = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err("nothing scripted".into()));
            Box::new(move || r)
        }
    }

    fn file(path: &str, body: Option<&str>) -> FileDiff {
        FileDiff {
            old_path: path.into(),
            new_path: path.into(),
            status: FileStatus::FileModified as i32,
            hunks_omitted: body.is_none(),
            hunks: body
                .map(|b| {
                    vec![Hunk {
                        old_start: 1,
                        old_lines: 1,
                        new_start: 1,
                        new_lines: 1,
                        body: b.as_bytes().to_vec(),
                        ..Default::default()
                    }]
                })
                .unwrap_or_default(),
            ..Default::default()
        }
    }

    fn view_of(files: Vec<FileDiff>) -> DiffView {
        DiffView {
            files_changed: files.len() as u32,
            files,
            ..Default::default()
        }
    }

    fn one(path: &str, body: &str) -> Result<ActionResult, String> {
        Ok(diff_result(view_of(vec![file(path, Some(body))])))
    }

    fn pane(cx: &mut TestAppContext, fake: &Arc<Fake>) -> Entity<DiffPane> {
        let session: Arc<dyn SessionApi> = fake.clone();
        cx.new(|cx| DiffPane::new(1, "a".into(), session, font("Menlo"), px(13.), cx))
    }

    /// Each shown row as `(file key, text)`.
    fn rows(p: &Entity<DiffPane>, cx: &mut TestAppContext) -> Vec<(String, String)> {
        p.read_with(cx, |p, _| {
            let d = p.doc().unwrap();
            (0..d.len())
                .map(|i| {
                    let r = d.row(i).unwrap();
                    (d.files()[r.file].key.clone(), r.text.clone())
                })
                .collect()
        })
    }

    fn against(call: &RunAction) -> Option<Value> {
        call.params.get("against").and_then(|v| v.value.clone())
    }

    #[gpui::test]
    fn a_files_reply_after_a_refresh_that_inserted_an_earlier_file_lands_on_its_key(
        cx: &mut TestAppContext,
    ) {
        let fake = Arc::new(Fake::default());
        let p = pane(cx, &fake);
        p.update(cx, |p, cx| {
            p.show_view(&view_of(vec![file("b.rs", None)]), cx)
        });
        fake.answer(one("b.rs", "-old\n+new\n"));
        p.update(cx, |p, cx| {
            p.toggle_file(0, cx);
            // The refresh's reply comes first: a.rs now sorts before b.rs.
            let refreshed = view_of(vec![file("a.rs", Some("-x\n+y\n")), file("b.rs", None)]);
            p.show_view(&refreshed, cx);
        });
        cx.run_until_parked();
        let shown = rows(&p, cx);
        assert_eq!(shown[0], ("a.rs".into(), "a.rs".into()));
        assert_eq!(shown[2], ("a.rs".into(), "x".into()));
        let b: Vec<_> = shown.iter().filter(|(k, _)| k == "b.rs").collect();
        assert_eq!(b.len(), 4, "{shown:?}");
        assert_eq!(b[3].1, "new");
        // b.rs was still on its way: it is not asked for twice.
        assert_eq!(fake.calls().len(), 1);
    }

    #[gpui::test]
    fn a_files_reply_under_the_old_against_is_dropped(cx: &mut TestAppContext) {
        let fake = Arc::new(Fake::default());
        let p = pane(cx, &fake);
        p.update(cx, |p, cx| {
            p.show_view(&view_of(vec![file("b.rs", None)]), cx)
        });
        fake.answer(one("b.rs", "-base\n+base\n"));
        fake.answer(Ok(diff_result(view_of(vec![file("b.rs", None)]))));
        fake.answer(one("b.rs", "-uncommitted\n+uncommitted\n"));
        p.update(cx, |p, cx| {
            p.toggle_file(0, cx);
            p.set_against(1, cx);
        });
        cx.run_until_parked();
        let texts: Vec<_> = rows(&p, cx).into_iter().map(|(_, t)| t).collect();
        assert!(texts.contains(&"uncommitted".to_owned()), "{texts:?}");
        assert!(!texts.contains(&"base".to_owned()), "{texts:?}");
        let calls = fake.calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            against(&calls[2]),
            Some(Value::String("uncommitted".into()))
        );
    }

    #[gpui::test]
    fn a_failed_load_shows_a_note_row(cx: &mut TestAppContext) {
        let fake = Arc::new(Fake::default());
        let p = pane(cx, &fake);
        p.update(cx, |p, cx| {
            p.show_view(&view_of(vec![file("b.rs", None)]), cx)
        });
        fake.answer(Err("connection lost".into()));
        p.update(cx, |p, cx| p.toggle_file(0, cx));
        assert_eq!(rows(&p, cx)[1].1, "Loading\u{2026}");
        cx.run_until_parked();
        let (kind, text) = p.read_with(cx, |p, _| {
            let r = p.doc().unwrap().row(1).unwrap();
            (r.kind, r.text.clone())
        });
        assert_eq!(kind, RowKind::Note);
        assert_eq!(text, "Cannot load this file: connection lost");
    }

    #[gpui::test]
    fn an_opened_omitted_file_stays_open_after_a_refresh(cx: &mut TestAppContext) {
        let fake = Arc::new(Fake::default());
        let p = pane(cx, &fake);
        p.update(cx, |p, cx| {
            p.show_view(&view_of(vec![file("b.rs", None)]), cx)
        });
        fake.answer(one("b.rs", "-1\n+2\n"));
        p.update(cx, |p, cx| p.toggle_file(0, cx));
        cx.run_until_parked();
        assert_eq!(rows(&p, cx).len(), 4);
        fake.answer(Ok(diff_result(view_of(vec![file("b.rs", None)]))));
        fake.answer(one("b.rs", "-1\n+3\n"));
        p.update(cx, |p, cx| p.refresh(cx));
        cx.run_until_parked();
        let texts: Vec<_> = rows(&p, cx).into_iter().map(|(_, t)| t).collect();
        assert_eq!(texts, ["b.rs", "@@ -1,1 +1,1 @@", "1", "3"]);
        assert!(p.read_with(cx, |p, _| !p.doc().unwrap().files()[0].collapsed));
    }

    fn window(cx: &mut TestAppContext) -> (Entity<DiffPane>, &mut VisualTestContext) {
        cx.update(bind_keys);
        let fake = Arc::new(Fake::default());
        let session: Arc<dyn SessionApi> = fake;
        let (p, cx) = cx.add_window_view(|_, cx| {
            DiffPane::new(1, "a".into(), session, font("Menlo"), px(13.), cx)
        });
        let two = view_of(vec![
            file("a.rs", Some("-x\n+y\n")),
            file("b.rs", Some("-p\n+q\n")),
        ]);
        p.update_in(cx, |p, window, cx| {
            p.show_view(&two, cx);
            window.focus(&p.focus);
        });
        cx.run_until_parked();
        (p, cx)
    }

    #[gpui::test]
    fn n_and_p_scroll_to_the_next_and_previous_hunk(cx: &mut TestAppContext) {
        let (p, cx) = window(cx);
        // a.rs: 0 header, 1 @@, 2-3; b.rs: 4 header, 5 @@, 6-7.
        cx.simulate_keystrokes("n");
        assert_eq!(p.read_with(cx, |p, _| p.top_row()), 1);
        cx.simulate_keystrokes("n");
        assert_eq!(
            p.read_with(cx, |p, _| (p.top_row(), p.selected_file)),
            (5, 1)
        );
        cx.simulate_keystrokes("p");
        assert_eq!(p.read_with(cx, |p, _| p.top_row()), 1);
        cx.simulate_keystrokes("alt-down");
        assert_eq!(p.read_with(cx, |p, _| p.top_row()), 5);
        cx.simulate_keystrokes("home");
        assert_eq!(p.read_with(cx, |p, _| p.top_row()), 0);
        // ⌘C with no selection copies the hunk under the top row.
        cx.simulate_keystrokes("n n cmd-c");
        let copied = cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(copied.as_deref(), Some("@@ -1,1 +1,1 @@\n-p\n+q\n"));
    }

    #[gpui::test]
    fn alt_space_collapses_and_expands_every_file(cx: &mut TestAppContext) {
        let (p, cx) = window(cx);
        cx.simulate_keystrokes("alt-space");
        let collapsed = p.read_with(cx, |p, _| {
            let d = p.doc().unwrap();
            (d.len(), d.files().iter().all(|f| f.collapsed))
        });
        assert_eq!(collapsed, (2, true));
        cx.simulate_keystrokes("alt-space");
        assert_eq!(p.read_with(cx, |p, _| p.doc().unwrap().len()), 8);
    }
}
