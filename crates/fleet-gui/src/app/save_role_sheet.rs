//! The Save as role sheet (ADR 0135; the M4b spec §7): Name, Description,
//! Command, Models (only when the copied role lists them, ADR 0177),
//! Instructions (multi-line), "Use this folder" and Labels,
//! prefilled from an agent, its role snapshot, or the New agent sheet
//! (`core::roles::SaveDraft`). Save sends `SaveRole` through the
//! workspace; a name that exists asks "Replace?" first.

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, px,
};

use super::controls::{
    ButtonKind, button, check_box, error_text, field_label, move_focus, return_is_not_a_click,
    sheet_card, sheet_title, tab_stop,
};
use super::text_field::TextField;
use super::theme::{Typography, current as theme};
use crate::core::roles::SaveDraft;
use crate::core::style::{space, text};

pub enum SaveRoleEvent {
    Save(Box<fleet_proto::SaveRole>),
    Cancel,
}

pub struct SaveRoleSheet {
    pub(crate) name: Entity<TextField>,
    pub(crate) description: Entity<TextField>,
    pub(crate) command: Entity<TextField>,
    pub(crate) instructions: Entity<TextField>,
    pub(crate) labels: Entity<TextField>,
    pub(crate) models: Entity<TextField>,
    /// [`SaveDraft::has_models`]: the Models field is shown.
    has_models: bool,
    pub(crate) use_folder: bool,
    folder: String,
    /// Kept from a snapshot (fields the sheet does not show).
    base: Option<fleet_proto::RoleSpec>,
    /// The name exists: Save replaces it (after the user saw why).
    pub(crate) replace: bool,
    /// The name `replace` was asked for.
    replace_name: String,
    /// A save is on its way.
    pub(crate) saving: bool,
    pub(crate) error: Option<String>,
    _name_changed: gpui::Subscription,
}

impl EventEmitter<SaveRoleEvent> for SaveRoleSheet {}

impl SaveRoleSheet {
    pub fn new(draft: SaveDraft, cx: &mut Context<Self>) -> Self {
        let has_models = draft.has_models();
        let field = |text: String, placeholder: &str, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_owned();
            cx.new(move |cx| TextField::new(text, &placeholder, cx).tab_stop())
        };
        let name = field(draft.name, "Role name", cx);
        let description = field(draft.description, "Optional: what it does", cx);
        let command = field(draft.command, "Program and arguments", cx);
        let instructions = cx.new(|cx| {
            TextField::multiline(
                draft.instructions,
                "Optional: the agent's instructions",
                5,
                cx,
            )
            .tab_stop()
        });
        let labels = field(draft.labels, "key=value, key=value", cx);
        let models = field(draft.models, "None", cx);
        // Another name: the sheet asks again if that one exists too.
        let name_changed = cx.observe(&name, |this: &mut Self, name, cx| {
            if this.replace && name.read(cx).text() != this.replace_name {
                this.replace = false;
                this.error = None;
                cx.notify();
            }
        });
        SaveRoleSheet {
            name,
            description,
            command,
            instructions,
            labels,
            models,
            has_models,
            use_folder: draft.use_folder,
            folder: draft.folder,
            base: draft.base,
            replace: false,
            replace_name: String::new(),
            saving: false,
            error: None,
            _name_changed: name_changed,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &App) {
        window.focus(self.name.read(cx).focus_handle());
    }

    /// The fields as a draft.
    pub fn draft(&self, cx: &App) -> SaveDraft {
        SaveDraft {
            name: self.name.read(cx).text().to_owned(),
            description: self.description.read(cx).text().to_owned(),
            command: self.command.read(cx).text().to_owned(),
            instructions: self.instructions.read(cx).text().to_owned(),
            folder: self.folder.clone(),
            use_folder: self.use_folder,
            labels: self.labels.read(cx).text().to_owned(),
            models: self.models.read(cx).text().to_owned(),
            base: self.base.clone(),
        }
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        match self.draft(cx).request(self.replace) {
            Ok(req) => {
                self.error = None;
                self.saving = true;
                cx.emit(SaveRoleEvent::Save(Box::new(req)));
                cx.notify();
            }
            Err(e) => {
                self.error = Some(e);
                cx.notify();
            }
        }
    }

    /// The save failed: a name that exists turns Save into Replace.
    pub fn failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.saving = false;
        if crate::core::roles::is_exists_error(&error) {
            self.replace = true;
            self.replace_name = self.name.read(cx).text().to_owned();
            self.error = Some(format!(
                "{error}. Replace it? Comments in the file are lost"
            ));
        } else {
            self.error = Some(error);
        }
        cx.notify();
    }

    fn toggle_folder(&mut self, cx: &mut Context<Self>) {
        self.use_folder = !self.use_folder;
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(SaveRoleEvent::Cancel);
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if move_focus(ev, window) {
            cx.stop_propagation();
            return;
        }
        let in_box = self.instructions.read(cx).focus_handle().is_focused(window);
        match ev.keystroke.key.as_str() {
            // Return types a line in the instructions; ⌘Return saves there.
            "enter" if !in_box || ev.keystroke.modifiers.platform => {
                self.submit(cx);
                cx.stop_propagation();
            }
            "escape" => {
                self.cancel(cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }
}

impl Render for SaveRoleSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let field = |label: &'static str, f: &Entity<TextField>| {
            div()
                .flex()
                .flex_col()
                .gap(px(space::SM - space::XXS))
                .child(field_label(label, &theme))
                .child(f.clone())
        };
        let folder = (!self.folder.is_empty()).then(|| {
            tab_stop(div().id("use-folder"), &theme)
                .debug_selector(|| "save-role-use-folder".to_owned())
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::SM))
                .cursor_pointer()
                .type_style(text::CALLOUT)
                .child(check_box(self.use_folder, &theme))
                .child(SharedString::from(format!(
                    "Use this folder: {}",
                    self.folder
                )))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_folder(cx)))
        });
        let models = self.has_models.then(|| {
            field("Models", &self.models)
                .debug_selector(|| "save-role-models".to_owned())
                .child(
                    div()
                        .type_style(text::SUBHEADLINE)
                        .text_color(theme.tertiary)
                        .child("The first is the default. Clear for a program that takes no model"),
                )
        });
        let save = if self.replace { "Replace" } else { "Save" };
        return_is_not_a_click(sheet_card("save-role-sheet", 480.0, &theme))
            .debug_selector(|| "save-role-sheet".to_owned())
            .on_key_down(cx.listener(Self::key_down))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(sheet_title("Save as role"))
            .child(
                div()
                    .type_style(text::SUBHEADLINE)
                    .text_color(theme.tertiary)
                    .child("A user role in ~/.fleet/roles/ on the fleetd host"),
            )
            .child(field("Name", &self.name))
            .child(field("Description", &self.description))
            .child(field("Command", &self.command))
            .children(models)
            .child(field("Instructions", &self.instructions))
            .children(folder)
            .child(field("Labels", &self.labels))
            .children(self.error.clone().map(|e| error_text(e, &theme)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(space::SM))
                    .pt(px(space::XS))
                    .child(
                        tab_stop(
                            button("cancel", "Cancel", &theme, ButtonKind::Secondary, true),
                            &theme,
                        )
                        .debug_selector(|| "save-role-cancel".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        tab_stop(
                            button("save", save, &theme, ButtonKind::Primary, !self.saving),
                            &theme,
                        )
                        .debug_selector(|| "save-role-save".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
    }
}
