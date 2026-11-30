//! The Rename sheet (ADR 0052): one field with the agent's name; Return
//! renames, Escape cancels.

use fleet_client::names::check_name;
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, px,
};

use super::controls::{
    ButtonKind, button, error_text, field_label, move_focus, return_is_not_a_click, sheet_card,
    sheet_title, tab_stop,
};
use super::text_field::TextField;
use super::theme::{Typography, current as theme};
use crate::core::status::Subject;
use crate::core::style::{space, text};

pub enum RenameEvent {
    Rename { agent_id: u64, name: String },
    Cancel,
}

pub struct RenameSheet {
    pub(crate) agent_id: u64,
    /// What the agent is, under the title (`claude · 4`).
    what: String,
    /// "Rename agent" or "Rename shell" (ADR 0071).
    subject: Subject,
    pub(crate) name: Entity<TextField>,
    pub(crate) error: Option<String>,
    /// Sent, waiting for fleetd's reply: Save is off (#235).
    pub(crate) saving: bool,
}

impl EventEmitter<RenameEvent> for RenameSheet {}

impl RenameSheet {
    pub fn new(
        agent_id: u64,
        name: String,
        what: String,
        subject: Subject,
        cx: &mut Context<Self>,
    ) -> Self {
        RenameSheet {
            agent_id,
            what,
            subject,
            name: cx.new(|cx| TextField::new(name, "Name", cx).tab_stop()),
            error: None,
            saving: false,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &App) {
        window.focus(self.name.read(cx).focus_handle());
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        match check_name(self.name.read(cx).text()) {
            Ok(name) => {
                self.error = None;
                self.saving = true;
                cx.emit(RenameEvent::Rename {
                    agent_id: self.agent_id,
                    name,
                });
                cx.notify();
            }
            Err(e) => {
                self.error = Some(e);
                cx.notify();
            }
        }
    }

    /// fleetd refused: the error shows, and the text stays to fix.
    pub fn failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.saving = false;
        self.error = Some(error);
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(RenameEvent::Cancel);
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if move_focus(ev, window) {
            cx.stop_propagation();
            return;
        }
        match ev.keystroke.key.as_str() {
            "enter" => {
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

impl Render for RenameSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        return_is_not_a_click(sheet_card("rename-sheet", 380.0, &theme))
            .debug_selector(|| "rename-sheet".to_owned())
            .on_key_down(cx.listener(Self::key_down))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(sheet_title(match self.subject {
                Subject::Agent => "Rename agent",
                Subject::Shell => "Rename shell",
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::SM - space::XXS))
                    .child(field_label("Name", &theme))
                    .child(self.name.clone())
                    .child(
                        div()
                            .type_style(text::SUBHEADLINE)
                            .text_color(theme.tertiary)
                            .child(SharedString::from(self.what.clone())),
                    ),
            )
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
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        tab_stop(
                            button(
                                "rename",
                                "Rename",
                                &theme,
                                ButtonKind::Primary,
                                !self.saving,
                            ),
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
    }
}
