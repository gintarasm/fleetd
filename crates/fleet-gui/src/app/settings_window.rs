//! The Settings window (⌘, and fleet › Settings…, ADR 0044 and 0163): a
//! sidebar of sections (General, Appearance, Terminal, Agents, Roles
//! (read-only, ADR 0135), Projects and Keys) beside a scrolling pane of
//! grouped rows. Every control writes its `[gui]` key of `config.toml` at
//! once and takes effect live ([`AppState::change_settings`]); text fields
//! apply on Return or when they lose focus, with a brief Saved mark, and
//! Escape puts back the saved text. Every `[gui]` key has a control but
//! `presets`, which Roles supersede (#258); each row off its default has
//! a Reset to default (↺), and a change that fails says why on its row; a
//! control that is off says why in words (#259). Under the sidebar, Open
//! config.toml. What each control changes is `core::settings`; this only
//! draws it.

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, DisplayId, Div, ElementId, Entity, FocusHandle,
    Focusable, Global, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, PathPromptOptions, Pixels, Render, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Task, TitlebarOptions, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, div, point, px, size,
};

use super::app_state::AppState;
use super::connect::{switch_fleetd, target_label};
use super::controls::{
    ButtonKind, SettingRow, SliderTrack, Tip, appear, button, error_text, focus_ring, icon_button,
    move_focus, reduces_motion, return_is_not_a_click, setting_group, setting_row, slider,
    tab_stop,
};
use super::keymap::{self, ClosePane};
use super::native;
use super::status_item::set_accessory;
use super::text_field::TextField;
use super::theme::{Theme, Typography, current as theme};
use crate::core::config::GuiConfig;
use crate::core::cursor_blink::BlinkChoice;
use crate::core::glass::GlassChoice;
use crate::core::icons::Icon;
use crate::core::keyboard_nav::{Axis, arrow_step, step_choice};
use crate::core::links::editor_command;
use crate::core::roles::{Group, PRESETS_NOTE, Role, source_name};
use crate::core::settings::{
    BLUR_MAX, BLUR_MIN, BLUR_STEP, Change, FONT_SIZE_MAX, FONT_SIZE_MIN, FONT_SIZE_STEP, KeyGroup,
    MotionChoice, OPACITY_MAX, OPACITY_MIN, OPACITY_STEP, OptionAsMeta, SHORTCUTS, Section,
    ShortcutRow, SystemFlags, ThemeChoice, blur_off_reason, differs_from_default, glass_off_reason,
    opacity_hint, opacity_off_reason, parse_command_line, slider_fraction, slider_value,
};
use crate::core::state::SavedFrame;
use crate::core::style::{chrome, radius, space, text};
use crate::core::target::Target;

/// The window's size on a first open (ADR 0163).
const DEFAULT_SIZE: (f32, f32) = (720.0, 560.0);
/// The least the window can be resized to.
const MIN_SIZE: (f32, f32) = (680.0, 480.0);
const SIDEBAR_WIDTH: f32 = 160.0;
/// The widest a text field in a row grows.
const FIELD_MAX_WIDTH: f32 = 320.0;
/// How far ↑ and ↓ scroll the Keys list: about a row.
const KEYS_LINE: f32 = 32.0;
/// How long a field's Saved mark shows after it applies (#259).
const SAVED_FOR: Duration = Duration::from_millis(1600);

/// How long a field's Saved mark shows (for tests).
pub fn settings_saved_for() -> Duration {
    SAVED_FOR
}

/// The open Settings window, if any.
struct SettingsGlobal(WindowHandle<SettingsWindow>);

impl Global for SettingsGlobal {}

/// Opens the Settings window, or brings the open one to the front. The
/// config file is read again first, so edits made to it meanwhile show.
pub fn open_settings(cx: &mut App) {
    let Some(app) = AppState::global(cx) else {
        return;
    };
    if let Some(handle) = cx.try_global::<SettingsGlobal>().map(|g| g.0)
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    app.update(cx, |a, cx| a.reload_config(cx));
    // From the menu bar with no window open: come back to the Dock.
    if cx.windows().is_empty() {
        set_accessory(false);
    }
    let (bounds, display_id) = opening_bounds(app.read(cx).settings_frame(), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id,
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        titlebar: Some(TitlebarOptions {
            title: Some("Settings".into()),
            appears_transparent: false,
            traffic_light_position: None,
        }),
        is_resizable: true,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    };
    match cx.open_window(options, |window, cx| {
        cx.new(|cx| SettingsWindow::new(app, window, cx))
    }) {
        Ok(handle) => {
            cx.set_global(SettingsGlobal(handle));
            cx.activate(true);
        }
        Err(e) => eprintln!("fleet-gui: cannot open Settings: {e}"),
    }
}

/// Where Settings opens: its saved frame (at least the minimum size) on
/// its display while the title bar would show there; else its saved
/// size, or the default one, centred on the main display.
fn opening_bounds(frame: Option<&SavedFrame>, cx: &App) -> (Bounds<Pixels>, Option<DisplayId>) {
    let Some(f) = frame else {
        let default = size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1));
        return (Bounds::centered(None, default, cx), None);
    };
    let f = f.clone().at_least(MIN_SIZE.0, MIN_SIZE.1);
    let sz = size(px(f.width), px(f.height));
    let display = if f.display.is_empty() {
        cx.primary_display()
    } else {
        cx.displays()
            .into_iter()
            .find(|d| d.uuid().is_ok_and(|u| u.to_string() == f.display))
    };
    if let Some(d) = display {
        let bounds = Bounds::new(point(px(f.x), px(f.y)), sz);
        let screen = Bounds::new(point(px(0.), px(0.)), d.bounds().size);
        let title_bar = Bounds::new(bounds.origin, size(sz.width, px(28.)));
        if screen.intersects(&title_bar) {
            return (bounds, Some(d.id()));
        }
    }
    (Bounds::centered(None, sz, cx), None)
}

/// Opens Settings (as [`open_settings`]) on `section`.
pub fn open_settings_at(section: Section, cx: &mut App) {
    open_settings(cx);
    if let Some(handle) = settings_window(cx) {
        let _ = handle.update(cx, |w, _, cx| w.show_section(section, cx));
    }
}

/// The open Settings window, if any (for tests).
pub fn settings_window(cx: &App) -> Option<WindowHandle<SettingsWindow>> {
    cx.try_global::<SettingsGlobal>().map(|g| g.0)
}

/// A text setting, applied on Return or when its field loses focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextSetting {
    FontFamily,
    DefaultCommand,
    DefaultDir,
    /// Agents › Open files with: `[gui] editor`.
    Editor,
}

impl TextSetting {
    /// The `[gui]` key the field writes.
    pub fn key(self) -> &'static str {
        match self {
            TextSetting::FontFamily => "font_family",
            TextSetting::DefaultCommand => "default_command",
            TextSetting::DefaultDir => "default_dir",
            TextSetting::Editor => "editor",
        }
    }

    /// The field's text for the value `c` holds.
    fn saved_text(self, c: &GuiConfig) -> String {
        match self {
            TextSetting::FontFamily => c.font_family.clone(),
            TextSetting::DefaultDir => c.default_dir.clone(),
            TextSetting::DefaultCommand => shell_words::join(&c.default_command),
            TextSetting::Editor => c.editor.clone(),
        }
    }
}

const TEXT_SETTINGS: [TextSetting; 4] = [
    TextSetting::FontFamily,
    TextSetting::DefaultCommand,
    TextSetting::DefaultDir,
    TextSetting::Editor,
];

/// What Open config.toml runs: the command line, and the one to try when
/// it cannot start.
type Opener = Rc<dyn Fn(Vec<String>, Vec<String>)>;

