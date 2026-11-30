//! Shared controls in the macOS style: push buttons, sheet cards, field
//! labels and list rows, drawn with the theme's tokens.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::{
    Action, Animation, AnimationExt, AnyElement, App, AppContext, Bounds, BoxShadow, Context,
    DispatchPhase, Div, ElementId, Global, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render,
    RenderOnce, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, canvas, div,
    point, px,
};

use super::icons;
use super::keymap;
use super::theme::{Theme, Typography};
use crate::core::icons::Icon;
use crate::core::keyboard_nav::{FocusMove, focus_move};
use crate::core::style::{chrome, motion, radius, space, text};

/// A tooltip: what the control does and, in the secondary colour, the
/// keys that do the same ("Split Right  ⌘D"). The one tooltip style.
pub struct Tooltip {
    pub text: SharedString,
    pub shortcut: Option<SharedString>,
    pub theme: Theme,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::MD))
            .px(px(space::SM))
            .py(px(space::XS))
            .rounded(px(radius::MD))
            .border_1()
            .border_color(self.theme.border)
            .bg(self.theme.raised)
            .shadow_md()
            .text_color(self.theme.text)
            .type_style(text::CALLOUT)
            .child(self.text.clone())
            .children(
                self.shortcut
                    .clone()
                    .map(|k| div().flex_none().text_color(self.theme.secondary).child(k)),
            )
    }
}

/// What a control says on hover (#249): its label, and the action whose
/// key binding is shown beside it, read from the keymap when shown.
pub struct Tip {
    pub label: SharedString,
    pub action: Option<Box<dyn Action>>,
}

impl Tip {
    /// A label with no shortcut.
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            action: None,
        }
    }

    /// A label and the action whose binding it teaches.
    pub fn keyed(label: impl Into<SharedString>, action: impl Action) -> Self {
        Self {
            label: label.into(),
            action: Some(Box::new(action)),
        }
    }

    /// The label, and `action`'s binding when `teach` (e.g. only on the
    /// focused pane, which the keys act on).
    pub fn keyed_if(label: impl Into<SharedString>, action: impl Action, teach: bool) -> Self {
        if teach {
            Self::keyed(label, action)
        } else {
            Self::new(label)
        }
    }
}

/// The tooltip for `label`, with `action`'s shortcut from the keymap
/// ([`keymap::shortcut`]); the label alone when nothing binds it.
pub fn tooltip(
    label: impl Into<SharedString>,
    action: Option<&dyn Action>,
    theme: Theme,
    cx: &App,
) -> Tooltip {
    Tooltip {
        text: label.into(),
        shortcut: action
            .and_then(|a| keymap::shortcut(a, cx))
            .map(SharedString::from),
        theme,
    }
}

/// `el` with `tip` as its tooltip, in the one style and delay.
pub fn with_tip<E: StatefulInteractiveElement>(el: E, tip: Tip, theme: &Theme) -> E {
    let theme = *theme;
    el.tooltip(move |_, cx| {
        let t = tooltip(tip.label.clone(), tip.action.as_deref(), theme, cx);
        cx.new(|_| t).into()
    })
}

/// The default (accent-filled) button or a plain one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
}

/// A push button; `enabled: false` draws it dimmed (the caller adds no
/// click handler then).
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    theme: &Theme,
    kind: ButtonKind,
    enabled: bool,
) -> Stateful<Div> {
    let theme = *theme;
    let b = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(chrome::CONTROL_HEIGHT))
        .px(px(space::MD))
        .rounded(px(radius::MD))
        .type_style(text::BODY)
        .child(label.into());
    let b = match kind {
        ButtonKind::Primary => b
            .bg(theme.accent)
            .text_color(theme.on_accent)
            .font_weight(gpui::FontWeight::MEDIUM),
        ButtonKind::Secondary => b
            .border_1()
            .border_color(theme.border)
            .bg(theme.hover)
            .text_color(theme.text),
    };
    if enabled {
        b.cursor_pointer()
            .hover(move |s| match kind {
                ButtonKind::Primary => s.opacity(0.9),
                ButtonKind::Secondary => s.bg(theme.pressed),
            })
            .active(|s| s.opacity(0.8))
    } else {
        b.opacity(0.45).cursor_default()
    }
}

/// The accent halo around a focused control (as around a focused text
/// field).
pub fn focus_ring(theme: &Theme) -> BoxShadow {
    BoxShadow {
        color: theme.accent.opacity(0.35),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(3.),
    }
}

