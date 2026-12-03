//! An agent's open question as the sidebar row and the pane header show it
//! (ADRs 0078, 0190): an attention accent and "Needs your answer", the
//! text (clamped, with More), one button per choice (side by side, or one
//! per line when a label is long; a `(Recommended)` one highlighted), and
//! Reply… for free text (the Answer sheet). Once an answer is sent, what
//! was sent stands in for the choices until fleetd closes the question.
//!
//! Drawing it allocates nothing: the strings are the [`ShownQuestion`]'s,
//! shared (#227).

use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::{
    ClickEvent, Div, InteractiveElement, IntoElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use super::theme::{Theme, Typography};
use crate::core::question::{ChoiceLayout, PANE_TEXT_MAX_WIDTH, ShownQuestion, Surface};
use crate::core::style::{grid, radius, space, text};

/// A click handler, boxed so the sidebar's and the pane's contexts can both
/// supply theirs.
pub type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static>;

/// A choice button's and Reply…'s height.
const BUTTON_HEIGHT: f32 = grid(6);
/// The width a stacked choice starts from in the pane, so a wide pane
/// takes two columns.
const PANE_STACKED_BASIS: f32 = grid(70);
/// The keys' digits, so a hint allocates nothing.
const DIGITS: [&str; 6] = ["1", "2", "3", "4", "5", "6"];

/// What a surface shows of agent `agent`'s question.
pub struct QuestionView<'a> {
    pub surface: Surface,
    pub agent: u64,
    pub q: &'a ShownQuestion,
    /// The answer on its way, if one is.
    pub sent: Option<&'a Arc<str>>,
    /// More was clicked: the whole text.
    pub expanded: bool,
    /// The keys answer this one (⌃⌥1…⌃⌥6, ⌃⌥↩): their hints show.
    pub keyed: bool,
}

/// What the clicks do.
pub struct QuestionClicks<C: Fn(usize) -> Click> {
    /// On choice `i`.
    pub choice: C,
    pub reply: Click,
    /// On More or Less.
    pub more: Click,
}

fn surface_name(s: Surface) -> &'static str {
    match s {
        Surface::Row => "row",
        Surface::Pane => "pane",
    }
}

/// The question block; its element ids are under `(row|pane, agent)`.
pub fn question_block<C: Fn(usize) -> Click>(
    v: QuestionView<'_>,
    theme: &Theme,
    clicks: QuestionClicks<C>,
) -> Stateful<Div> {
    let where_ = surface_name(v.surface);
    let id = v.agent;
    let q = v.q;
    let pane = v.surface == Surface::Pane;
    let long = q.is_long(v.surface);
    let clamped = long && !v.expanded;
    let bar = div()
        .absolute()
        .left(px(space::XXS))
        .top(px(space::SM))
        .bottom(px(space::SM))
        .w(px(3.))
        .rounded(px(2.))
        .bg(theme.warning);
    let caption = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::XS))
        .type_style(text::CAPTION)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.warning)
                .child(if v.sent.is_some() {
                    "Answered"
                } else {
                    "Needs your answer"
                }),
        )
        .when(v.keyed && v.sent.is_none(), |d| {
            d.child(
                div()
                    .flex_none()
                    .debug_selector(move || format!("{where_}-keys-{id}"))
                    .text_color(theme.tertiary)
                    .child(match (pane, q.choices.is_empty()) {
                        (_, true) => "⌃⌥↩ reply",
                        (true, false) => "⌃⌥1… choose · ⌃⌥↩ reply",
                        // The row is narrow: the keycaps say the rest.
                        (false, false) => "⌃⌥↩ reply",
                    }),
            )
        });
    let words = div()
        .debug_selector({
            let shown = Arc::clone(&q.text);
            move || format!("{where_}-question-{id}-{shown}")
        })
        .when(clamped, |d| d.line_clamp(v.surface.lines()).text_ellipsis())
        .map(|d| {
            if pane {
                d.type_style(text::BODY)
                    .line_height(px(19.))
                    .max_w(px(PANE_TEXT_MAX_WIDTH))
            } else {
                d.type_style(text::CALLOUT)
            }
        })
        .text_color(theme.text)
        .child(SharedString::from(Arc::clone(&q.text)));
    let more = long.then(|| {
        div()
            .id("more")
            .debug_selector(move || format!("{where_}-more-{id}"))
            .flex_none()
            .type_style(text::CAPTION)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(theme.accent)
            .cursor_pointer()
            .hover(|s| s.opacity(0.8))
            .child(if v.expanded { "Less" } else { "More" })
            .on_click(clicks.more)
    });
    let answer = match v.sent {
        Some(sent) => sent_line(where_, id, pane, sent, theme).into_any_element(),
        None => choices(&v, theme, clicks.choice, clicks.reply).into_any_element(),
    };
    div()
        .id((where_, id))
        .debug_selector(move || format!("{where_}-block-{id}"))
        .relative()
        .flex()
        .flex_col()
        .gap(px(space::XS))
        .pl(px(space::SM + space::XS))
        .pr(px(space::SM))
        .py(px(space::SM))
        .rounded(px(radius::MD))
        .bg(theme.warning_tint)
        .border_1()
        .border_color(theme.warning.opacity(0.3))
        .child(bar)
        .child(caption)
        .child(
            div()
                .when(clamped, |d| {
                    d.debug_selector(move || format!("{where_}-clamped-{id}"))
                })
                .flex()
                .flex_col()
                .items_start()
                .gap(px(space::XXS))
                .child(words)
                .children(more),
        )
        .child(answer)
}