pub struct SettingsWindow {
    pub(crate) app: Entity<AppState>,
    focus: FocusHandle,
    /// The sidebar's: one Tab stop for the whole section list.
    sidebar_focus: FocusHandle,
    pub(crate) section: Section,
    pub(crate) font_family: Entity<TextField>,
    pub(crate) command: Entity<TextField>,
    pub(crate) folder: Entity<TextField>,
    /// Settings › Keys' filter.
    keys_filter: Entity<TextField>,
    /// The Keys list: one Tab stop, scrolled by the arrow keys.
    keys_focus: FocusHandle,
    pub(crate) editor: Entity<TextField>,
    /// The Blur and Window opacity sliders' tracks.
    blur_track: SliderTrack,
    opacity_track: SliderTrack,
    /// Opens config.toml (a stand-in in tests).
    open_file: Opener,
    /// Settings › Roles lists the roles from this folder (its project
    /// roles), one of `roles_dirs`.
    pub(crate) roles_dir: String,
    /// The folders Settings › Roles offers: the focused pane's agent's,
    /// then the recent ones.
    pub(crate) roles_dirs: Vec<String>,
    /// Why something not on a row (Open config.toml) failed.
    pub(crate) error: Option<String>,
    /// Why the last switch, choice, step or reset was not applied, by its
    /// `[gui]` key: shown on that row (#259).
    row_error: Option<(&'static str, String)>,
    /// The field that applied just now, with the timer that ends its
    /// Saved mark.
    saved: Option<(TextSetting, Task<()>)>,
    /// The system flags the disabled controls are explained by; read from
    /// AppKit unless a test set them.
    system: Option<SystemFlags>,
    /// Why each text field's text was not applied, by [`TextSetting`];
    /// shown under it until that field applies (ADR 0152).
    field_errors: [Option<String>; TEXT_SETTINGS.len()],
    /// Settings › Projects' open form, its fields, and what it says.
    pub(crate) projects: super::settings_projects::ProjectsPane,
    /// The content pane's scroll, back at the top on another section.
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsWindow {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let c = app.read(cx).config().clone();
        let roles_dirs = {
            let a = app.read(cx);
            let mut dirs = vec![a.start_dir(a.focused())];
            for d in a.dir_choices() {
                if !dirs.contains(&d) {
                    dirs.push(d);
                }
            }
            dirs.retain(|d| !d.is_empty());
            dirs.truncate(6);
            dirs
        };
        let roles_dir = roles_dirs.first().cloned().unwrap_or_default();
        let font_family =
            cx.new(|cx| TextField::new(c.font_family.clone(), "SF Mono", cx).tab_stop());
        let command = cx.new(|cx| {
            TextField::new(shell_words::join(&c.default_command), "claude", cx).tab_stop()
        });
        let folder = cx.new(|cx| {
            TextField::new(c.default_dir.clone(), "The most recent folder", cx).tab_stop()
        });
        let keys_filter = cx.new(|cx| TextField::new(String::new(), "Filter", cx).tab_stop());
        let editor =
            cx.new(|cx| TextField::new(c.editor.clone(), "$VISUAL, then $EDITOR", cx).tab_stop());
        let mut subs = vec![
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.observe(&keys_filter, |_, _, cx| cx.notify()),
        ];
        for (field, which) in [&font_family, &command, &folder, &editor]
            .into_iter()
            .zip(TEXT_SETTINGS)
        {
            let handle = field.read(cx).focus_handle().clone();
            subs.push(cx.on_blur(&handle, window, move |this, _, cx| {
                this.commit(which, cx);
            }));
        }
        // Remember where the window was left (ADR 0163).
        subs.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.remember_frame(window, cx);
        }));
        let focus = cx.focus_handle();
        window.focus(&focus);
        let section = app.read(cx).settings_section();
        let mut this = SettingsWindow {
            app,
            focus,
            sidebar_focus: cx.focus_handle().tab_stop(true),
            section,
            font_family,
            command,
            folder,
            keys_filter,
            keys_focus: cx.focus_handle().tab_stop(true),
            editor,
            blur_track: SliderTrack::default(),
            opacity_track: SliderTrack::default(),
            open_file: Rc::new(|argv, fallback| {
                super::pane_view::spawn_opener(argv, fallback);
            }),
            roles_dir,
            roles_dirs,
            error: None,
            row_error: None,
            saved: None,
            system: None,
            field_errors: Default::default(),
            projects: Default::default(),
            scroll: ScrollHandle::new(),
            _subscriptions: subs,
        };
        this.list_again(cx);
        this
    }

    /// Records the window's frame in `gui-state.toml`; not while full
    /// screen.
    fn remember_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_fullscreen() {
            return;
        }
        let b = window.bounds();
        let display = window
            .display(cx)
            .and_then(|d| d.uuid().ok())
            .map(|u| u.to_string())
            .unwrap_or_default();
        let frame = SavedFrame {
            x: f32::from(b.origin.x),
            y: f32::from(b.origin.y),
            width: f32::from(b.size.width),
            height: f32::from(b.size.height),
            display,
        };
        self.app.update(cx, |a, cx| a.set_settings_frame(frame, cx));
    }

    pub fn section(&self) -> Section {
        self.section
    }

    /// Why something not on a row (Open config.toml) failed, if it did.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Why the last change of `key`'s row was not applied, if it was not.
    pub fn row_error(&self, key: &str) -> Option<&str> {
        self.row_error
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, e)| e.as_str())
    }

    /// `key`'s row shows Reset to default: it is off its default.
    pub fn shows_reset(&self, key: &str, cx: &App) -> bool {
        differs_from_default(self.app.read(cx).config(), key)
    }

    /// The field whose Saved mark shows, if one does.
    pub fn saved_mark(&self) -> Option<TextSetting> {
        self.saved.as_ref().map(|(w, _)| *w)
    }

    /// Explains the disabled controls by these flags, not AppKit's (for
    /// tests).
    pub fn set_system_flags(&mut self, flags: SystemFlags, cx: &mut Context<Self>) {
        self.system = Some(flags);
        cx.notify();
    }

    /// Why Appearance's `glass`, `blur` or `opacity` control is off, in
    /// the words its row shows; none while it is on.
    pub fn off_reason(&self, control: &str, cx: &App) -> Option<&'static str> {
        let c = self.app.read(cx).config();
        let sys = self.system();
        match control {
            "glass" => glass_off_reason(sys),
            "blur" => blur_off_reason(c, sys),
            "opacity" => opacity_off_reason(c, sys),
            _ => None,
        }
    }

    /// Window opacity's hint: why it is off, or what it sets under glass.
    pub fn opacity_hint(&self, cx: &App) -> Option<&'static str> {
        let c = self.app.read(cx).config();
        self.off_reason("opacity", cx)
            .or(opacity_hint(c, self.system()))
    }

    fn system(&self) -> SystemFlags {
        self.system.unwrap_or_else(|| SystemFlags {
            reduce_transparency: native::reduce_transparency(),
            glass_available: native::glass_available(),
            reduce_motion: native::reduce_motion(),
        })
    }

    /// `row` with what every `[gui]` row has (#259): Reset to default
    /// while `key` is off its default, and why its last change failed.
    fn keyed(
        &self,
        row: SettingRow,
        key: &'static str,
        c: &GuiConfig,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> SettingRow {
        let reset = differs_from_default(c, key).then(|| {
            tab_stop(
                icon_button(
                    SharedString::from(format!("reset-{key}")),
                    Icon::Restart,
                    theme,
                    true,
                    Tip::new("Reset to default"),
                ),
                theme,
            )
            .debug_selector(move || format!("reset-{key}"))
            .on_click(cx.listener(move |this, _, _, cx| this.reset(key, cx)))
        });
        let note = self.row_error(key).map(|e| {
            error_text(SharedString::from(e.to_owned()), theme)
                .debug_selector(move || format!("settings-row-error-{key}"))
        });
        row.maybe_reset(reset).maybe_note(note)
    }

    /// Why `which`'s text was not applied, if it was not.
    pub fn field_error(&self, which: TextSetting) -> Option<&str> {
        self.field_errors[which as usize].as_deref()
    }

    /// `which`'s error, as a note under its row's control.
    fn error_note(&self, which: TextSetting, theme: &Theme) -> Option<Div> {
        self.field_error(which).map(|e| {
            error_text(SharedString::from(e.to_owned()), theme)
                .debug_selector(move || format!("settings-error-{which:?}"))
        })
    }

    /// `which`'s field, as wide as its row allows up to a limit, and its
    /// Saved mark.
    fn text_field(&self, which: TextSetting, theme: &Theme, cx: &App) -> Div {
        div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::SM))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(FIELD_MAX_WIDTH))
                    .debug_selector(move || format!("field-{which:?}"))
                    .on_mouse_down(MouseButton::Left, keep_focus)
                    .child(self.field(which).clone()),
            )
            .children(self.saved_mark_el(which, theme, cx))
    }

    /// ✓ Saved beside a field that applied just now; it fades in unless
    /// motion is reduced.
    fn saved_mark_el(&self, which: TextSetting, theme: &Theme, cx: &App) -> Option<AnyElement> {
        if self.saved_mark() != Some(which) {
            return None;
        }
        let mark = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::XXS))
            .type_style(text::CALLOUT)
            .text_color(theme.secondary)
            .debug_selector(move || format!("saved-{which:?}"))
            .child(super::icons::icon(Icon::Check).text_color(theme.secondary))
            .child("Saved");
        Some(appear(
            mark,
            SharedString::from(format!("saved-{which:?}")),
            0.0,
            150,
            reduces_motion(cx),
        ))
    }

    fn field(&self, which: TextSetting) -> &Entity<TextField> {
        match which {
            TextSetting::FontFamily => &self.font_family,
            TextSetting::DefaultCommand => &self.command,
            TextSetting::DefaultDir => &self.folder,
            TextSetting::Editor => &self.editor,
        }
    }

    pub fn field_text(&self, which: TextSetting, cx: &App) -> String {
        self.field(which).read(cx).text().to_owned()
    }

    /// Types into a field (as a paste would), without applying it.
    pub fn set_field_text(&mut self, which: TextSetting, text: String, cx: &mut Context<Self>) {
        self.field(which).update(cx, |f, cx| f.set_text(text, cx));
    }

    pub fn focus_field(&self, which: TextSetting, window: &mut Window, cx: &App) {
        window.focus(self.field(which).read(cx).focus_handle());
    }

    /// Shows `section`, from its top, and remembers it as the last one.
    pub fn show_section(&mut self, section: Section, cx: &mut Context<Self>) {
        if section != self.section {
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
        self.section = section;
        self.app
            .update(cx, |a, cx| a.set_settings_section(section, cx));
        self.list_again(cx);
        cx.notify();
    }

    /// Opening Roles lists them again (a hand edit shows), and Projects
    /// the projects.
    fn list_again(&mut self, cx: &mut Context<Self>) {
        match self.section {
            Section::Roles => {
                let dir = self.roles_dir.clone();
                self.app.update(cx, |a, cx| a.fetch_roles(&dir, cx));
            }
            Section::Projects => self.app.update(cx, |a, cx| a.fetch_projects(cx)),
            _ => {}
        }
    }

    /// The section `step` places from the shown one (↑ / ↓ in the
    /// sidebar, ⌘[ / ⌘]).
    fn step_section(&mut self, step: i32, cx: &mut Context<Self>) {
        let next = self.section.step(step);
        if next != self.section {
            self.show_section(next, cx);
        }
    }

    /// The folder Settings › Roles lists the roles from.
    pub fn roles_dir(&self) -> &str {
        &self.roles_dir
    }

    /// Settings › Roles lists the roles of another folder.
    pub fn pick_roles_dir(&mut self, dir: String, cx: &mut Context<Self>) {
        self.roles_dir = dir;
        self.show_section(Section::Roles, cx);
    }

    /// Applies one change; a failure (the file cannot be written) is shown
    /// on its row.
    pub fn change(&mut self, change: Change, cx: &mut Context<Self>) {
        let key = change.key();
        let result = self
            .app
            .update(cx, |a, cx| a.change_settings(vec![change], cx));
        self.row_error = result.err().map(|e| (key, e));
        self.error = None;
        cx.notify();
    }

    /// Reset to default (#259): `key` goes back to its default, live, and
    /// leaves `[gui]`; a field shows the default text. A failure is shown
    /// on its row.
    pub fn reset(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let result = self.app.update(cx, |a, cx| a.reset_settings(&[key], cx));
        self.error = None;
        if let Err(e) = result {
            self.row_error = Some((key, e));
            cx.notify();
            return;
        }
        self.row_error = None;
        if let Some(which) = TEXT_SETTINGS.into_iter().find(|w| w.key() == key) {
            self.field_errors[which as usize] = None;
            let text = which.saved_text(self.app.read(cx).config());
            self.field(which).update(cx, |f, cx| f.set_text(text, cx));
            if self.saved_mark() == Some(which) {
                self.saved = None;
            }
        }
        cx.notify();
    }

    /// Escape in a field whose text is not the saved value puts the saved
    /// value back, writing nothing (#259). False when it already was.
    pub fn revert_field(&mut self, which: TextSetting, cx: &mut Context<Self>) -> bool {
        let saved = which.saved_text(self.app.read(cx).config());
        let dirty = self.field_text(which, cx) != saved;
        if dirty {
            self.field(which).update(cx, |f, cx| f.set_text(saved, cx));
        }
        let had_error = self.field_errors[which as usize].take().is_some();
        if dirty || had_error {
            cx.notify();
        }
        dirty || had_error
    }

    /// Applies a text field's text. One that cannot be applied (a command
    /// that does not parse, a file that cannot be written) stays in the
    /// field, with why under it.
    pub fn commit(&mut self, which: TextSetting, cx: &mut Context<Self>) {
        let change = match which {
            TextSetting::FontFamily => Ok(Change::FontFamily(self.field_text(which, cx))),
            TextSetting::DefaultDir => Ok(Change::DefaultDir(self.field_text(which, cx))),
            TextSetting::DefaultCommand => {
                parse_command_line(&self.field_text(which, cx)).map(Change::DefaultCommand)
            }
            // Blank is allowed: $VISUAL, then $EDITOR.
            TextSetting::Editor => {
                let line = self.field_text(which, cx);
                shell_words::split(&line)
                    .map(|_| Change::Editor(line))
                    .map_err(|e| format!("cannot parse the command: {e}"))
            }
        };
        let before = self.app.read(cx).config().clone();
        let result = change.and_then(|change| {
            self.app
                .update(cx, |a, cx| a.change_settings(vec![change], cx))
        });
        let applied = result.is_ok();
        self.field_errors[which as usize] = result.err();
        cx.notify();
        if !applied {
            return;
        }
        // Show what was kept (trimmed, or the default family).
        let c = self.app.read(cx).config();
        let changed = *c != before;
        let text = which.saved_text(c);
        if changed {
            self.show_saved(which, cx);
        }
        let field = self.field(which).clone();
        if field.read(cx).text() != text {
            field.update(cx, |f, cx| f.set_text(text, cx));
        }
    }

    /// ✓ Saved beside `which` for [`SAVED_FOR`]; only when its value was
    /// written, not on every commit (a click elsewhere that changed
    /// nothing).
    fn show_saved(&mut self, which: TextSetting, cx: &mut Context<Self>) {
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.saved = None;
                cx.notify();
            });
        });
        self.saved = Some((which, timer));
    }

    /// Opens `config.toml` with something else than `open` (for tests).
    pub fn set_opener(&mut self, open: impl Fn(Vec<String>, Vec<String>) + 'static) {
        self.open_file = Rc::new(open);
    }

    /// Opens `config.toml` in `[gui] editor`, or the default text editor;
    /// a missing file is made (an empty `[gui]`) so there is one to open.
    fn open_config(&mut self, cx: &mut Context<Self>) {
        let (dir, editor) = {
            let a = self.app.read(cx);
            (a.state_dir().to_owned(), a.config().editor.clone())
        };
        let path = dir.join("config.toml");
        if !path.exists()
            && let Err(e) = crate::core::config::save_gui_values(&dir, Vec::new())
        {
            self.error = Some(format!("cannot make {}: {e}", path.display()));
            cx.notify();
            return;
        }
        let editor = Some(editor.trim()).filter(|e| !e.is_empty());
        (self.open_file)(
            editor_command(editor, &path, None, None),
            editor_command(None, &path, None, None),
        );
    }

    /// Where the app is connected, as Agents › Connection shows it.
    pub fn connection_label(&self, cx: &App) -> String {
        target_label(self.app.read(cx).target())
    }

    /// The value shown beside the `blur` or `opacity` slider.
    pub fn slider_label(&self, id: &str, cx: &App) -> String {
        let c = self.app.read(cx).config();
        match id {
            "blur" => format!("{} pt", c.blur),
            "opacity" => format!("{} %", (c.window_opacity * 100.0).round()),
            _ => String::new(),
        }
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    let path = path.to_string_lossy().into_owned();
                    this.folder.update(cx, |f, cx| f.set_text(path, cx));
                    this.commit(TextSetting::DefaultDir, cx);
                });
            }
        })
        .detach();
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if move_focus(ev, window) {
            cx.stop_propagation();
            return;
        }
        // ⌘[ and ⌘]: the previous or next section, from anywhere.
        let m = &ev.keystroke.modifiers;
        if m.platform && !(m.shift || m.control || m.alt || m.function) {
            let step = match ev.keystroke.key.as_str() {
                "[" => Some(-1),
                "]" => Some(1),
                _ => None,
            };
            if let Some(step) = step {
                // The focused control goes with its section: the window
                // keeps the keyboard.
                if !self.sidebar_focus.is_focused(window) {
                    window.focus(&self.focus);
                }
                self.step_section(step, cx);
                cx.stop_propagation();
                return;
            }
        }
        // Escape in a field with unsaved text puts the saved text back.
        if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
            let focused = TEXT_SETTINGS
                .into_iter()
                .find(|w| self.field(*w).read(cx).focus_handle().is_focused(window));
            if let Some(which) = focused
                && self.revert_field(which, cx)
            {
                cx.stop_propagation();
            }
            return;
        }
        if ev.keystroke.key != "enter" {
            return;
        }
        // Return in Settings › Projects' form saves it.
        if self.project_field_focused(window, cx) {
            self.save_project(cx);
            cx.stop_propagation();
            return;
        }
        let focused = TEXT_SETTINGS
            .into_iter()
            .find(|w| self.field(*w).read(cx).focus_handle().is_focused(window));
        if let Some(which) = focused {
            self.commit(which, cx);
            cx.stop_propagation();
        }
    }

    /// The section list (ADR 0163): one Tab stop; ↑ and ↓ move between the
    /// sections without wrapping, a click shows one. Its column leaves room
    /// under the list for a footer.
    fn sidebar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let t = *theme;
        let mut list = div()
            .id("settings-sidebar")
            .debug_selector(|| "settings-sidebar".to_owned())
            .flex()
            .flex_col()
            .gap(px(space::XXS))
            .rounded(px(radius::MD));
        for (i, &section) in Section::ALL.iter().enumerate() {
            let selected = section == self.section;
            list = list.child(
                div()
                    .id(("settings-section", i))
                    .debug_selector(move || format!("settings-section-{}", section.title()))
                    .flex()
                    .items_center()
                    .h(px(chrome::CONTROL_HEIGHT))
                    .px(px(space::SM))
                    .rounded(px(radius::MD))
                    .cursor_pointer()
                    .child(section.title())
                    .map(|item| {
                        if selected {
                            item.bg(t.accent).text_color(t.on_accent)
                        } else {
                            item.hover(move |s| s.bg(t.hover))
                                .active(move |s| s.bg(t.pressed))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.show_section(section, cx))),
            );
        }
        let ring = focus_ring(theme);
        let list = list
            .track_focus(&self.sidebar_focus)
            .focus(move |s| s.shadow(vec![ring]))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.modifiers.modified() {
                    return;
                }
                let step = match ev.keystroke.key.as_str() {
                    "up" => -1,
                    "down" => 1,
                    _ => return,
                };
                this.step_section(step, cx);
                cx.stop_propagation();
            }));
        // Open config.toml: only the local file can be opened here.
        let local = *self.app.read(cx).target() == Target::Local;
        let footer = local.then(|| {
            tab_stop(
                button(
                    "open-config",
                    "Open config.toml",
                    theme,
                    ButtonKind::Secondary,
                    true,
                ),
                theme,
            )
            // After the section's controls in the Tab order.
            .tab_index(1)
            .debug_selector(|| "open-config".to_owned())
            .on_click(cx.listener(|this, _, _, cx| this.open_config(cx)))
        });
        div()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .justify_between()
            .p(px(space::SM))
            .border_r_1()
            .border_color(theme.separator)
            .child(list)
            .children(footer)
    }

    /// A segmented control (ADR 0101): one Tab stop; ← and → pick the
    /// previous or next choice, a click picks one. A disabled one is
    /// dimmed and takes neither.
    fn choices<T: Copy + PartialEq + 'static>(
        &self,
        c: Choices<'_, T>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Choices {
            id,
            all,
            current,
            enabled,
            label,
            selector,
            pick,
        } = c;
        let mut row = div()
            .id(id)
            .debug_selector(move || format!("choices-{id}"))
            .flex()
            .flex_row()
            .gap(px(space::XXS))
            .rounded(px(radius::MD));
        for (i, &choice) in all.iter().enumerate() {
            let p = pill((id, i), label(choice), choice == current, theme)
                .debug_selector(move || selector(choice));
            row = row.child(if enabled {
                p.on_click(cx.listener(move |this, _, _, cx| pick(this, choice, cx)))
            } else {
                p.opacity(0.5)
            });
        }
        if !enabled {
            return row;
        }
        let all = all.to_vec();
        tab_stop(row, theme).on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
            let step = arrow_step(
                &ev.keystroke.key,
                ev.keystroke.modifiers.modified(),
                Axis::Row,
            );
            if let Some(next) = step.and_then(|d| step_choice(&all, current, d)) {
                pick(this, next, cx);
                cx.stop_propagation();
            }
        }))
    }

    /// `−  value  +` (ADR 0101): one Tab stop; ← and ↓ step down, → and ↑
    /// up. A button at the end of the range is dimmed.
    fn stepper(
        &self,
        s: Stepper,
        theme: &Theme,
        cx: &mut Context<Self>,
        step: impl Fn(&mut Self, f32, &mut Context<Self>) + Clone + 'static,
    ) -> Stateful<Div> {
        let Stepper {
            id,
            value,
            can_down,
            can_up,
        } = s;
        let side = |suffix: &'static str, label: &'static str, sign: f32, enabled: bool| {
            let b = button(
                SharedString::from(format!("{id}-{suffix}")),
                label,
                theme,
                ButtonKind::Secondary,
                enabled,
            )
            .w(px(chrome::CONTROL_HEIGHT))
            .debug_selector(move || format!("{id}-{suffix}"));
            let step = step.clone();
            if enabled {
                b.on_click(cx.listener(move |this, _, _, cx| step(this, sign, cx)))
            } else {
                b
            }
        };
        let down = side("down", "−", -1.0, can_down);
        let up = side("up", "+", 1.0, can_up);
        let row = div()
            .id(id)
            .debug_selector(move || format!("{id}-stepper"))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::SM))
            .rounded(px(radius::MD))
            .child(down)
            .child(
                div()
                    .min_w(px(56.))
                    .flex()
                    .justify_center()
                    .debug_selector(move || format!("{id}-value"))
                    .child(SharedString::from(value)),
            )
            .child(up);
        if !can_down && !can_up {
            return row;
        }
        tab_stop(row, theme).on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
            let d = arrow_step(
                &ev.keystroke.key,
                ev.keystroke.modifiers.modified(),
                Axis::Stepper,
            );
            match d {
                Some(-1) if can_down => step(this, -1.0, cx),
                Some(1) if can_up => step(this, 1.0, cx),
                Some(_) => {}
                None => return,
            }
            cx.stop_propagation();
        }))
    }

    /// A slider with its value beside it (#258): one Tab stop; ← and ↓
    /// step down, → and ↑ up. A press or drag on the track sets the value
    /// under it, snapped to the step.
    fn slider_control(&self, s: Slider, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let Slider {
            id,
            value,
            range: (min, max, step),
            enabled,
            change,
        } = s;
        let track = match id {
            "blur" => &self.blur_track,
            _ => &self.opacity_track,
        };
        let view = cx.entity().downgrade();
        let bar = slider(
            id,
            slider_fraction(value, min, max),
            enabled,
            track,
            theme,
            move |f, _, cx| {
                let v = slider_value(f, min, max, step);
                let _ = view.update(cx, |this, cx| this.change(change(v), cx));
            },
        );
        let label = self.slider_label(id, cx);
        let row = div()
            .id(SharedString::from(format!("{id}-control")))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::MD))
            .rounded(px(radius::MD))
            .child(bar)
            .child(
                div()
                    .min_w(px(48.))
                    .text_color(if enabled { theme.text } else { theme.tertiary })
                    .debug_selector(move || format!("{id}-value"))
                    .child(SharedString::from(label)),
            );
        if !enabled {
            return row;
        }
        tab_stop(row, theme).on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
            let Some(d) = arrow_step(
                &ev.keystroke.key,
                ev.keystroke.modifiers.modified(),
                Axis::Stepper,
            ) else {
                return;
            };
            this.change(change(value + d as f32 * step), cx);
            cx.stop_propagation();
        }))
    }

    /// The shown section's groups.
    fn body(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match self.section {
            Section::General => self.general(theme, cx),
            Section::Appearance => self.appearance(theme, cx),
            Section::Terminal => self.terminal(theme, cx),
            Section::Agents => self.agents(theme, cx),
            Section::Roles => self.roles(theme, cx),
            Section::Projects => self.projects_section(theme, cx),
            Section::Keys => self.keys(theme, cx),
        }
    }

    /// An on/off row writing `change(!on)`, with its hint.
    #[allow(clippy::too_many_arguments)]
    fn switch_row(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        change: fn(bool) -> Change,
        hint: impl Into<SharedString>,
        c: &GuiConfig,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> SettingRow {
        let control = switch(id, on, theme)
            .on_click(cx.listener(move |this, _, _, cx| this.change(change(!on), cx)));
        let key = change(on).key();
        let row = setting_row(id, label, control, theme).hint(hint);
        self.keyed(row, key, c, theme, cx)
    }

    fn general(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = self.app.read(cx).config().clone();
        let motion = self.choices(
            Choices {
                id: "motion",
                all: &MotionChoice::ALL,
                current: c.reduce_motion,
                enabled: true,
                label: MotionChoice::title,
                selector: |m| format!("motion-{}", m.title()),
                pick: |this, m, cx| this.change(Change::ReduceMotion(m), cx),
            },
            theme,
            cx,
        );
        let system_hint = if self.system().reduce_motion {
            "System: Reduce Motion is on in System Settings"
        } else {
            "System: Reduce Motion is off in System Settings"
        };
        let notifications_hint = self
            .app
            .read(cx)
            .notifications_notice()
            .unwrap_or("When an agent needs you or finishes");
        let agents = setting_group("general-agents", theme)
            .title("Agents")
            .row(self.switch_row(
                "confirm-kill",
                "Confirm before killing",
                c.confirm_kill,
                Change::ConfirmKill,
                "Kill asks first; closing a pane only detaches",
                &c,
                theme,
                cx,
            ))
            // Why notifications that are on cannot be shown (#243).
            .row(self.switch_row(
                "notifications",
                "Notifications",
                c.notifications,
                Change::Notifications,
                notifications_hint,
                &c,
                theme,
                cx,
            ))
            .row(self.switch_row(
                "celebrate",
                "Celebrate success",
                c.celebrate,
                Change::Celebrate,
                "A soft sound and a small burst when an agent exits with code 0",
                &c,
                theme,
                cx,
            ))
            // ADR 0168: write only, always with a notice.
            .row(self.switch_row(
                "agent-clipboard",
                "Agents may copy",
                c.agent_clipboard,
                Change::AgentClipboard,
                "OSC 52 copies reach the clipboard, with a notice; agents never read it",
                &c,
                theme,
                cx,
            ));
        let window = setting_group("general-window", theme)
            .title("Window")
            .row(self.switch_row(
                "focus-mode",
                "Focus mode",
                c.focus_mode,
                Change::FocusMode,
                "Dim the panes that do not have focus",
                &c,
                theme,
                cx,
            ))
            .row(self.keyed(
                setting_row("motion", "Motion", motion, theme).hint(system_hint),
                "reduce_motion",
                &c,
                theme,
                cx,
            ));
        vec![agents.into_any_element(), window.into_any_element()]
    }

    fn appearance(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = self.app.read(cx).config().clone();
        // Each control that does nothing now is off, and says why (#259).
        let glass_off = self.off_reason("glass", cx);
        let blur_off = self.off_reason("blur", cx);
        let opacity_off = self.off_reason("opacity", cx);
        let themes = self.choices(
            Choices {
                id: "theme",
                all: &ThemeChoice::ALL,
                current: c.theme,
                enabled: true,
                label: ThemeChoice::title,
                selector: |t| format!("theme-{}", t.title()),
                pick: |this, t, cx| this.change(Change::Theme(t), cx),
            },
            theme,
            cx,
        );
        let blur = self.slider_control(
            Slider {
                id: "blur",
                value: c.blur,
                range: (BLUR_MIN, BLUR_MAX, BLUR_STEP),
                enabled: blur_off.is_none(),
                change: Change::Blur,
            },
            theme,
            cx,
        );
        let opacity_slider = self.slider_control(
            Slider {
                id: "opacity",
                value: c.window_opacity,
                range: (OPACITY_MIN, OPACITY_MAX, OPACITY_STEP),
                enabled: opacity_off.is_none(),
                change: Change::WindowOpacity,
            },
            theme,
            cx,
        );
        let marks = self.choices(
            Choices {
                id: "agent-marks",
                all: &[false, true],
                current: c.agent_emoji,
                enabled: true,
                label: |emoji| if emoji { "Emoji" } else { "Colour" },
                selector: |emoji| format!("agent-marks-{}", if emoji { "Emoji" } else { "Colour" }),
                pick: |this, emoji, cx| this.change(Change::AgentEmoji(emoji), cx),
            },
            theme,
            cx,
        );
        // Liquid glass (ADR 0049): macOS 26 only, and not under Reduce
        // Transparency.
        let glass_hint =
            glass_off.unwrap_or("Liquid glass behind the window or only its sidebar and bar");
        let glass = self.choices(
            Choices {
                id: "glass",
                all: &GlassChoice::ALL,
                current: c.glass,
                enabled: glass_off.is_none(),
                label: GlassChoice::title,
                selector: |g| format!("glass-{}", g.title()),
                pick: |this, g, cx| this.change(Change::Glass(g), cx),
            },
            theme,
            cx,
        );
        let opacity_hint = self.opacity_hint(cx);
        let window = setting_group("appearance-window", theme)
            .title("Window")
            .row(self.keyed(
                setting_row("theme", "Theme", themes, theme),
                "theme",
                &c,
                theme,
                cx,
            ))
            .row(self.keyed(
                setting_row("glass", "Liquid glass", glass, theme).hint(glass_hint),
                "glass",
                &c,
                theme,
                cx,
            ))
            .row(self.keyed(
                setting_row("blur", "Blur", blur, theme).maybe_hint(blur_off),
                "blur",
                &c,
                theme,
                cx,
            ))
            .row(
                self.keyed(
                    setting_row("opacity", "Window opacity", opacity_slider, theme)
                        .maybe_hint(opacity_hint),
                    "window_opacity",
                    &c,
                    theme,
                    cx,
                ),
            );
        let agents = setting_group("appearance-agents", theme)
            .title("Agents")
            .row(
                self.keyed(
                    setting_row("agent-marks", "Agent marks", marks, theme)
                        .hint("Each agent's mark in the sidebar and its pane header"),
                    "agent_emoji",
                    &c,
                    theme,
                    cx,
                ),
            );
        vec![window.into_any_element(), agents.into_any_element()]
    }

    fn terminal(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = self.app.read(cx).config().clone();
        let size = c.font_size;
        let font_size = self.stepper(
            Stepper {
                id: "font-size",
                value: format!("{size} pt"),
                can_down: size > FONT_SIZE_MIN,
                can_up: size < FONT_SIZE_MAX,
            },
            theme,
            cx,
            move |this, sign, cx| this.change(Change::FontSize(size + sign * FONT_SIZE_STEP), cx),
        );
        let blink = self.choices(
            Choices {
                id: "cursor-blink",
                all: &BlinkChoice::ALL,
                current: c.cursor_blink,
                enabled: true,
                label: BlinkChoice::title,
                selector: |b| format!("cursor-blink-{}", b.as_str()),
                pick: |this, b, cx| this.change(Change::CursorBlink(b), cx),
            },
            theme,
            cx,
        );
        let option_meta = self.choices(
            Choices {
                id: "option-as-meta",
                all: &OptionAsMeta::ALL,
                current: c.option_as_meta,
                enabled: true,
                label: OptionAsMeta::title,
                selector: |o| format!("option-as-meta-{}", o.title()),
                pick: |this, o, cx| this.change(Change::OptionAsMeta(o), cx),
            },
            theme,
            cx,
        );
        // A step button at the end of the range is off: say so.
        let size_hint = if size <= FONT_SIZE_MIN {
            Some("8 pt is the smallest")
        } else if size >= FONT_SIZE_MAX {
            Some("32 pt is the largest")
        } else {
            None
        };
        let family = self.text_field(TextSetting::FontFamily, theme, cx);
        let text_group = setting_group("terminal-text", theme)
            .title("Text")
            .row(
                self.keyed(
                    setting_row("font-family", "Font", family, theme)
                        .hint("An installed family; Menlo when it is missing")
                        .maybe_note(self.error_note(TextSetting::FontFamily, theme)),
                    "font_family",
                    &c,
                    theme,
                    cx,
                ),
            )
            .row(self.keyed(
                setting_row("font-size", "Font size", font_size, theme).maybe_hint(size_hint),
                "font_size",
                &c,
                theme,
                cx,
            ))
            .row(
                self.keyed(
                    setting_row("cursor-blink", "Cursor blink", blink, theme)
                        .hint("Only in the focused pane, and never with reduced motion"),
                    "cursor_blink",
                    &c,
                    theme,
                    cx,
                ),
            );
        let keyboard = setting_group("terminal-keyboard", theme)
            .title("Keyboard")
            .row(self.keyed(
                setting_row("option-as-meta", "Option as Meta", option_meta, theme),
                "option_as_meta",
                &c,
                theme,
                cx,
            ))
            .footer("Option+key sends Esc and the key. The other Option types # @ € [ ]");
        vec![text_group.into_any_element(), keyboard.into_any_element()]
    }

    fn agents(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = self.app.read(cx).config().clone();
        let local = *self.app.read(cx).target() == Target::Local;
        let mut folder = div()
            .w_full()
            .max_w(px(FIELD_MAX_WIDTH))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::SM))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "field-DefaultDir".to_owned())
                    .on_mouse_down(MouseButton::Left, keep_focus)
                    .child(self.folder.clone()),
            );
        if local {
            folder = folder.child(
                tab_stop(
                    button(
                        "choose-folder",
                        "Choose…",
                        theme,
                        ButtonKind::Secondary,
                        true,
                    ),
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
            );
        }
        let folder = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::SM))
            .child(folder)
            .children(self.saved_mark_el(TextSetting::DefaultDir, theme, cx));
        let command = self.text_field(TextSetting::DefaultCommand, theme, cx);
        let editor = self.text_field(TextSetting::Editor, theme, cx);
        let new_agents = setting_group("agents-new", theme)
            .title("New agents")
            .row(
                self.keyed(
                    setting_row("default-command", "Default command", command, theme)
                        .hint("New agent (⌘N) starts with it; shell quoting applies")
                        .maybe_note(self.error_note(TextSetting::DefaultCommand, theme)),
                    "default_command",
                    &c,
                    theme,
                    cx,
                ),
            )
            .row(
                self.keyed(
                    setting_row("default-folder", "Default folder", folder, theme)
                        .hint("New agent's folder; empty: the most recent one")
                        .maybe_note(self.error_note(TextSetting::DefaultDir, theme)),
                    "default_dir",
                    &c,
                    theme,
                    cx,
                ),
            );
        let files = setting_group("agents-files", theme).title("Files").row(
            self.keyed(
                setting_row("editor", "Open files with", editor, theme)
                    .hint("⌘-click on a path opens it with this command line")
                    .maybe_note(self.error_note(TextSetting::Editor, theme)),
                "editor",
                &c,
                theme,
                cx,
            ),
        );
        let change = tab_stop(
            button(
                "connection-change",
                "Change…",
                theme,
                ButtonKind::Secondary,
                true,
            ),
            theme,
        )
        .debug_selector(|| "connection-change".to_owned())
        .on_click(|_, _, cx| switch_fleetd(cx));
        let target = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::MD))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.secondary)
                    .debug_selector(|| "connection-target".to_owned())
                    .child(SharedString::from(self.connection_label(cx))),
            )
            .child(change);
        let connection = setting_group("agents-connection", theme)
            .title("Connection")
            .row(
                setting_row("connection", "fleetd", target, theme)
                    .hint("Where agents run; Change… opens the Connect sheet"),
            );
        // Finished agents (ADR 0194).
        let finished = setting_group("agents-finished", theme)
            .title("Finished agents")
            .row(self.switch_row(
                "fold-finished",
                "Fold finished agents",
                c.fold_finished,
                Change::FoldFinished,
                "Finished agents leave the tree for each group's Finished list",
                &c,
                theme,
                cx,
            ))
            .row(self.switch_row(
                "keep-failed",
                "Keep failed agents visible",
                c.keep_failed,
                Change::KeepFailed,
                "A failed exit, or one without a done report, keeps its row until dismissed",
                &c,
                theme,
                cx,
            ))
            .row(self.switch_row(
                "close-finished-panes",
                "Close finished panes",
                c.close_finished_panes,
                Change::CloseFinishedPanes,
                "Panes of agents that reported done close after a few seconds (⌘⇧T reopens)",
                &c,
                theme,
                cx,
            ));
        vec![
            new_agents.into_any_element(),
            files.into_any_element(),
            finished.into_any_element(),
            connection.into_any_element(),
        ]
    }

    /// Settings › Roles (ADR 0135): every role the daemon lists, read-only,
    /// grouped User, Project (of the picked folder), Built-in and Presets,
    /// each with its program, vars, `spawnable_by`, `manages` and file; a
    /// load error in red under its row, a shadowed role dimmed.
    fn roles(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let app = self.app.read(cx);
        // The picked folder's list, shared (an `Arc`), not copied.
        let (roles, seq) = app.roles_in(&self.roles_dir);
        let listed = seq > 0;
        let local = *app.target() == Target::Local;
        let roles_folder = app.state_dir().join("roles");
        let home = app.home.clone();
        let mut dirs = div().flex().flex_row().flex_wrap().gap(px(space::XS));
        for (i, d) in self.roles_dirs.iter().enumerate() {
            let kind = if *d == self.roles_dir {
                ButtonKind::Primary
            } else {
                ButtonKind::Secondary
            };
            let dir = d.clone();
            dirs = dirs.child(
                tab_stop(
                    button(
                        ("roles-dir", i),
                        crate::core::sidebar::tilde(d, &home),
                        theme,
                        kind,
                        true,
                    ),
                    theme,
                )
                .debug_selector(move || format!("roles-dir-{i}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.pick_roles_dir(dir.clone(), cx);
                })),
            );
        }
        let mut folder = setting_group("roles-folder", theme).row(
            setting_row("roles-folder", "Folder", dirs, theme)
                .hint("Project roles are the folder's checkout's .fleet/roles/"),
        );
        if local {
            folder = folder.below(
                div().flex().flex_row().child(
                    tab_stop(
                        button(
                            "reveal-roles",
                            "Reveal in Finder",
                            theme,
                            ButtonKind::Secondary,
                            true,
                        ),
                        theme,
                    )
                    .debug_selector(|| "reveal-roles".to_owned())
                    .on_click(move |_, _, _| {
                        let target = if roles_folder.is_dir() {
                            roles_folder.clone()
                        } else {
                            roles_folder
                                .parent()
                                .map(|p| p.to_path_buf())
                                .unwrap_or_default()
                        };
                        if let Err(e) = std::process::Command::new("open").arg(target).spawn() {
                            eprintln!("fleet-gui: cannot reveal the roles folder: {e}");
                        }
                    }),
                ),
            );
        }
        // What the list says about itself: listing, too old, why not.
        let mut status: Vec<Div> = Vec::new();
        if !listed {
            status.push(dim_line("Listing…", theme));
        } else if roles.fallback {
            status.push(dim_line(
                "This fleetd is too old for roles: the New agent sheet offers the GUI's own presets",
                theme,
            ));
        }
        if let Some(n) = &roles.note {
            status.push(
                div()
                    .debug_selector(|| "settings-roles-note".to_owned())
                    .type_style(text::CALLOUT)
                    .text_color(theme.secondary)
                    .child(SharedString::from(n.clone())),
            );
        }
        for e in &roles.errors {
            status.push(
                div()
                    .type_style(text::CALLOUT)
                    .text_color(theme.danger)
                    .child(SharedString::from(e.clone())),
            );
        }
        if listed && roles.roles.is_empty() && !roles.fallback {
            status.push(dim_line("No roles", theme));
        }
        let mut list = div()
            .debug_selector(|| "settings-roles".to_owned())
            .flex()
            .flex_col()
            .gap(px(space::LG));
        if !status.is_empty() {
            list = list.child(setting_group("roles-status", theme).rows(status));
        }
        let mut n = 0usize;
        for (group, rows) in roles.groups() {
            let title = match group {
                Group::Project if !roles.checkout.is_empty() => format!(
                    "Project ({})",
                    crate::core::sidebar::tilde(&roles.checkout, &home)
                ),
                g => g.title().to_owned(),
            };
            let mut g = setting_group(format!("roles-{}", group.title()), theme).title(title);
            for r in rows {
                g = g.row(role_row(n, r, theme));
                n += 1;
            }
            if group == Group::Preset {
                g = g.footer(PRESETS_NOTE);
            }
            list = list.child(g);
        }
        vec![
            folder.into_any_element(),
            list.into_any_element(),
            div()
                .type_style(text::SUBHEADLINE)
                .text_color(theme.tertiary)
                .child("Edit role files in ~/.fleet/roles/ (user) or .fleet/roles/ (project).")
                .into_any_element(),
        ]
    }

    /// The shortcuts the Keys filter keeps, each with its keys.
    pub fn shown_shortcuts(&self, cx: &App) -> Vec<(&'static ShortcutRow, String)> {
        let query = self.keys_filter.read(cx).text();
        SHORTCUTS
            .iter()
            .filter_map(|s| {
                let keys = keymap::shortcuts_named(s.action, cx).unwrap_or_default();
                s.matches(&keys, query).then_some((s, keys))
            })
            .collect()
    }

    /// Settings › Keys (#260): the filter, then the shortcuts it keeps, by
    /// group, with their keys as the keymap has them.
    fn keys(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let shown = self.shown_shortcuts(cx);
        let ring = focus_ring(theme);
        let mut list = div()
            .id("keys-list")
            .debug_selector(|| "keys-list".to_owned())
            .flex()
            .flex_col()
            .gap(px(space::LG))
            .rounded(px(radius::MD))
            .track_focus(&self.keys_focus)
            .focus(move |s| s.shadow(vec![ring]))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if !ev.keystroke.modifiers.modified() && this.scroll_keys(&ev.keystroke.key) {
                    cx.notify();
                    cx.stop_propagation();
                }
            }));
        for group in KeyGroup::ALL {
            let rows: Vec<Div> = shown
                .iter()
                .filter(|(s, _)| s.group == group)
                .map(|(s, keys)| shortcut_line(s.action, s.what, keys.clone(), theme))
                .collect();
            if rows.is_empty() {
                continue;
            }
            let title = group.title();
            list = list.child(
                div()
                    .debug_selector(move || format!("keys-group-{title}"))
                    .child(
                        setting_group(format!("keys-{title}"), theme)
                            .title(title)
                            .rows(rows),
                    ),
            );
        }
        if shown.is_empty() {
            list = list.child(
                dim_line("No shortcuts match", theme).debug_selector(|| "keys-none".to_owned()),
            );
        }
        vec![
            div()
                .debug_selector(|| "keys-filter".to_owned())
                .w_full()
                .max_w(px(FIELD_MAX_WIDTH))
                // The window takes the focus on a click it gets: not one
                // on the field.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(self.keys_filter.clone())
                .into_any_element(),
            list.into_any_element(),
            div()
                .type_style(text::SUBHEADLINE)
                .text_color(theme.tertiary)
                .child("Shortcuts cannot be changed yet.")
                .into_any_element(),
        ]
    }

    /// Scrolls the pane for `key` pressed on the Keys list; false for a
    /// key that does not scroll.
    fn scroll_keys(&self, key: &str) -> bool {
        let max = self.scroll.max_offset().height;
        let page = self.scroll.bounds().size.height - px(KEYS_LINE);
        let offset = self.scroll.offset();
        // The offset goes from zero at the top down to `-max`.
        let y = match key {
            "up" => offset.y + px(KEYS_LINE),
            "down" => offset.y - px(KEYS_LINE),
            "pageup" => offset.y + page,
            "pagedown" => offset.y - page,
            "home" => px(0.),
            "end" => -max,
            _ => return false,
        };
        self.scroll
            .set_offset(point(offset.x, y.min(px(0.)).max(-max)));
        true
    }
}