/// Makes `el` a stop in the Tab order of its sheet or of Settings, drawn
/// with [`focus_ring`] while it has the focus (ADR 0101). Space clicks it.
pub fn tab_stop(el: Stateful<Div>, theme: &Theme) -> Stateful<Div> {
    let ring = focus_ring(theme);
    el.tab_index(0).focus(move |s| s.shadow(vec![ring]))
}

/// Tab and Shift-Tab in a sheet or Settings: the focus moves to the next
/// or previous stop, wrapping. True when the key was one of them.
pub fn move_focus(ev: &KeyDownEvent, window: &mut Window) -> bool {
    let m = &ev.keystroke.modifiers;
    match focus_move(
        &ev.keystroke.key,
        m.shift,
        m.platform || m.control || m.alt || m.function,
    ) {
        Some(FocusMove::Next) => window.focus_next(),
        Some(FocusMove::Prev) => window.focus_prev(),
        None => return false,
    }
    true
}

/// Return never clicks the focused control (gpui does, on key up): in a
/// sheet Return is the default button, in Settings it applies a field.
/// Space clicks it, as on macOS.
pub fn return_is_not_a_click<E: InteractiveElement>(el: E) -> E {
    el.capture_key_up(|ev, window, _| {
        if ev.keystroke.key == "enter" {
            window.prevent_default();
        }
    })
}

/// The card of a sheet over the window.
pub fn sheet_card(id: &'static str, width: f32, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .flex()
        .flex_col()
        .gap(px(space::MD))
        .p(px(space::XL - space::XS))
        .rounded(px(radius::LG + 2.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.raised)
        .shadow_lg()
        .text_color(theme.text)
        .type_style(text::BODY)
}

/// A sheet's title.
pub fn sheet_title(title: &'static str) -> Div {
    div().type_style(text::TITLE).child(title)
}

/// A field's label above it.
pub fn field_label(label: &'static str, theme: &Theme) -> Div {
    div()
        .type_style(text::SUBHEADLINE)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.secondary)
        .child(label)
}

/// A clickable row of a list in a sheet (recent directories, targets).
pub fn list_row(
    id: impl Into<ElementId>,
    label: String,
    theme: &Theme,
    enabled: bool,
) -> Stateful<Div> {
    let theme = *theme;
    div()
        .id(id)
        .px(px(space::SM))
        .py(px(space::XS))
        .rounded(px(radius::MD))
        .type_style(text::CALLOUT)
        .truncate()
        .child(SharedString::from(label))
        .when(enabled, |row| {
            row.cursor_pointer()
                .hover(move |s| s.bg(theme.hover))
                .active(move |s| s.bg(theme.pressed))
        })
        .when(!enabled, |row| row.text_color(theme.tertiary))
}

/// A list in a sheet: rows on a recessed well.
pub fn list_well(id: &'static str, max_height: f32, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .p(px(space::XS))
        .max_h(px(max_height))
        .rounded(px(radius::MD))
        .border_1()
        .border_color(theme.separator)
        .bg(theme.field)
        .overflow_y_scroll()
}

/// A checkbox's box: accent-filled with a check when `checked`.
pub fn check_box(checked: bool, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(14.))
        .rounded(px(radius::SM))
        .border_1()
        .border_color(if checked { theme.accent } else { theme.border })
        .when(checked, |b| {
            b.bg(theme.accent)
                .child(icons::sized(Icon::Check, 11.0).text_color(theme.on_accent))
        })
        .when(!checked, |b| b.bg(theme.field))
}

/// Error text in a sheet.
pub fn error_text(message: impl IntoElement, theme: &Theme) -> Div {
    div()
        .type_style(text::CALLOUT)
        .text_color(theme.danger)
        .child(message)
}

/// A square toolbar button holding an icon; `enabled: false` draws it
/// dimmed (the caller adds no click handler then; its `tip` says why). A
/// press on it never reaches what is behind it (the bar's window drag).
/// Its `tip` is required: an icon alone does not say what it does (#249).
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: Icon,
    theme: &Theme,
    enabled: bool,
    tip: Tip,
) -> Stateful<Div> {
    let button = with_tip(div().id(id), tip, theme);
    let theme = *theme;
    let glyph = icons::icon(icon)
        .text_color(if enabled {
            theme.secondary
        } else {
            theme.tertiary
        })
        .when(enabled, |g| {
            g.group_hover(ICON_BUTTON_GROUP, move |s| s.text_color(theme.text))
        });
    button
        .group(ICON_BUTTON_GROUP)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(chrome::ICON_BUTTON))
        .rounded(px(radius::MD))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(glyph)
        .when(enabled, |b| {
            b.cursor_pointer()
                .hover(move |s| s.bg(theme.hover))
                .active(move |s| s.bg(theme.pressed))
        })
}