/// What was sent, while fleetd has yet to close the question: no buttons,
/// so it is not answered twice.
fn sent_line(where_: &'static str, id: u64, pane: bool, sent: &Arc<str>, theme: &Theme) -> Div {
    div()
        .debug_selector(move || format!("{where_}-sent-{id}"))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::XS))
        .min_w_0()
        .type_style(text::CALLOUT)
        .text_color(theme.secondary)
        .child(div().flex_none().text_color(theme.success).child("✓"))
        .child(div().flex_none().child("Sent"))
        .child(
            div()
                .debug_selector(move || format!("{where_}-sent-text-{id}"))
                .min_w_0()
                .truncate()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(SharedString::from(Arc::clone(sent))),
        )
        // The row is too narrow for more.
        .when(pane, |d| {
            d.child(
                div()
                    .flex_none()
                    .text_color(theme.tertiary)
                    .child("· waiting for the agent"),
            )
        })
}

/// The choice buttons and Reply….
fn choices<C: Fn(usize) -> Click>(
    v: &QuestionView<'_>,
    theme: &Theme,
    choice: C,
    reply: Click,
) -> Div {
    let where_ = surface_name(v.surface);
    let id = v.agent;
    let stacked = v.q.layout(v.surface) == ChoiceLayout::Stacked;
    let pane = v.surface == Surface::Pane;
    let buttons = v.q.choices.iter().enumerate().map(|(i, c)| {
        let label = SharedString::from(Arc::clone(&c.label));
        let b = div()
            .id(("choice", i))
            .debug_selector({
                let label = Arc::clone(&c.label);
                move || format!("{where_}-choice-{id}-{label}")
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::XS))
            .min_w_0()
            .min_h(px(BUTTON_HEIGHT))
            .px(px(space::SM))
            .py(px(space::XXS))
            .rounded(px(radius::MD))
            .border_1()
            .type_style(text::CALLOUT)
            .text_color(theme.text)
            .cursor_pointer()
            .active(|s| s.opacity(0.8))
            .map(|b| match (stacked, pane) {
                (false, _) => b.flex_none().max_w_full(),
                (true, false) => b.w_full(),
                (true, true) => b.flex_grow().flex_basis(px(PANE_STACKED_BASIS)),
            })
            .map(|b| {
                if c.recommended {
                    let hover = theme.accent_tint.opacity(1.0);
                    b.border_color(theme.accent)
                        .bg(theme.accent_tint)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .hover(move |s| s.bg(hover))
                } else {
                    let pressed = theme.pressed;
                    b.border_color(theme.border)
                        .bg(theme.hover)
                        .hover(move |s| s.bg(pressed))
                }
            })
            .when(v.keyed && i < DIGITS.len(), |b| {
                b.child(
                    div()
                        .flex_none()
                        .px(px(space::XXS))
                        .rounded(px(radius::SM))
                        .bg(theme.selected)
                        .type_style(text::CAPTION)
                        .text_color(theme.secondary)
                        .child(DIGITS[i]),
                )
            })
            .child(
                div()
                    .when(c.recommended, |d| {
                        d.debug_selector(move || format!("{where_}-recommended-{id}-{i}"))
                    })
                    .min_w_0()
                    .map(|d| {
                        if stacked {
                            // Its width comes from the button: sized by its
                            // text, gpui collapses a clamped label to nothing
                            // (or lets it run past the edge).
                            d.flex_1().line_clamp(2)
                        } else {
                            d.truncate()
                        }
                    })
                    .child(label),
            );
        b.on_click(choice(i))
    });
    // The free-text answer: a text button, not one of the choices.
    let reply = div()
        .id("reply")
        .debug_selector(move || format!("{where_}-reply-{id}"))
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(space::XS))
        .h(px(BUTTON_HEIGHT))
        .px(px(space::SM))
        .rounded(px(radius::MD))
        .type_style(text::CALLOUT)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.accent)
        .cursor_pointer()
        .hover({
            let hover = theme.hover;
            move |s| s.bg(hover)
        })
        .active(|s| s.opacity(0.8))
        .child("Reply…")
        .on_click(reply);
    let list = div().flex().gap(px(space::XS)).min_w_0();
    if stacked {
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(space::XS))
            .child(
                list.w_full()
                    .debug_selector(move || format!("{where_}-stacked-{id}"))
                    .map(|l| {
                        if pane {
                            l.flex_row().flex_wrap()
                        } else {
                            l.flex_col()
                        }
                    })
                    .children(buttons),
            )
            .child(reply)
    } else {
        list.flex_row()
            .flex_wrap()
            .items_center()
            .children(buttons)
            .child(reply)
    }
}