/// One shortcut in Settings › Keys: what it does, and its keys.
fn shortcut_line(action: &'static str, what: &'static str, keys: String, theme: &Theme) -> Div {
    div()
        .debug_selector(move || format!("shortcut-{action}"))
        .flex()
        .flex_row()
        .justify_between()
        .gap(px(space::MD))
        .type_style(text::CALLOUT)
        .child(what)
        .child(
            div()
                .flex_none()
                .text_color(theme.secondary)
                .child(SharedString::from(keys)),
        )
}

impl Render for SettingsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let sidebar = self.sidebar(&theme, cx);
        let content = div()
            .id("settings-content")
            .debug_selector(|| "settings-content".to_owned())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::LG))
                    .p(px(space::LG))
                    .child(div().type_style(text::TITLE).child(self.section.title()))
                    .children(self.body(&theme, cx))
                    // The end of the section, for the scroll test.
                    .child(div().debug_selector(|| "settings-end".to_owned()).h(px(1.))),
            );
        let pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(content)
            .children(self.error.clone().map(|e| {
                div()
                    .px(px(space::LG))
                    .py(px(space::SM))
                    .border_t_1()
                    .border_color(theme.separator)
                    .child(
                        error_text(SharedString::from(e), &theme)
                            .debug_selector(|| "settings-error".to_owned()),
                    )
            }));
        return_is_not_a_click(div().id("settings"))
            .debug_selector(|| "settings-window".to_owned())
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_row()
            .bg(opaque(theme.raised))
            .text_color(theme.text)
            .type_style(text::BODY)
            .on_key_down(cx.listener(Self::key_down))
            // ⌘W closes Settings (it is bound to Close Pane).
            .on_action(|_: &ClosePane, window, _| window.remove_window())
            // A click off the fields ends their editing (and applies it).
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| window.focus(&this.focus)),
            )
            .child(sidebar)
            .child(pane)
    }
}