/// The hover group of an icon button (the icon brightens with its button).
const ICON_BUTTON_GROUP: &str = "icon-button";

/// Motion is reduced, app-wide: System Settings' Reduce Motion unless
/// `[gui] reduce_motion` overrides it. The workspace keeps it current;
/// panes read it for their own motion (#44).
#[derive(Clone, Copy, Debug, Default)]
pub struct ReducedMotion(pub bool);

impl Global for ReducedMotion {}

/// Motion is reduced (see [`ReducedMotion`]); false until set.
pub fn reduces_motion(cx: &App) -> bool {
    cx.try_global::<ReducedMotion>().is_some_and(|m| m.0)
}

/// `el` fading in while it slides `from` px (down if negative) into place,
/// over `ms` milliseconds, easing out; as is when `reduce_motion`.
/// Restarts each time `id` first appears.
pub fn appear(
    el: Div,
    id: impl Into<ElementId>,
    from: f32,
    ms: u64,
    reduce_motion: bool,
) -> AnyElement {
    if reduce_motion {
        return el.into_any_element();
    }
    el.with_animation(
        id,
        Animation::new(Duration::from_millis(ms)).with_easing(motion::ease_out),
        move |el, t| el.opacity(t).mt(px(from * (1.0 - t))),
    )
    .into_any_element()
}

/// Keeps a view redrawn while something changes over time: the next
/// frame for a fade, one timer for a later change, nothing once idle.
#[derive(Default)]
pub struct RedrawTimer(Option<(Instant, gpui::Task<()>)>);

impl RedrawTimer {
    /// `next`: when the view next changes (`Some(ZERO)`: it is animating),
    /// `None` when it no longer does.
    pub fn schedule<V: 'static>(
        &mut self,
        next: Option<Duration>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<V>,
    ) {
        let Some(d) = next else {
            self.0 = None;
            return;
        };
        if d.is_zero() {
            self.0 = None;
            window.request_animation_frame();
            return;
        }
        let due = Instant::now() + d;
        // The same change asked for again (within a few ms) keeps its timer.
        let close =
            |at: &Instant| at.max(&due).duration_since(*at.min(&due)) < Duration::from_millis(5);
        if self.0.as_ref().is_some_and(|(at, _)| close(at)) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(d).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        self.0 = Some((due, task));
    }
}

/// How wide a slider's track is drawn.
pub const SLIDER_WIDTH: f32 = 200.0;
const SLIDER_KNOB: f32 = 16.0;
const SLIDER_LINE: f32 = 4.0;

/// What a slider calls with the fraction of its track pressed or dragged to.
type SliderSet = Rc<dyn Fn(f32, &mut Window, &mut App)>;

/// A slider's track as last drawn, and whether a drag holds it; kept by
/// the view across frames.
#[derive(Clone, Default)]
pub struct SliderTrack {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    dragging: Rc<Cell<bool>>,
}

impl SliderTrack {
    /// The fraction of the track at window x `x`: 0 under the knob's
    /// centre at the left end, 1 at the right end.
    fn fraction_at(&self, x: Pixels) -> f32 {
        let b = self.bounds.get();
        let span = f32::from(b.size.width) - SLIDER_KNOB;
        if span <= 0.0 {
            return 0.0;
        }
        ((f32::from(x - b.origin.x) - SLIDER_KNOB / 2.0) / span).clamp(0.0, 1.0)
    }
}

