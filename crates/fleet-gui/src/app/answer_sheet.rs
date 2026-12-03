//! The Answer sheet (ADR 0078): an agent's open question with its choices
//! as buttons and a free-text box. A choice sends at once; in the box
//! Return adds a line (ADR 0152); ⌘Return or Send sends the text; Escape
//! cancels. A send waits for fleetd's reply: a refusal shows in the
//! sheet, and a question that closes meanwhile leaves the sheet open with
//! the typed answer to copy (#235).

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, ClipboardItem, Context, Entity, EventEmitter, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};

use super::controls::{
    ButtonKind, button, error_text, field_label, move_focus, return_is_not_a_click, sheet_card,
    sheet_title, tab_stop,
};
use super::text_field::TextField;
use super::theme::{Typography, current as theme};
use crate::core::question::{OpenQuestion, check_answer};
use crate::core::style::{space, text};

/// The answer box's height in rows.
const REPLY_ROWS: usize = 4;

pub enum AnswerEvent {
    Send {
        agent_id: u64,
        question: u64,
        text: String,
    },
    Cancel,
}

pub struct AnswerSheet {
    pub(crate) agent_id: u64,
    /// What the agent is, under the title (`claude · 4`).
    what: String,
    pub(crate) question: OpenQuestion,
    pub(crate) reply: Entity<TextField>,
    pub(crate) error: Option<String>,
    /// Sent, waiting for fleetd's reply: Send and the choices are off.
    pub(crate) saving: bool,
    /// The question closed (answered elsewhere, or its agent went): no
    /// send, only Copy.
    pub(crate) closed: bool,
}

/// What an Answer sheet shows once its question closed.
pub const QUESTION_CLOSED: &str = "Question closed; answer not sent.";

/// What an Answer sheet shows when an answer to its question is already
/// on its way (from a choice on the row or pane, ADR 0190).
pub const ALREADY_SENT: &str = "An answer to this question is already on its way.";

impl EventEmitter<AnswerEvent> for AnswerSheet {}

impl AnswerSheet {
    pub fn new(
        agent_id: u64,
        what: String,
        question: OpenQuestion,
        cx: &mut Context<Self>,
    ) -> Self {
        AnswerSheet {
            agent_id,
            what,
            question,
            reply: cx.new(|cx| {
                TextField::multiline(String::new(), "Your answer", REPLY_ROWS, cx).tab_stop()
            }),
            error: None,
            saving: false,
            closed: false,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &App) {
        window.focus(self.reply.read(cx).focus_handle());
    }

    fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        if self.saving || self.closed {
            return;
        }
        self.error = None;
        self.saving = true;
        cx.emit(AnswerEvent::Send {
            agent_id: self.agent_id,
            question: self.question.id,
            text,
        });
        cx.notify();
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.saving || self.closed {
            return;
        }
        match check_answer(self.reply.read(cx).text()) {
            Ok(text) => self.send_text(text, cx),
            Err(e) => {
                self.error = Some(e);
                cx.notify();
            }
        }
    }

    /// fleetd refused the answer: the error shows, the text stays.
    pub fn failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.saving = false;
        if !self.closed {
            self.error = Some(error);
        }
        cx.notify();
    }

    /// The question closed before an answer went: the sheet stays, with
    /// the typed text to copy.
    pub fn question_closed(&mut self, cx: &mut Context<Self>) {
        if !self.closed {
            self.closed = true;
            self.saving = false;
            self.error = Some(QUESTION_CLOSED.to_owned());
            cx.notify();
        }
    }

    /// Copies the typed answer (after its question closed).
    pub fn copy(&mut self, cx: &mut Context<Self>) {
        let text = self.reply.read(cx).text().to_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(AnswerEvent::Cancel);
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

impl Render for AnswerSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let can_send = !self.saving && !self.closed;
        let choices: Vec<_> = self
            .question
            .choices
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let choice = c.clone();
                tab_stop(
                    button(
                        ("answer-choice", i),
                        SharedString::from(c.clone()),
                        &theme,
                        ButtonKind::Secondary,
                        can_send,
                    ),
                    &theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.send_text(choice.clone(), cx)))
            })
            .collect();
        return_is_not_a_click(sheet_card("answer-sheet", 420.0, &theme))
            .debug_selector(|| "answer-sheet".to_owned())
            .on_key_down(cx.listener(Self::key_down))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(sheet_title("Answer"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::XS))
                    .child(
                        div()
                            .type_style(text::BODY)
                            .text_color(theme.text)
                            .child(SharedString::from(self.question.text.clone())),
                    )
                    .child(
                        div()
                            .type_style(text::SUBHEADLINE)
                            .text_color(theme.tertiary)
                            .child(SharedString::from(self.what.clone())),
                    ),
            )
            .when_some((!choices.is_empty()).then_some(choices), |d, choices| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(space::XS))
                        .children(choices),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::SM - space::XXS))
                    .child(field_label("Or answer in your own words", &theme))
                    .child(self.reply.clone())
                    .child(
                        div()
                            .type_style(text::SUBHEADLINE)
                            .text_color(theme.tertiary)
                            .child("⌘↩ sends"),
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
                            button(
                                "cancel",
                                if self.closed { "Close" } else { "Cancel" },
                                &theme,
                                ButtonKind::Secondary,
                                true,
                            ),
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .when(self.closed, |d| {
                        d.child(
                            tab_stop(
                                button("copy-answer", "Copy", &theme, ButtonKind::Secondary, true),
                                &theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                        )
                    })
                    .child(
                        tab_stop(
                            button("send-answer", "Send", &theme, ButtonKind::Primary, can_send),
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
    }
}