/// A press on a field stops there: the window's own mouse-down (which
/// ends editing by taking the focus) would take the focus the field just
/// got.
pub(crate) fn keep_focus(_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App) {
    cx.stop_propagation();
}

fn opaque(c: Hsla) -> Hsla {
    Hsla { a: 1.0, ..c }
}

/// What a segmented control offers ([`SettingsWindow::choices`]).
struct Choices<'a, T> {
    id: &'static str,
    all: &'a [T],
    current: T,
    enabled: bool,
    label: fn(T) -> &'static str,
    selector: fn(T) -> String,
    pick: fn(&mut SettingsWindow, T, &mut Context<SettingsWindow>),
}

/// What a stepper shows ([`SettingsWindow::stepper`]).
struct Stepper {
    id: &'static str,
    value: String,
    can_down: bool,
    can_up: bool,
}

/// What a slider sets ([`SettingsWindow::slider_control`]).
struct Slider {
    id: &'static str,
    value: f32,
    /// Its least, greatest and step.
    range: (f32, f32, f32),
    enabled: bool,
    change: fn(f32) -> Change,
}

/// One segment or tab: filled when selected.
fn pill(
    id: impl Into<ElementId>,
    label: &'static str,
    selected: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let theme = *theme;
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(chrome::CONTROL_HEIGHT - space::XS))
        .px(px(space::MD))
        .rounded(px(radius::MD))
        .type_style(text::CALLOUT)
        .cursor_pointer()
        .child(label)
        .map(|p| {
            if selected {
                p.bg(theme.accent).text_color(theme.on_accent)
            } else {
                p.border_1()
                    .border_color(theme.border)
                    .bg(theme.hover)
                    .hover(move |s| s.bg(theme.pressed))
            }
        })
}