/// A horizontal slider (#258): a line filled up to `fraction`, with a
/// knob. A press sets the value under it and a drag follows, each calling
/// `set` with the fraction of the track; disabled, it is dimmed and takes
/// neither. The caller makes it a Tab stop and adds the arrow keys. Drawn
/// with the debug selector `<id>-slider`.
pub fn slider(
    id: &'static str,
    fraction: f32,
    enabled: bool,
    track: &SliderTrack,
    theme: &Theme,
    set: impl Fn(f32, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let f = fraction.clamp(0.0, 1.0);
    let knob_x = f * (SLIDER_WIDTH - SLIDER_KNOB);
    let line_y = (chrome::CONTROL_HEIGHT - SLIDER_LINE) / 2.0;
    let knob_y = (chrome::CONTROL_HEIGHT - SLIDER_KNOB) / 2.0;
    let set: SliderSet = Rc::new(set);
    let bounds = track.bounds.clone();
    let follow = track.clone();
    let follow_set = set.clone();
    let el = div()
        .id(id)
        .debug_selector(move || format!("{id}-slider"))
        .relative()
        .flex_none()
        .w(px(SLIDER_WIDTH))
        .h(px(chrome::CONTROL_HEIGHT))
        .rounded(px(radius::MD))
        .child(
            div()
                .absolute()
                .left(px(SLIDER_KNOB / 2.0))
                .right(px(SLIDER_KNOB / 2.0))
                .top(px(line_y))
                .h(px(SLIDER_LINE))
                .rounded(px(SLIDER_LINE / 2.0))
                .bg(theme.pressed),
        )
        .child(
            div()
                .absolute()
                .left(px(SLIDER_KNOB / 2.0))
                .top(px(line_y))
                .w(px(knob_x))
                .h(px(SLIDER_LINE))
                .rounded(px(SLIDER_LINE / 2.0))
                .bg(theme.accent),
        )
        .child(
            div()
                .absolute()
                .left(px(knob_x))
                .top(px(knob_y))
                .size(px(SLIDER_KNOB))
                .rounded(px(SLIDER_KNOB / 2.0))
                .border_1()
                .border_color(theme.border)
                .bg(gpui::white())
                .shadow_sm(),
        )
        .child(
            canvas(
                move |b, _, _| bounds.set(b),
                move |_, _, window, _| {
                    // A drag goes on off the track, until the button is up.
                    let (track, set) = (follow.clone(), follow_set.clone());
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || !track.dragging.get() {
                            return;
                        }
                        if ev.pressed_button != Some(MouseButton::Left) {
                            track.dragging.set(false);
                            return;
                        }
                        set(track.fraction_at(ev.position.x), window, cx);
                    });
                    let track = follow.clone();
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, _| {
                        if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                            track.dragging.set(false);
                        }
                    });
                },
            )
            .absolute()
            .size_full(),
        );
    if !enabled {
        return el.opacity(0.5);
    }
    let track = track.clone();
    el.cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            track.dragging.set(true);
            set(track.fraction_at(ev.position.x), window, cx);
        })
}

/// The label column of a settings row, the same in every Settings section
/// (ADR 0163).
pub const SETTING_LABEL_WIDTH: f32 = 160.0;

/// One row of a settings group (ADR 0163): its label on the left; on the
/// right the control, with its hint and then any notes (an error, a
/// permission state) under it. Drawn with the debug selector
/// `settings-row-<id>`.
#[derive(IntoElement)]
pub struct SettingRow {
    id: SharedString,
    label: SharedString,
    control: AnyElement,
    /// Reset to default (#259), after the control on its line.
    reset: Option<AnyElement>,
    hint: Option<SharedString>,
    notes: Vec<AnyElement>,
    theme: Theme,
}

/// A settings row labelled `label` holding `control`.
pub fn setting_row(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    control: impl IntoElement,
    theme: &Theme,
) -> SettingRow {
    SettingRow {
        id: id.into(),
        label: label.into(),
        control: control.into_any_element(),
        reset: None,
        hint: None,
        notes: Vec::new(),
        theme: *theme,
    }
}

impl SettingRow {
    /// What the control does, in grey under it.
    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// A hint only when there is one.
    pub fn maybe_hint(mut self, hint: Option<impl Into<SharedString>>) -> Self {
        self.hint = hint.map(Into::into);
        self
    }

    /// A line under the control (and its hint), e.g. why a value was not
    /// applied.
    pub fn note(mut self, note: impl IntoElement) -> Self {
        self.notes.push(note.into_any_element());
        self
    }

    /// A Reset to default button after the control, when there is one
    /// (only while the value is not the default, #259).
    pub fn maybe_reset(mut self, reset: Option<impl IntoElement>) -> Self {
        self.reset = reset.map(IntoElement::into_any_element);
        self
    }

    /// A note only when there is one.
    pub fn maybe_note(self, note: Option<impl IntoElement>) -> Self {
        match note {
            Some(n) => self.note(n),
            None => self,
        }
    }
}

impl RenderOnce for SettingRow {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let id = self.id.clone();
        let line = px(chrome::CONTROL_HEIGHT);
        div()
            .debug_selector(move || format!("settings-row-{id}"))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(space::MD))
            .child(
                div()
                    .w(px(SETTING_LABEL_WIDTH))
                    .flex_none()
                    .min_h(line)
                    .flex()
                    .items_center()
                    .child(self.label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(space::XXS))
                    .child(
                        div()
                            .min_h(line)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::SM))
                            .child(self.control)
                            .children(self.reset),
                    )
                    .children(self.hint.map(|h| {
                        let id = self.id.clone();
                        div()
                            .debug_selector(move || format!("settings-hint-{id}"))
                            .type_style(text::SUBHEADLINE)
                            .text_color(self.theme.tertiary)
                            .child(h)
                    }))
                    .children(self.notes),
            )
    }
}

