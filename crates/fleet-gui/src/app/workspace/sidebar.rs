//! The sidebar: its filter, groups, rows, peek and dropped files.

use gpui::{App, AppContext, ClipboardItem, Context, Entity, ExternalPaths, KeyDownEvent, Window};

use super::{Modal, Workspace, with_workspace};
use crate::app::context_menu::{self, MenuLine};
use crate::app::keymap::FocusFilter;
use crate::app::peek_view::{PeekEvent, PeekView};
use crate::app::sidebar_view::{SidebarRing, tab_title};
use crate::core::broadcast::RowClick;
use crate::core::keyboard_nav::{TreeStep, next_row, tree_arrow};
use crate::core::labels::{CHIP_MENU, ChipMenuItem, ChipTarget};
use crate::core::menus::group_menu;
use crate::core::peek::sidebar_target;
use crate::core::session::PaneId;
use crate::core::sidebar::{
    Filter, GroupBy, SidebarGroup, StatusFilter, group_agents_by, narrow_groups,
};
use crate::core::sidebar_tree::Disclosure;

impl Workspace {
    /// Files from Finder dropped on `agent`'s sidebar row.
    pub(crate) fn drop_paths_on_agent(
        &mut self,
        agent: u64,
        paths: &ExternalPaths,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal() {
            return;
        }
        let paths: Vec<String> = paths
            .paths()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        self.app
            .update(cx, |a, cx| a.drop_paths_on_agent(agent, &paths, cx));
    }

    /// The peek, while it is open (ADR 0103).
    pub fn peek(&self) -> Option<&Entity<PeekView>> {
        match &self.modal {
            Some(Modal::Peek(p, _)) => Some(p),
            _ => None,
        }
    }

    /// Peeks at `agent_id` in a popover, without changing the layout. One
    /// peek at a time: another one open is replaced. Not over a sheet.
    pub fn open_peek(&mut self, agent_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.peek().is_none() && self.has_modal() {
            return;
        }
        if !self
            .app
            .read(cx)
            .agents
            .iter()
            .any(|r| r.info.id == agent_id)
        {
            return;
        }
        let app = self.app.clone();
        let view = cx.new(|cx| PeekView::new(app, agent_id, cx));
        let sub = cx.subscribe_in(&view, window, Self::peek_event);
        view.read(cx).focus(window, cx);
        self.modal = Some(Modal::Peek(view, sub));
        cx.notify();
    }

    /// What Peek (palette, Agent menu) looks at: the sidebar's selected
    /// row, else the focused pane's agent.
    pub(super) fn peek_target(&self, cx: &App) -> Option<u64> {
        let app = self.app.read(cx);
        sidebar_target(&self.row_selection)
            .or_else(|| app.layout().agent(app.focused()))
            .filter(|id| app.agents.iter().any(|r| r.info.id == *id))
    }