/// An on/off switch: a Tab stop that Space toggles (ADR 0101).
fn switch(id: &'static str, on: bool, theme: &Theme) -> Stateful<Div> {
    let (w, h) = (32.0, 18.0);
    let knob = h - 4.0;
    tab_stop(div().id(id), theme)
        .debug_selector(move || format!("switch-{id}"))
        .w(px(w))
        .h(px(h))
        .flex_none()
        .rounded(px(h / 2.0))
        .cursor_pointer()
        .bg(if on { theme.accent } else { theme.pressed })
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .mt(px(1.0))
                .ml(px(if on { w - knob - 3.0 } else { 1.0 }))
                .size(px(knob))
                .rounded(px(knob / 2.0))
                .bg(gpui::white())
                .shadow_sm(),
        )
}

/// A dimmed line in a list.
pub(crate) fn dim_line(text_: &'static str, theme: &Theme) -> Div {
    div()
        .px(px(space::SM))
        .py(px(space::XXS))
        .type_style(text::CALLOUT)
        .text_color(theme.tertiary)
        .child(text_)
}

/// One role in Settings › Roles: title and badges, then program, vars,
/// `spawnable_by` and file; its load error under it in red; dimmed when
/// shadowed.
fn role_row(i: usize, r: &Role, theme: &Theme) -> Stateful<Div> {
    let mut head = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::SM))
        .child(SharedString::from(r.title().to_owned()));
    if r.manages_fleet() {
        head = head.child(
            div()
                .debug_selector(move || format!("role-fleet-{i}"))
                .px(px(space::XS))
                .rounded(px(radius::SM))
                .bg(theme.accent_tint)
                .text_color(theme.accent)
                .type_style(text::CAPTION)
                .child("manages the fleet"),
        );
    }
    if let Some(by) = r.shadowed_by {
        head = head.child(
            div()
                .text_color(theme.tertiary)
                .type_style(text::CAPTION)
                .child(SharedString::from(format!(
                    "shadowed by {}",
                    source_name(by)
                ))),
        );
    }
    let mut detail = vec![if r.spec.program.is_empty() {
        "no program".to_owned()
    } else {
        r.command_line()
    }];
    if !r.spec.vars.is_empty() {
        detail.push(format!("vars: {}", r.spec.vars.join(", ")));
    }
    detail.push(format!("spawnable by {}", r.spawnable_text()));
    if !r.path.is_empty() {
        detail.push(r.path.clone());
    }
    let mut row = div()
        .id(("role-row", i))
        .debug_selector(move || format!("role-row-{i}"))
        .flex()
        .flex_col()
        .px(px(space::SM))
        .py(px(space::XS))
        .type_style(text::CALLOUT)
        .child(head)
        .child(
            div()
                .truncate()
                .text_color(theme.secondary)
                .child(SharedString::from(detail.join(" · "))),
        );
    if let Some(e) = &r.error {
        row = row.child(
            div()
                .debug_selector(move || format!("role-error-{i}"))
                .text_color(theme.danger)
                .child(SharedString::from(e.clone())),
        );
    }
    if r.shadowed_by.is_some() {
        row = row.opacity(0.55);
    }
    row
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use crate::app::keymap::{self, TERMINAL_CONTEXT, WORKSPACE_CONTEXT, bind_keys};
    use crate::core::settings::SHORTCUTS;

    /// Context-free (and workspace and terminal) actions Settings › Keys
    /// leaves out, on purpose.
    const UNLISTED: &[&str] = &[];

    #[gpui::test]
    fn every_listed_shortcut_is_bound(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        for s in SHORTCUTS {
            let keys = cx.update(|cx| keymap::shortcuts_named(s.action, cx));
            assert!(keys.is_some(), "{} ({}) is not bound", s.action, s.what);
        }
    }

    /// The reverse (#260): what the app binds, Settings › Keys lists.
    #[gpui::test]
    fn every_binding_is_listed(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let bound: Vec<(&str, Option<String>)> = cx.update(|cx| {
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            keymap
                .bindings()
                .map(|b| (b.action().name(), b.predicate().map(|p| p.to_string())))
                .collect()
        });
        let mut missing: Vec<&str> = bound
            .iter()
            .filter(|(_, context)| {
                matches!(
                    context.as_deref(),
                    None | Some(WORKSPACE_CONTEXT | TERMINAL_CONTEXT)
                )
            })
            .map(|(name, _)| *name)
            .filter(|name| !UNLISTED.contains(name))
            .filter(|name| !SHORTCUTS.iter().any(|s| s.action == *name))
            .collect();
        missing.dedup();
        assert!(missing.is_empty(), "not in SHORTCUTS: {missing:?}");
    }

    #[gpui::test]
    fn listed_keys_are_the_keymaps(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let keys =
            |name: &str, cx: &mut TestAppContext| cx.update(|cx| keymap::shortcuts_named(name, cx));
        assert_eq!(keys("fleet::SplitDown", cx).as_deref(), Some("⇧⌘D"));
        assert_eq!(keys("fleet::ScrollToTop", cx).as_deref(), Some("⌘↑"));
        assert_eq!(keys("fleet::ScrollToBottom", cx).as_deref(), Some("⌘↓"));
        // One row for the actions that differ by a number only.
        assert_eq!(keys("fleet::SelectTab", cx).as_deref(), Some("⌥⌘1 – ⌥⌘9"));
        assert_eq!(
            keys("fleet::AnswerChoice", cx).as_deref(),
            Some("⌃⌥1 – ⌃⌥6")
        );
        assert_eq!(keys("fleet::Nothing", cx), None);
    }
}
