//! Settings › Projects (projects spec §4): the daemon's projects, with New,
//! Edit and Delete as forms over the `projects.*` actions. What a form
//! sends is `core::projects::ProjectForm`; this only draws it.

use gpui::{
    AnyElement, AppContext, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};

use super::controls::{ButtonKind, button, error_text, setting_group, setting_row, tab_stop};
use super::settings_window::{SettingsWindow, dim_line, settings_window};
use super::text_field::TextField;
use super::theme::{Theme, Typography};
use crate::core::projects::{ProjectForm, delete_call};
use crate::core::sidebar::tilde;
use crate::core::style::{space, text};

/// The open form's fields.
pub(crate) struct FormFields {
    /// The project edited; `None`: a new one.
    pub editing: Option<String>,
    pub name: Entity<TextField>,
    pub folders: Entity<TextField>,
    pub default_folder: Entity<TextField>,
}

/// What Settings › Projects holds besides the list (the app's).
#[derive(Default)]
pub(crate) struct ProjectsPane {
    pub form: Option<FormFields>,
    /// Why the last edit failed.
    pub error: Option<String>,
    /// The project whose Delete was clicked once (a second click deletes).
    pub confirm_delete: Option<String>,
    /// An edit is on its way.
    pub busy: bool,
}

impl SettingsWindow {
    /// Opens a new project's form (Settings › Projects, New Project…).
    pub fn new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_project_form(ProjectForm::default(), window, cx);
    }

    /// Opens project `name`'s form.
    pub fn edit_project(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let form = self
            .app
            .read(cx)
            .projects()
            .iter()
            .find(|p| p.name == name)
            .map(ProjectForm::edit);
        if let Some(form) = form {
            self.open_project_form(form, window, cx);
        }
    }

    fn open_project_form(
        &mut self,
        form: ProjectForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.section != crate::core::settings::Section::Projects {
            self.show_section(crate::core::settings::Section::Projects, cx);
        }
        let name = cx.new(|cx| TextField::new(form.name, "rent-web", cx).tab_stop());
        let folders = cx.new(|cx| {
            TextField::new(
                form.folders,
                "~/Developer/rent-web, ~/Developer/rent-api",
                cx,
            )
            .tab_stop()
        });
        let default_folder = cx.new(|cx| {
            TextField::new(form.default_folder, "Empty: the first folder", cx).tab_stop()
        });
        window.focus(name.read(cx).focus_handle());
        self.projects.form = Some(FormFields {
            editing: form.editing,
            name,
            folders,
            default_folder,
        });
        self.projects.error = None;
        self.projects.confirm_delete = None;
        cx.notify();
    }

    /// The open form as typed.
    pub fn project_form(&self, cx: &gpui::App) -> Option<ProjectForm> {
        let f = self.projects.form.as_ref()?;
        Some(ProjectForm {
            editing: f.editing.clone(),
            name: f.name.read(cx).text().to_owned(),
            folders: f.folders.read(cx).text().to_owned(),
            default_folder: f.default_folder.read(cx).text().to_owned(),
        })
    }

    /// Types into the open form's fields (tests).
    #[cfg(test)]
    pub fn set_project_fields(&mut self, name: &str, folders: &str, cx: &mut Context<Self>) {
        if let Some(f) = &self.projects.form {
            let (name, folders) = (name.to_owned(), folders.to_owned());
            f.name.update(cx, |t, cx| t.set_text(name, cx));
            f.folders.update(cx, |t, cx| t.set_text(folders, cx));
        }
    }

    /// The form's field holding the keyboard, if any.
    pub(crate) fn project_field_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.projects.form.as_ref().is_some_and(|f| {
            [&f.name, &f.folders, &f.default_folder]
                .iter()
                .any(|t| t.read(cx).focus_handle().is_focused(window))
        })
    }

    /// Save: runs `projects.new` or `projects.edit`; the form closes once
    /// the daemon took it, else it shows why not.
    pub fn save_project(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.project_form(cx) else {
            return;
        };
        if self.projects.busy {
            return;
        }
        let call = match form.call() {
            Ok(c) => c,
            Err(e) => {
                self.projects.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.projects.busy = true;
        self.projects.error = None;
        let rename = form.rename();
        self.app.update(cx, |a, cx| {
            a.run_project_edit(call, rename, |outcome, cx| edit_done(outcome, true, cx), cx)
        });
        cx.notify();
    }

    pub fn cancel_project(&mut self, cx: &mut Context<Self>) {
        self.projects.form = None;
        self.projects.error = None;
        cx.notify();
    }

    /// Delete: the first click asks ("Delete rent-web?"), the second runs
    /// `projects.delete` (its agents and files are never touched).
    pub fn delete_project(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.projects.confirm_delete.as_deref() != Some(name) {
            self.projects.confirm_delete = Some(name.to_owned());
            cx.notify();
            return;
        }
        if self.projects.busy {
            return;
        }
        self.projects.busy = true;
        self.projects.confirm_delete = None;
        self.projects.error = None;
        let call = delete_call(name);
        self.app.update(cx, |a, cx| {
            a.run_project_edit(call, None, |outcome, cx| edit_done(outcome, false, cx), cx)
        });
        cx.notify();
    }

    /// Settings › Projects: the projects in a group, then the open form
    /// in another, with the shared rows (ADR 0163).
    pub(crate) fn projects_section(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let app = self.app.read(cx);
        let home = app.home.clone();
        let mut list = setting_group("projects", theme).title("Projects");
        if !app.has_projects() {
            list = list.row(dim_line(
                "This fleetd has no projects workflow (update fleetd)",
                theme,
            ));
        } else if let Some(e) = app.projects_error() {
            list = list.row(
                error_text(
                    SharedString::from(format!("Cannot list projects: {e}")),
                    theme,
                )
                .debug_selector(|| "projects-list-error".to_owned()),
            );
        } else if !app.projects_listed() {
            list = list.row(dim_line("Listing…", theme));
        } else if app.projects().is_empty() {
            list = list.row(dim_line("No projects yet", theme));
        }
        for (i, p) in app.projects().iter().enumerate() {
            let folders: Vec<String> = p.folders.iter().map(|f| tilde(f, &home)).collect();
            let mut detail = folders.join(", ");
            if let Some(d) = &p.default_folder {
                detail.push_str(&format!(" · new agents in {}", tilde(d, &home)));
            }
            let edit_name = p.name.clone();
            let delete_name = p.name.clone();
            let asking = self.projects.confirm_delete.as_deref() == Some(p.name.as_str());
            let delete_label = if asking {
                format!("Delete {}?", p.name)
            } else {
                "Delete".to_owned()
            };
            list = list.row(
                div()
                    .id(("project-row", i))
                    .debug_selector(move || format!("project-row-{i}"))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space::SM))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().child(SharedString::from(p.name.clone())))
                            .child(
                                div()
                                    .type_style(text::CALLOUT)
                                    .text_color(theme.secondary)
                                    .truncate()
                                    .child(SharedString::from(detail)),
                            ),
                    )
                    .child(
                        tab_stop(
                            button(
                                ("project-edit", i),
                                "Edit",
                                theme,
                                ButtonKind::Secondary,
                                true,
                            ),
                            theme,
                        )
                        .debug_selector(move || format!("project-edit-{i}"))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.edit_project(&edit_name, window, cx);
                            },
                        )),
                    )
                    .child(
                        tab_stop(
                            button(
                                ("project-delete", i),
                                delete_label,
                                theme,
                                if asking {
                                    ButtonKind::Primary
                                } else {
                                    ButtonKind::Secondary
                                },
                                true,
                            ),
                            theme,
                        )
                        .debug_selector(move || format!("project-delete-{i}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.delete_project(&delete_name, cx);
                        })),
                    ),
            );
        }
        let mut body: Vec<AnyElement> = Vec::new();
        match &self.projects.form {
            Some(f) => {
                body.push(list.into_any_element());
                let title = match &f.editing {
                    Some(n) => format!("Edit {n}"),
                    None => "New project".to_owned(),
                };
                let field = |field: &Entity<TextField>| {
                    div()
                        .w_full()
                        .on_mouse_down(MouseButton::Left, super::settings_window::keep_focus)
                        .child(field.clone())
                };
                body.push(
                    div()
                        .debug_selector(|| "project-form".to_owned())
                        .child(
                            setting_group("project-form", theme)
                                .title(title)
                                .row(setting_row("project-name", "Name", field(&f.name), theme))
                                .row(setting_row(
                                    "project-folders",
                                    "Folders",
                                    field(&f.folders),
                                    theme,
                                ))
                                .row(setting_row(
                                    "project-default-folder",
                                    "New agents in",
                                    field(&f.default_folder),
                                    theme,
                                ))
                                .below(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(space::SM))
                                        .child(
                                            tab_stop(
                                                button(
                                                    "project-save",
                                                    // Off while saving: say so.
                                                    if self.projects.busy {
                                                        "Saving…"
                                                    } else {
                                                        "Save"
                                                    },
                                                    theme,
                                                    ButtonKind::Primary,
                                                    !self.projects.busy,
                                                ),
                                                theme,
                                            )
                                            .debug_selector(|| "project-save".to_owned())
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.save_project(cx)),
                                            ),
                                        )
                                        .child(
                                            tab_stop(
                                                button(
                                                    "project-cancel",
                                                    "Cancel",
                                                    theme,
                                                    ButtonKind::Secondary,
                                                    true,
                                                ),
                                                theme,
                                            )
                                            .on_click(
                                                cx.listener(|this, _, _, cx| {
                                                    this.cancel_project(cx)
                                                }),
                                            ),
                                        ),
                                ),
                        )
                        .into_any_element(),
                );
            }
            None => {
                list = list.below(
                    div().flex().flex_row().child(
                        tab_stop(
                            button(
                                "project-new",
                                "New Project…",
                                theme,
                                ButtonKind::Secondary,
                                app.has_projects(),
                            ),
                            theme,
                        )
                        .debug_selector(|| "project-new".to_owned())
                        .on_click(cx.listener(|this, _, window, cx| this.new_project(window, cx))),
                    ),
                );
                body.push(list.into_any_element());
            }
        }
        if let Some(e) = &self.projects.error {
            body.push(
                error_text(SharedString::from(e.clone()), theme)
                    .debug_selector(|| "project-error".to_owned())
                    .into_any_element(),
            );
        }
        body.push(
            div()
                .type_style(text::SUBHEADLINE)
                .text_color(theme.tertiary)
                .child(
                    "Folders are the daemon's: ~ is its home. An agent belongs by its project \
                     label, else by its folder.",
                )
                .into_any_element(),
        );
        body
    }
}

/// An edit came back: the form closes (`closes`) once it went through,
/// else its error shows.
fn edit_done(outcome: Result<String, String>, closes: bool, cx: &mut gpui::App) {
    let Some(handle) = settings_window(cx) else {
        return;
    };
    let _ = handle.update(cx, |w, _, cx| {
        w.projects.busy = false;
        match outcome {
            Ok(_) => {
                if closes {
                    w.projects.form = None;
                }
                w.projects.error = None;
            }
            Err(e) => w.projects.error = Some(e),
        }
        cx.notify();
    });
}