    /// Peek from the palette or the Agent menu (#230).
    pub(super) fn peek_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.peek_target(cx) {
            self.open_peek(id, window, cx);
        }
    }

    fn peek_event(
        &mut self,
        _: &Entity<PeekView>,
        event: &PeekEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match *event {
            PeekEvent::Close => self.close_modal(window, cx),
            PeekEvent::OpenInPane(id) => {
                self.close_modal(window, cx);
                if self.graph_shown {
                    self.graph_shown = false;
                    self.watch_message_lines(cx);
                    self.close_graph_panel(window, cx);
                }
                self.reveal_in_project(id, window, cx);
            }
        }
    }

    /// The sidebar's groups under its filter and the target's collapsed
    /// groups.
    pub(super) fn sidebar_groups(&self, cx: &App) -> Vec<SidebarGroup> {
        let app = self.app.read(cx);
        let filter = Filter {
            query: self.filter_field.read(cx).text().to_owned(),
            status: self.status_filter,
        };
        let titles = &app.titles;
        narrow_groups(
            group_agents_by(app.shown_agents(), &app.home, app.group_by()),
            &app.home,
            &filter,
            &|r| tab_title(r, titles),
            &app.statuses,
            &app.collapsed_groups(),
            app.disclosure(),
            app.finishing(super::now_ms()),
        )
    }

    /// ⌥⌘F: the keyboard goes to the sidebar's filter field.
    pub(super) fn focus_filter(
        &mut self,
        _: &FocusFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal() {
            return;
        }
        window.focus(self.filter_field.read(cx).focus_handle());
    }

    /// A click on the sidebar's tabs gives them the keyboard, so typing
    /// filters (a click on a tab then focuses its pane).
    pub(crate) fn focus_sidebar(&mut self, window: &mut Window, _: &mut Context<Self>) {
        window.focus(&self.sidebar_focus);
    }

    /// A key typed while the sidebar's tabs have the keyboard starts the
    /// filter with it.
    pub(crate) fn sidebar_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.sidebar_focus.is_focused(window) {
            return;
        }
        let m = &ev.keystroke.modifiers;
        if m.platform || m.control {
            return;
        }
        if ev.keystroke.key == "escape" {
            self.row_selection.clear();
            self.focus_current(window, cx);
            cx.stop_propagation();
            return;
        }
        if !m.alt && self.list_key(&ev.keystroke.key, m.shift, window, cx) {
            cx.stop_propagation();
            return;
        }
        // Space peeks at the selected row, as Quick Look (ADR 0103).
        if ev.keystroke.key == "space"
            && !m.alt
            && !m.shift
            && let Some(id) = sidebar_target(&self.row_selection)
        {
            self.open_peek(id, window, cx);
            cx.stop_propagation();
            return;
        }
        let Some(text) = ev
            .keystroke
            .key_char
            .clone()
            .filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
        else {
            return;
        };
        let field = self.filter_field.clone();
        window.focus(field.read(cx).focus_handle());
        field.update(cx, |f, cx| f.insert(&text, cx));
        cx.stop_propagation();
    }

    /// The arrows and Return in the list (ADR 0172). True when `key` was
    /// one of them.
    fn list_key(
        &mut self,
        key: &str,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match (key, shift) {
            ("up", _) => self.step_row(-1, shift, cx),
            ("down", _) => self.step_row(1, shift, cx),
            ("left", false) => self.tree_key(true, cx),
            ("right", false) => self.tree_key(false, cx),
            ("enter", false) => {
                let drawn = self
                    .row_selection
                    .anchor()
                    .filter(|&a| drawn_order(&self.sidebar_groups(cx)).contains(&a));
                if let Some(id) = drawn {
                    self.row_selection.move_to(id);
                    self.reveal_in_project(id, window, cx);
                }
            }
            _ => return false,
        }
        true
    }

    /// The title of the collapsed group that hides `agent`'s row, with
    /// how many rows are drawn above its header.
    fn folded_group_of(
        &self,
        agent: u64,
        groups: &[SidebarGroup],
        cx: &App,
    ) -> Option<(String, usize)> {
        let app = self.app.read(cx);
        let title = group_agents_by(app.shown_agents(), &app.home, app.group_by())
            .into_iter()
            .find(|g| g.agents.iter().any(|r| r.info.id == agent))?
            .title;
        let at = groups
            .iter()
            .position(|g| g.title == title && g.collapsed)?;
        let above = groups[..at].iter().map(|g| g.agents.len()).sum();
        Some((title, above))
    }

    /// Where the sidebar's focus ring goes: the anchor row, or the header
    /// of the collapsed group that hides it.
    pub(super) fn sidebar_ring(&self, groups: &[SidebarGroup], cx: &App) -> Option<SidebarRing> {
        let anchor = self.row_selection.anchor()?;
        if drawn_order(groups).contains(&anchor) {
            return Some(SidebarRing::Row(anchor));
        }
        self.folded_group_of(anchor, groups, cx)
            .map(|(title, _)| SidebarRing::Group(title))
    }

    /// ↑ or ↓ (`delta`), from the anchor row, else the focused pane's
    /// agent; with ⇧ the selection is extended.
    fn step_row(&mut self, delta: i32, extend: bool, cx: &mut Context<Self>) {
        let groups = self.sidebar_groups(cx);
        let order = drawn_order(&groups);
        let current = {
            let app = self.app.read(cx);
            app.layout().agent(app.focused())
        };
        let from = self.row_selection.anchor().or(current);
        // From a row in a collapsed group: step from the group's place.
        let mut steps = order.clone();
        if let Some(from) = from.filter(|f| !order.contains(f)) {
            if let Some((_, above)) = self.folded_group_of(from, &groups, cx) {
                steps.insert(above, from);
            } else if let Some(at) = self.drawn_ancestor(from, &order, cx) {
                // A finished agent folded into the list (ADR 0194): step
                // from just under the agent that spawned it.
                steps.insert(at + 1, from);
            }
        }
        let Some(next) = next_row(&steps, from, delta).filter(|n| order.contains(n)) else {
            return;
        };
        if extend {
            self.row_selection.extend_to(next, &order, current);
        } else {
            self.row_selection.move_to(next);
        }
        self.show_cursor(cx);
    }

    /// Where in `order` (the rows drawn) the nearest drawn ancestor of
    /// `agent` is.
    fn drawn_ancestor(&self, agent: u64, order: &[u64], cx: &App) -> Option<usize> {
        let agents = &self.app.read(cx).agents;
        let parent = |id: u64| {
            agents
                .iter()
                .find(|r| r.info.id == id)
                .and_then(|r| fleet_client::tree::parent_of(&r.info))
        };
        let mut at = agent;
        // Bounded: a parent loop cannot hold the walk.
        for _ in 0..agents.len() {
            at = parent(at)?;
            if let Some(i) = order.iter().position(|&id| id == at) {
                return Some(i);
            }
        }
        None
    }

    /// ← or → on the anchor row: its children, its parent or its group.
    fn tree_key(&mut self, left: bool, cx: &mut Context<Self>) {
        let Some(anchor) = self.row_selection.anchor() else {
            return;
        };
        let groups = self.sidebar_groups(cx);
        let found = groups.iter().find_map(|g| {
            let at = g.agents.iter().position(|r| r.info.id == anchor)?;
            Some((g, at))
        });
        let Some((group, at)) = found else {
            if !left && let Some((title, _)) = self.folded_group_of(anchor, &groups, cx) {
                self.toggle_group(&title, cx);
                self.show_cursor(cx);
            }
            return;
        };
        let typed = !self.filter_field.read(cx).text().trim().is_empty();
        let filtering = typed || self.status_filter != StatusFilter::All;
        match tree_arrow(left, &group.layout, at, !filtering, !typed) {
            Some(TreeStep::ToggleRow) => {
                self.toggle_disclosure(anchor, group.layout[at].disclosure == Disclosure::Open, cx);
            }
            Some(TreeStep::Select(parent)) => {
                self.row_selection.move_to(group.agents[parent].info.id);
                self.show_cursor(cx);
            }
            Some(TreeStep::CloseGroup) => self.toggle_group(&group.title, cx),
            None => {}
        }
    }

    /// The next frame scrolls the list to the anchor row.
    fn show_cursor(&mut self, cx: &mut Context<Self>) {
        self.sidebar_scroll.request();
        cx.notify();
    }

    /// ↓ in the filter field: the list gets the keyboard, on its first
    /// row. Taken before the field, which would move its caret.
    pub(crate) fn filter_capture_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = &ev.keystroke.modifiers;
        if ev.keystroke.key != "down" || m.platform || m.control || m.alt || m.shift {
            return;
        }
        let Some(&first) = drawn_order(&self.sidebar_groups(cx)).first() else {
            return;
        };
        self.row_selection.move_to(first);
        window.focus(&self.sidebar_focus);
        self.show_cursor(cx);
        cx.stop_propagation();
    }

    /// In the filter field: Escape clears it, then gives the keyboard
    /// back to the focused pane; Enter shows the first agent listed.
    pub(crate) fn filter_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev.keystroke.key.as_str() {
            "escape" => {
                if self.filter_field.read(cx).text().is_empty() {
                    self.focus_current(window, cx);
                } else {
                    self.filter_field
                        .update(cx, |f, cx| f.set_text(String::new(), cx));
                }
                cx.stop_propagation();
            }
            "enter" => {
                let first = self
                    .sidebar_groups(cx)
                    .iter()
                    .find_map(|g| g.agents.first().map(|r| r.info.id));
                if let Some(id) = first {
                    self.reveal_in_project(id, window, cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    pub(crate) fn set_status_filter(&mut self, filter: StatusFilter, cx: &mut Context<Self>) {
        self.status_filter = filter;
        cx.notify();
    }

    /// Opens or folds `id`'s children; `open_now`: they are drawn.
    /// Not while a filter holds every branch open: nothing would change
    /// on screen, yet the fold would be saved (ADR 0172, 0192).
    pub(crate) fn toggle_disclosure(&mut self, id: u64, open_now: bool, cx: &mut Context<Self>) {
        let typed = !self.filter_field.read(cx).text().trim().is_empty();
        if typed || self.status_filter != StatusFilter::All {
            return;
        }
        self.app
            .update(cx, |a, cx| a.toggle_disclosure(id, open_now, cx));
    }

    /// A group's Finished header: opens or closes its list (ADR 0194).
    pub(crate) fn toggle_finished(&mut self, title: &str, cx: &mut Context<Self>) {
        self.app.update(cx, |a, cx| a.toggle_finished(title, cx));
    }

    /// The link in a finished agent's note (a PR), in the browser.
    pub(crate) fn open_finished_link(&mut self, url: &str, cx: &mut Context<Self>) {
        cx.open_url(url);
    }

    pub(crate) fn toggle_group(&mut self, title: &str, cx: &mut Context<Self>) {
        self.app.update(cx, |a, cx| a.toggle_group(title, cx));
    }

    /// The sidebar's groups (as grouped now, whatever the filter): how
    /// many are expanded and how many collapsed.
    pub(super) fn group_counts(&self, cx: &App) -> (usize, usize) {
        let collapsed = self.app.read(cx).collapsed_groups();
        let titles = self.group_titles(cx);
        let folded = titles.iter().filter(|t| collapsed.contains(*t)).count();
        (titles.len() - folded, folded)
    }

    fn group_titles(&self, cx: &App) -> Vec<String> {
        let app = self.app.read(cx);
        group_agents_by(app.shown_agents(), &app.home, app.group_by())
            .into_iter()
            .map(|g| g.title)
            .collect()
    }

    /// Collapses (or expands) every sidebar group shown (#230).
    pub(crate) fn fold_all_groups(&mut self, collapse: bool, cx: &mut Context<Self>) {
        let collapsed = self.app.read(cx).collapsed_groups();
        let change: Vec<String> = self
            .group_titles(cx)
            .into_iter()
            .filter(|t| collapsed.contains(t) != collapse)
            .collect();
        self.app.update(cx, |a, cx| {
            for title in &change {
                a.toggle_group(title, cx);
            }
        });
    }

    /// Groups the sidebar `by` folder or repository (ADR 0085).
    pub(crate) fn set_group_by(&mut self, by: GroupBy, cx: &mut Context<Self>) {
        self.app.update(cx, |a, cx| a.set_group_by(by, cx));
    }

    /// A group header's native menu (at the right-click being handled):
    /// group by folder or by repository.
    pub(crate) fn open_group_menu(&mut self, cx: &mut Context<Self>) {
        let items = group_menu(self.app.read(cx).group_by());
        let lines = items
            .iter()
            .map(|&(by, checked)| {
                Some(MenuLine {
                    title: by.title().to_owned(),
                    enabled: true,
                    shortcut: None,
                    checked,
                })
            })
            .collect();
        context_menu::show(lines, cx, move |index, cx| {
            if let Some(&(by, _)) = items.get(index) {
                with_workspace(cx, |ws, _, cx| ws.set_group_by(by, cx));
            }
        });
    }

    /// The `input` bench's panes: `agent` in the focused pane (returned)
    /// and each of `extra` in a new split; the focus returns to the first.
    pub(crate) fn bench_open(
        &mut self,
        agent: u64,
        extra: &[u64],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PaneId {
        let pane = self.app.read(cx).focused();
        self.show_agent(agent, window, cx);
        for &id in extra {
            self.app.update(cx, |a, cx| a.open_in_new_split(id, cx));
        }
        self.focus_pane(pane, window, cx);
        pane
    }

    /// A click on a row's label chip: the sidebar filter gets `key=value`,
    /// or loses it on a second click.
    /// Approves or denies an agent's pending spawn (ADR 0079).
    pub(crate) fn decide_spawn(&mut self, id: u64, approve: bool, cx: &mut Context<Self>) {
        self.app.read(cx).decide_spawn(id, approve);
    }

    /// A click on a row's role chip (ADR 0135): `role:<name>` in the
    /// filter, or out of it on a second click.
    /// ⌥-click on a chip, or its menu's Filter: the chip's word in the
    /// sidebar filter, or out of it again (ADR 0162).
    pub(crate) fn filter_by_chip(&mut self, target: &ChipTarget, cx: &mut Context<Self>) {
        let query = target.filter(self.filter_field.read(cx).text());
        self.filter_field.update(cx, |f, cx| f.set_text(query, cx));
        cx.notify();
    }

    /// A chip's native menu (at the right-click being handled): Filter by
    /// and Copy its word (ADR 0162).
    pub(crate) fn open_chip_menu(&mut self, target: ChipTarget, cx: &mut Context<Self>) {
        let lines = CHIP_MENU
            .iter()
            .map(|item| {
                Some(MenuLine {
                    title: item.title(&target),
                    enabled: true,
                    shortcut: None,
                    checked: false,
                })
            })
            .collect();
        context_menu::show(lines, cx, move |index, cx| {
            if let Some(&item) = CHIP_MENU.get(index) {
                with_workspace(cx, |ws, _, cx| ws.chip_menu_pick(&target, item, cx));
            }
        });
    }

    /// A pick in a chip's menu.
    pub(crate) fn chip_menu_pick(
        &mut self,
        target: &ChipTarget,
        item: ChipMenuItem,
        cx: &mut Context<Self>,
    ) {
        match item {
            ChipMenuItem::Filter => self.filter_by_chip(target, cx),
            ChipMenuItem::Copy => cx.write_to_clipboard(ClipboardItem::new_string(target.word())),
        }
    }

    /// A click on a sidebar row: ⌘ or ⇧ held picks rows (ADR 0083);
    /// a plain click reveals the agent (ADR 0165).
    pub(crate) fn row_click(
        &mut self,
        agent_id: u64,
        cmd: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order = drawn_order(&self.sidebar_groups(cx));
        let current = {
            let app = self.app.read(cx);
            app.layout().agent(app.focused())
        };
        match self
            .row_selection
            .click(agent_id, cmd, shift, &order, current)
        {
            RowClick::Show => {
                self.reveal_in_project(agent_id, window, cx);
            }
            RowClick::Selected => cx.notify(),
        }
    }
}

/// The agents of `groups` as drawn, top to bottom.
fn drawn_order(groups: &[SidebarGroup]) -> Vec<u64> {
    groups
        .iter()
        .flat_map(|g| g.agents.iter().map(|r| r.info.id))
        .collect()
}
