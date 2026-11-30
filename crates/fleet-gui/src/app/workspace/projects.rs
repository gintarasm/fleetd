//! Projects in the window (projects spec §4, ADR 0143): the titlebar's
//! picker and its menu, ⌘⌥P, and switching.

use gpui::{AppContext, Context, Window};

use super::{Modal, Workspace, with_workspace};
use crate::app::context_menu::{self, MenuLine};
use crate::app::picker_view::PickerView;
use crate::app::settings_window::{open_settings_at, settings_window};

use crate::core::palette::{Entry, project_items};
use crate::core::projects::{self, View};
use crate::core::session::PaneId;
use crate::core::settings::Section;

impl Workspace {
    /// Shows project `view` (`None`: All): its tabs, sidebar and graph.
    pub fn switch_project(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        // The selection and the choosers name the old view's rows and panes.
        self.row_selection = Default::default();
        self.choosers.clear();
        self.app.update(cx, |a, cx| a.switch_project(view, cx));
        self.focus_current(window, cx);
        cx.notify();
    }

    /// ⌘⌥P: a picker of All and the projects, each with its badge (the
    /// list is fetched again meanwhile). Not over a sheet; over the
    /// palette it opens instead of it, over itself it closes.
    pub fn open_project_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Modal::Palette(_, entries, _)) = &self.modal {
            let picker_open = entries.iter().all(|e| matches!(e, Entry::Project(_)));
            self.close_modal(window, cx);
            if picker_open {
                return;
            }
        }
        if self.has_modal() {
            return;
        }
        let app = self.app.read(cx);
        if !app.offers_projects() {
            return;
        }
        let rows = project_items(app.projects(), app.badges(), app.project());
        let (entries, items): (Vec<Entry>, Vec<_>) = rows.into_iter().unzip();
        let recents = self.palette_recents.clone();
        let picker = cx.new(|cx| PickerView::new(items, recents, "Switch to project", cx));
        let sub = cx.subscribe_in(&picker, window, Self::palette_event);
        picker.read(cx).focus(window, cx);
        self.modal = Some(Modal::Palette(picker, entries, sub));
        self.app.update(cx, |a, cx| a.fetch_projects(cx));
        cx.notify();
    }

    /// The titlebar picker's click: a native menu of All and each project
    /// (with its badge), then New Project… and Edit Projects…; the list is
    /// fetched again for next time. Without native menus, the ⌘⌥P picker.
    pub fn open_project_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.app.update(cx, |a, cx| a.fetch_projects(cx));
        let app = self.app.read(cx);
        let items = projects::menu_items(app.projects(), app.badges(), app.project());
        let mut lines: Vec<Option<MenuLine>> = items
            .iter()
            .map(|(_, title, checked)| {
                Some(MenuLine {
                    title: title.clone(),
                    enabled: true,
                    shortcut: None,
                    checked: *checked,
                })
            })
            .collect();
        lines.push(None);
        for title in ["New Project…", "Edit Projects…"] {
            lines.push(Some(MenuLine {
                title: title.to_owned(),
                enabled: true,
                shortcut: None,
                checked: false,
            }));
        }
        let views: Vec<View> = items.into_iter().map(|(v, _, _)| v).collect();
        let shown = context_menu::show(lines, cx, move |index, cx| {
            let n = views.len();
            if let Some(view) = views.get(index).cloned() {
                with_workspace(cx, |ws, window, cx| ws.switch_project(view, window, cx));
            } else if index == n + 1 {
                open_projects_settings(true, cx);
            } else if index == n + 2 {
                open_projects_settings(false, cx);
            }
        });
        if !shown {
            self.open_project_picker(window, cx);
        }
    }

    /// A pick of an agent (palette, ⌃Tab, Search All, sidebar row,
    /// notification, toast, status menu, ⌘J): its project is shown first
    /// when another one is (projects spec §4), then the pane already
    /// showing it, else the focused pane (ADR 0165). Returns that pane.
    pub fn reveal_in_project(
        &mut self,
        agent: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PaneId {
        let switches = {
            let app = self.app.read(cx);
            app.projects_listed()
                && projects::reveal_view(app.project(), app.membership().project_of(agent))
                    .is_some()
        };
        if switches {
            self.row_selection = Default::default();
            self.choosers.clear();
        }
        let pane = self.app.update(cx, |a, cx| a.reveal_in_project(agent, cx));
        self.focus_current(window, cx);
        cx.notify();
        pane
    }
}

/// Settings › Projects, with a new project's form open if `new`.
pub(crate) fn open_projects_settings(new: bool, cx: &mut gpui::App) {
    open_settings_at(Section::Projects, cx);
    if new && let Some(handle) = settings_window(cx) {
        let _ = handle.update(cx, |w, window, cx| w.new_project(window, cx));
    }
}