/// A group of settings (ADR 0163): a small-caps header, its rows in an
/// inset box with a line between them, and a footer under the box. Any
/// element can be a row (a role, a shortcut), not only a [`SettingRow`].
/// Drawn with the debug selector `settings-group-<id>`.
#[derive(IntoElement)]
pub struct SettingGroup {
    id: SharedString,
    title: Option<SharedString>,
    rows: Vec<AnyElement>,
    footer: Vec<AnyElement>,
    theme: Theme,
}

pub fn setting_group(id: impl Into<SharedString>, theme: &Theme) -> SettingGroup {
    SettingGroup {
        id: id.into(),
        title: None,
        rows: Vec::new(),
        footer: Vec::new(),
        theme: *theme,
    }
}

impl SettingGroup {
    /// The header over the box, drawn in small capitals.
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn row(mut self, row: impl IntoElement) -> Self {
        self.rows.push(row.into_any_element());
        self
    }

    pub fn rows(mut self, rows: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.rows
            .extend(rows.into_iter().map(IntoElement::into_any_element));
        self
    }

    /// Grey text under the box: what the whole group does.
    pub fn footer(mut self, text_: impl Into<SharedString>) -> Self {
        let line = div()
            .type_style(text::SUBHEADLINE)
            .text_color(self.theme.tertiary)
            .child(text_.into());
        self.footer.push(line.into_any_element());
        self
    }

    /// Anything under the box (a button, an error).
    pub fn below(mut self, el: impl IntoElement) -> Self {
        self.footer.push(el.into_any_element());
        self
    }
}

impl RenderOnce for SettingGroup {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id.clone();
        let rows = self.rows.into_iter().enumerate().map(|(i, row)| {
            div()
                .px(px(space::MD))
                .py(px(space::SM))
                .when(i > 0, |r| r.border_t_1().border_color(theme.separator))
                .child(row)
        });
        div()
            .debug_selector(move || format!("settings-group-{id}"))
            .flex()
            .flex_col()
            .gap(px(space::XS))
            .children(self.title.map(|t| {
                div()
                    .px(px(space::XS))
                    .type_style(text::SECTION)
                    .text_color(theme.secondary)
                    .child(SharedString::from(t.to_uppercase()))
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(radius::LG))
                    .border_1()
                    .border_color(theme.separator)
                    .bg(theme.field)
                    .children(rows),
            )
            .children(
                self.footer
                    .into_iter()
                    .map(|f| div().px(px(space::XS)).child(f)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Tip, tooltip};
    use crate::app::keymap::{self, FocusFilter, RenamePane, SplitRight};
    use crate::app::theme::Theme;
    use gpui::{KeyBinding, TestAppContext};

    #[gpui::test]
    fn a_tooltip_shows_its_actions_shortcut_from_the_keymap(cx: &mut TestAppContext) {
        cx.update(|cx| {
            keymap::bind_keys(cx);
            let theme = Theme::light();
            let t = tooltip("Split Right", Some(&SplitRight), theme, cx);
            assert_eq!(t.text.as_ref(), "Split Right");
            assert_eq!(t.shortcut.as_ref().map(|s| s.as_ref()), Some("⌘D"));
            let t = tooltip("Filter", Some(&FocusFilter), theme, cx);
            assert_eq!(t.shortcut.as_ref().map(|s| s.as_ref()), Some("⌥⌘F"));
            // No binding: the label alone.
            let t = tooltip("Rename", Some(&RenamePane), theme, cx);
            assert_eq!(t.text.as_ref(), "Rename");
            assert_eq!(t.shortcut, None);
            let t = tooltip("Close", None, theme, cx);
            assert_eq!(t.shortcut, None);
            // A rebinding shows: the binding added last wins, as in gpui.
            cx.bind_keys([KeyBinding::new("cmd-alt-d", SplitRight, None)]);
            let t = tooltip("Split Right", Some(&SplitRight), theme, cx);
            assert_eq!(t.shortcut.as_ref().map(|s| s.as_ref()), Some("⌥⌘D"));
            // A Tip carries both.
            let tip = Tip::keyed("Split Right", SplitRight);
            let t = tooltip(tip.label.clone(), tip.action.as_deref(), theme, cx);
            assert_eq!(t.shortcut.as_ref().map(|s| s.as_ref()), Some("⌥⌘D"));
            assert!(Tip::new("Close").action.is_none());
        });
    }
}
