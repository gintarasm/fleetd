//! The Settings window's model (ADR 0044): its sections, the choices it
//! offers, what each control changes in [`GuiConfig`], and how a change is
//! written back to `[gui]` of `config.toml`. The shell draws it.

use std::io;
use std::path::Path;

use serde::Deserialize;

use super::config::{DEFAULT_FONT_FAMILY, GuiConfig, save_gui_values};
use super::cursor_blink::BlinkChoice;
use super::glass::{Backdrop, GlassChoice};
use super::theme::Appearance;

/// The window backdrop's default blur radius in points, a little over
/// AppKit's own (30).
pub const DEFAULT_BLUR: f32 = 40.0;
pub const BLUR_MIN: f32 = 0.0;
pub const BLUR_MAX: f32 = 80.0;
pub const BLUR_STEP: f32 = 10.0;

/// The window tint's default alpha (the theme's own).
pub const DEFAULT_OPACITY: f32 = 0.84;
/// Below this, text on the tint over a bright desktop gets too faint
/// (the theme's contrast tests hold down to it).
pub const OPACITY_MIN: f32 = 0.76;
pub const OPACITY_MAX: f32 = 1.0;
pub const OPACITY_STEP: f32 = 0.02;

pub const FONT_SIZE_MIN: f32 = 8.0;
pub const FONT_SIZE_MAX: f32 = 32.0;
pub const FONT_SIZE_STEP: f32 = 1.0;

/// `[gui] theme`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark];

    pub fn title(self) -> &'static str {
        match self {
            ThemeChoice::System => "System",
            ThemeChoice::Light => "Light",
            ThemeChoice::Dark => "Dark",
        }
    }

    /// The appearance to draw, given the system's.
    pub fn resolve(self, system: Appearance) -> Appearance {
        match self {
            ThemeChoice::System => system,
            ThemeChoice::Light => Appearance::Light,
            ThemeChoice::Dark => Appearance::Dark,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            ThemeChoice::System => "system",
            ThemeChoice::Light => "light",
            ThemeChoice::Dark => "dark",
        }
    }
}

/// `[gui] reduce_motion`: follow System Settings' Reduce Motion, or
/// override it either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MotionChoice {
    #[default]
    System,
    /// Always reduced.
    On,
    /// Always full motion.
    Off,
}

impl MotionChoice {
    pub const ALL: [MotionChoice; 3] = [MotionChoice::System, MotionChoice::On, MotionChoice::Off];

    pub fn title(self) -> &'static str {
        match self {
            MotionChoice::System => "System",
            MotionChoice::On => "Reduced",
            MotionChoice::Off => "Full",
        }
    }

    /// Motion is reduced, given the system setting.
    pub fn resolve(self, system: bool) -> bool {
        match self {
            MotionChoice::System => system,
            MotionChoice::On => true,
            MotionChoice::Off => false,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            MotionChoice::System => "system",
            MotionChoice::On => "on",
            MotionChoice::Off => "off",
        }
    }
}

/// `[gui] option_as_meta`: which Option key acts as Meta (Esc-prefixed
/// keys). The other side composes text (`#`, `@`, `€`, `[` on UK, German
/// and Lithuanian layouts). Ghostty's `macos-option-as-alt`. The old
/// bool still reads: `true` is `both`, `false` is `none` (ADR 0097).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OptionAsMeta {
    Left,
    Right,
    #[default]
    Both,
    None,
}

impl OptionAsMeta {
    pub const ALL: [OptionAsMeta; 4] = [
        OptionAsMeta::Left,
        OptionAsMeta::Right,
        OptionAsMeta::Both,
        OptionAsMeta::None,
    ];

    pub fn title(self) -> &'static str {
        match self {
            OptionAsMeta::Left => "Left",
            OptionAsMeta::Right => "Right",
            OptionAsMeta::Both => "Both",
            OptionAsMeta::None => "None",
        }
    }

    /// Whether a press of Option is Meta, given which device Option keys
    /// were down. With neither bit set the side is unknown, and only
    /// `Both` says yes.
    pub fn applies(self, left_down: bool, right_down: bool) -> bool {
        match self {
            OptionAsMeta::Both => true,
            OptionAsMeta::Left => left_down,
            OptionAsMeta::Right => right_down,
            OptionAsMeta::None => false,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            OptionAsMeta::Left => "left",
            OptionAsMeta::Right => "right",
            OptionAsMeta::Both => "both",
            OptionAsMeta::None => "none",
        }
    }
}

impl<'de> Deserialize<'de> for OptionAsMeta {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Flag(bool),
            Name(String),
        }
        match Raw::deserialize(d)? {
            Raw::Flag(true) => Ok(OptionAsMeta::Both),
            Raw::Flag(false) => Ok(OptionAsMeta::None),
            Raw::Name(n) => match n.as_str() {
                "left" => Ok(OptionAsMeta::Left),
                "right" => Ok(OptionAsMeta::Right),
                "both" => Ok(OptionAsMeta::Both),
                "none" => Ok(OptionAsMeta::None),
                other => Err(serde::de::Error::custom(format!(
                    "option_as_meta: expected left, right, both or none, got {other:?}"
                ))),
            },
        }
    }
}

/// A section of the Settings window, in its sidebar's order (ADR 0163).
/// Saved by name in `gui-state.toml` as the last one shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Section {
    /// The app's behaviour: kill confirmation, notifications, motion.
    #[default]
    General,
    /// The window's look.
    Appearance,
    /// The panes' font, cursor and keyboard.
    Terminal,
    /// What new agents start with.
    Agents,
    /// The roles the daemon lists, read-only (ADR 0135).
    Roles,
    /// The daemon's projects, with New / Edit / Delete (projects spec §4).
    Projects,
    Keys,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::General,
        Section::Appearance,
        Section::Terminal,
        Section::Agents,
        Section::Roles,
        Section::Projects,
        Section::Keys,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Appearance => "Appearance",
            Section::Terminal => "Terminal",
            Section::Agents => "Agents",
            Section::Roles => "Roles",
            Section::Projects => "Projects",
            Section::Keys => "Keys",
        }
    }

    /// The section `step` places from this one in the sidebar, stopping
    /// at either end (↑ / ↓ and ⌘[ / ⌘]).
    pub fn step(self, step: i32) -> Section {
        super::keyboard_nav::step_choice(&Section::ALL, self, step).unwrap_or(self)
    }
}

/// One control's new value.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Theme(ThemeChoice),
    Blur(f32),
    WindowOpacity(f32),
    FontFamily(String),
    FontSize(f32),
    ReduceMotion(MotionChoice),
    CursorBlink(BlinkChoice),
    ConfirmKill(bool),
    Notifications(bool),
    OptionAsMeta(OptionAsMeta),
    DefaultCommand(Vec<String>),
    DefaultDir(String),
    FocusMode(bool),
    Celebrate(bool),
    Glass(GlassChoice),
    /// `[gui] editor`: the command line ⌘-clicked files open with; blank
    /// for `$VISUAL`, then `$EDITOR` (ADR 0046).
    Editor(String),
    /// `[gui] agent_emoji`: agents are marked with their emoji, not their
    /// colour (ADR 0064).
    AgentEmoji(bool),
    AgentClipboard(bool),
    /// `[gui] fold_finished`, `keep_failed`, `close_finished_panes`
    /// (ADR 0194).
    FoldFinished(bool),
    KeepFailed(bool),
    CloseFinishedPanes(bool),
}

impl Change {
    /// The `[gui]` key it writes.
    pub fn key(&self) -> &'static str {
        match self {
            Change::Theme(_) => "theme",
            Change::Blur(_) => "blur",
            Change::WindowOpacity(_) => "window_opacity",
            Change::FontFamily(_) => "font_family",
            Change::FontSize(_) => "font_size",
            Change::ReduceMotion(_) => "reduce_motion",
            Change::CursorBlink(_) => "cursor_blink",
            Change::ConfirmKill(_) => "confirm_kill",
            Change::Notifications(_) => "notifications",
            Change::OptionAsMeta(_) => "option_as_meta",
            Change::DefaultCommand(_) => "default_command",
            Change::DefaultDir(_) => "default_dir",
            Change::FocusMode(_) => "focus_mode",
            Change::Celebrate(_) => "celebrate",
            Change::Glass(_) => "glass",
            Change::Editor(_) => "editor",
            Change::AgentEmoji(_) => "agent_emoji",
            Change::AgentClipboard(_) => "agent_clipboard",
            Change::FoldFinished(_) => "fold_finished",
            Change::KeepFailed(_) => "keep_failed",
            Change::CloseFinishedPanes(_) => "close_finished_panes",
        }
    }
}

/// The `[gui]` keys a Settings row writes, each with a Reset to default
/// (#259). `connection` (the Connect sheet's) and `presets` are not here.
pub const RESETTABLE: [&str; 21] = [
    "theme",
    "blur",
    "window_opacity",
    "font_family",
    "font_size",
    "reduce_motion",
    "cursor_blink",
    "confirm_kill",
    "notifications",
    "option_as_meta",
    "default_command",
    "default_dir",
    "focus_mode",
    "celebrate",
    "glass",
    "editor",
    "agent_emoji",
    "agent_clipboard",
    "fold_finished",
    "keep_failed",
    "close_finished_panes",
];

/// The change that sets `key` back to its default (`GuiConfig::default()`);
/// none for a key no Settings row writes.
pub fn default_change(key: &str) -> Option<Change> {
    let d = GuiConfig::default();
    Some(match key {
        "theme" => Change::Theme(d.theme),
        "blur" => Change::Blur(d.blur),
        "window_opacity" => Change::WindowOpacity(d.window_opacity),
        "font_family" => Change::FontFamily(d.font_family),
        "font_size" => Change::FontSize(d.font_size),
        "reduce_motion" => Change::ReduceMotion(d.reduce_motion),
        "cursor_blink" => Change::CursorBlink(d.cursor_blink),
        "confirm_kill" => Change::ConfirmKill(d.confirm_kill),
        "notifications" => Change::Notifications(d.notifications),
        "option_as_meta" => Change::OptionAsMeta(d.option_as_meta),
        "default_command" => Change::DefaultCommand(d.default_command),
        "default_dir" => Change::DefaultDir(d.default_dir),
        "focus_mode" => Change::FocusMode(d.focus_mode),
        "celebrate" => Change::Celebrate(d.celebrate),
        "glass" => Change::Glass(d.glass),
        "editor" => Change::Editor(d.editor),
        "agent_emoji" => Change::AgentEmoji(d.agent_emoji),
        "agent_clipboard" => Change::AgentClipboard(d.agent_clipboard),
        "fold_finished" => Change::FoldFinished(d.fold_finished),
        "keep_failed" => Change::KeepFailed(d.keep_failed),
        "close_finished_panes" => Change::CloseFinishedPanes(d.close_finished_panes),
        _ => return None,
    })
}

/// `c`'s `key` is not its default: its row offers Reset to default.
pub fn differs_from_default(c: &GuiConfig, key: &str) -> bool {
    default_change(key).is_some_and(|change| change.apply(&mut c.clone()).is_some())
}

/// The system state the Settings window explains its disabled controls
/// by (#259): System Settings' Reduce Transparency and Reduce Motion, and
/// whether this macOS has liquid glass. Read from AppKit; set in tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemFlags {
    pub reduce_transparency: bool,
    pub glass_available: bool,
    pub reduce_motion: bool,
}

/// Why a control is off under Reduce Transparency.
pub const REDUCE_TRANSPARENCY_NOTE: &str = "Off while Reduce Transparency is on in System Settings";
/// Why Liquid glass is off before macOS 26.
pub const NO_GLASS_NOTE: &str = "Needs macOS 26; the blur is used instead";
/// Why Blur is off with glass behind the whole window.
pub const GLASS_BLUR_NOTE: &str = "Off with Liquid glass on the window: the glass blurs itself";
/// Window opacity's hint with glass behind the whole window (#270, #290,
/// ADR 0176).
pub const GLASS_OPACITY_HINT: &str =
    "Sets the glass tint; the terminal panes are as clear as the sidebar";

/// Why Liquid glass cannot be changed, if it cannot.
pub fn glass_off_reason(sys: SystemFlags) -> Option<&'static str> {
    if sys.reduce_transparency {
        Some(REDUCE_TRANSPARENCY_NOTE)
    } else if !sys.glass_available {
        Some(NO_GLASS_NOTE)
    } else {
        None
    }
}

/// Why Blur does nothing, if it does nothing: the window is opaque, or
/// glass covers it all (only gpui's blurred backdrop takes the radius).
pub fn blur_off_reason(c: &GuiConfig, sys: SystemFlags) -> Option<&'static str> {
    match Backdrop::resolve(c.glass, sys.glass_available, sys.reduce_transparency) {
        Backdrop::Opaque => Some(REDUCE_TRANSPARENCY_NOTE),
        b if !b.blurred() => Some(GLASS_BLUR_NOTE),
        _ => None,
    }
}

/// Why Window opacity does nothing, if it does nothing: only an opaque
/// window. Under glass it sets the panes' cards' alpha (ADR 0161).
pub fn opacity_off_reason(c: &GuiConfig, sys: SystemFlags) -> Option<&'static str> {
    match Backdrop::resolve(c.glass, sys.glass_available, sys.reduce_transparency) {
        Backdrop::Opaque => Some(REDUCE_TRANSPARENCY_NOTE),
        _ => None,
    }
}

/// Window opacity's hint: what it changes with the current backdrop.
pub fn opacity_hint(c: &GuiConfig, sys: SystemFlags) -> Option<&'static str> {
    match Backdrop::resolve(c.glass, sys.glass_available, sys.reduce_transparency) {
        Backdrop::GlassWindow => Some(GLASS_OPACITY_HINT),
        _ => None,
    }
}

/// Rounds to two decimals, so repeated steps do not drift.
fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

fn set<T: PartialEq>(slot: &mut T, value: T, key: &'static str) -> Option<&'static str> {
    if *slot == value {
        return None;
    }
    *slot = value;
    Some(key)
}

impl Change {
    /// Applies the change, clamped to the control's range and trimmed;
    /// returns its `[gui]` key if the config changed.
    pub fn apply(self, c: &mut GuiConfig) -> Option<&'static str> {
        match self {
            Change::Theme(v) => set(&mut c.theme, v, "theme"),
            Change::Blur(v) => set(&mut c.blur, v.round().clamp(BLUR_MIN, BLUR_MAX), "blur"),
            Change::WindowOpacity(v) => set(
                &mut c.window_opacity,
                round2(v).clamp(OPACITY_MIN, OPACITY_MAX),
                "window_opacity",
            ),
            Change::FontFamily(v) => {
                let v = v.trim();
                let v = if v.is_empty() { DEFAULT_FONT_FAMILY } else { v };
                set(&mut c.font_family, v.to_owned(), "font_family")
            }
            Change::FontSize(v) => set(
                &mut c.font_size,
                v.round().clamp(FONT_SIZE_MIN, FONT_SIZE_MAX),
                "font_size",
            ),
            Change::ReduceMotion(v) => set(&mut c.reduce_motion, v, "reduce_motion"),
            Change::CursorBlink(v) => set(&mut c.cursor_blink, v, "cursor_blink"),
            Change::ConfirmKill(v) => set(&mut c.confirm_kill, v, "confirm_kill"),
            Change::Notifications(v) => set(&mut c.notifications, v, "notifications"),
            Change::OptionAsMeta(v) => set(&mut c.option_as_meta, v, "option_as_meta"),
            Change::DefaultCommand(v) => set(&mut c.default_command, v, "default_command"),
            Change::DefaultDir(v) => set(&mut c.default_dir, v.trim().to_owned(), "default_dir"),
            Change::FocusMode(v) => set(&mut c.focus_mode, v, "focus_mode"),
            Change::Celebrate(v) => set(&mut c.celebrate, v, "celebrate"),
            Change::Glass(v) => set(&mut c.glass, v, "glass"),
            Change::Editor(v) => set(&mut c.editor, v.trim().to_owned(), "editor"),
            Change::AgentEmoji(v) => set(&mut c.agent_emoji, v, "agent_emoji"),
            Change::AgentClipboard(v) => set(&mut c.agent_clipboard, v, "agent_clipboard"),
            Change::FoldFinished(v) => set(&mut c.fold_finished, v, "fold_finished"),
            Change::KeepFailed(v) => set(&mut c.keep_failed, v, "keep_failed"),
            Change::CloseFinishedPanes(v) => {
                set(&mut c.close_finished_panes, v, "close_finished_panes")
            }
        }
    }
}

/// The value of a `[gui]` key the Settings window writes.
fn value_of(c: &GuiConfig, key: &str) -> Option<toml_edit::Value> {
    let float = |v: f32| -> toml_edit::Value {
        // Whole numbers are written as integers (`font_size = 14`).
        if v.fract() == 0.0 {
            toml_edit::Value::from(v as i64)
        } else {
            toml_edit::Value::from(f64::from(round2(v)))
        }
    };
    Some(match key {
        "theme" => c.theme.as_str().into(),
        "blur" => float(c.blur),
        "window_opacity" => float(c.window_opacity),
        "font_family" => c.font_family.as_str().into(),
        "font_size" => float(c.font_size),
        "reduce_motion" => c.reduce_motion.as_str().into(),
        "cursor_blink" => c.cursor_blink.as_str().into(),
        "confirm_kill" => c.confirm_kill.into(),
        "notifications" => c.notifications.into(),
        "option_as_meta" => c.option_as_meta.as_str().into(),
        "default_command" => c
            .default_command
            .iter()
            .map(String::as_str)
            .collect::<toml_edit::Array>()
            .into(),
        "default_dir" => c.default_dir.as_str().into(),
        "focus_mode" => c.focus_mode.into(),
        "celebrate" => c.celebrate.into(),
        "glass" => c.glass.as_str().into(),
        "editor" => c.editor.as_str().into(),
        "agent_emoji" => c.agent_emoji.into(),
        "agent_clipboard" => c.agent_clipboard.into(),
        "fold_finished" => c.fold_finished.into(),
        "keep_failed" => c.keep_failed.into(),
        "close_finished_panes" => c.close_finished_panes.into(),
        _ => return None,
    })
}

/// Writes `keys` of `c` to `[gui]`, keeping comments and every other key.
pub fn save_changes(state_dir: &Path, c: &GuiConfig, keys: &[&str]) -> io::Result<()> {
    let values = keys
        .iter()
        .filter_map(|k| Some((*k, value_of(c, k)?)))
        .collect();
    save_gui_values(state_dir, values)
}

/// The value a slider over `min..=max` stands for at `fraction` of its
/// track: snapped to `step` (counted from `min`) and kept in the range.
pub fn slider_value(fraction: f32, min: f32, max: f32, step: f32) -> f32 {
    let f = fraction.clamp(0.0, 1.0);
    let steps = ((max - min) * f / step).round();
    round2(min + steps * step).clamp(min, max)
}

/// Where `value` sits along a slider over `min..=max`, from 0 to 1.
pub fn slider_fraction(value: f32, min: f32, max: f32) -> f32 {
    if max <= min {
        return 0.0;
    }
    ((value - min) / (max - min)).clamp(0.0, 1.0)
}

/// The default command as typed: split with shell quoting rules.
pub fn parse_command_line(line: &str) -> Result<Vec<String>, String> {
    let words = shell_words::split(line).map_err(|e| format!("cannot parse the command: {e}"))?;
    if words.is_empty() {
        return Err("enter a command".into());
    }
    Ok(words)
}

/// A group of the Keys section, in the list's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyGroup {
    Agents,
    Panes,
    Tabs,
    Terminal,
    App,
}

impl KeyGroup {
    pub const ALL: [KeyGroup; 5] = [
        KeyGroup::Agents,
        KeyGroup::Panes,
        KeyGroup::Tabs,
        KeyGroup::Terminal,
        KeyGroup::App,
    ];

    pub fn title(self) -> &'static str {
        match self {
            KeyGroup::Agents => "Agents",
            KeyGroup::Panes => "Panes",
            KeyGroup::Tabs => "Tabs",
            KeyGroup::Terminal => "Terminal",
            KeyGroup::App => "App",
        }
    }
}

/// A keyboard shortcut, as listed in the Keys section. Its keys are not
/// here: they are read from the keymap when shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutRow {
    pub group: KeyGroup,
    /// The bound action's name (`fleet::SplitDown`).
    pub action: &'static str,
    pub what: &'static str,
}

impl ShortcutRow {
    /// Whether the Keys filter keeps this row: each word of `query` is in
    /// what it does, its group's title or `keys` (its glyphs), in any case.
    pub fn matches(&self, keys: &str, query: &str) -> bool {
        let text = format!("{} {} {keys}", self.what, self.group.title()).to_lowercase();
        query
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }
}

const fn row(group: KeyGroup, action: &'static str, what: &'static str) -> ShortcutRow {
    ShortcutRow {
        group,
        action,
        what,
    }
}

use KeyGroup::{Agents, App, Panes, Tabs, Terminal};

/// The app's shortcuts. `app::keymap` binds them; the Settings window's
/// tests check that every one listed here is bound, and that every
/// context-free, workspace and terminal binding is listed here.
pub const SHORTCUTS: &[ShortcutRow] = &[
    row(Agents, "fleet::NewAgent", "New agent"),
    row(Agents, "fleet::NewTerminal", "New terminal"),
    row(Agents, "fleet::RestartPane", "Restart the pane's agent"),
    row(Agents, "fleet::KillPane", "Kill the pane's agent"),
    row(
        Agents,
        "fleet::SaveOutput",
        "Save the pane's agent's output",
    ),
    row(
        Agents,
        "fleet::ShowChanges",
        "Show the pane's agent's changes",
    ),
    row(Agents, "fleet::SendToAgents", "Send to agents"),
    row(
        Agents,
        "fleet::SearchAllAgents",
        "Search every agent's output",
    ),
    row(Agents, "fleet::NextNeedsYou", "Next agent that needs you"),
    row(
        Agents,
        "fleet::AnswerChoice",
        "Answer the question with choice 1 to 6",
    ),
    row(Agents, "fleet::ReplyToQuestion", "Reply to the question"),
    row(Agents, "fleet::NextAgent", "Next agent"),
    row(Agents, "fleet::PreviousAgent", "Previous agent"),
    row(Agents, "fleet::FocusFilter", "Filter the sidebar"),
    row(Panes, "fleet::SplitRight", "Split right"),
    row(Panes, "fleet::SplitDown", "Split down"),
    row(
        Panes,
        "fleet::ClosePane",
        "Close pane (the agent keeps running)",
    ),
    row(Panes, "fleet::ReopenClosedPane", "Reopen the closed pane"),
    row(Panes, "fleet::ToggleMaximize", "Maximize or restore pane"),
    row(Panes, "fleet::FocusPane1", "Focus pane 1"),
    row(Panes, "fleet::FocusPane2", "Focus pane 2"),
    row(Panes, "fleet::FocusPane3", "Focus pane 3"),
    row(Panes, "fleet::FocusPane4", "Focus pane 4"),
    row(Panes, "fleet::FocusLeft", "Focus the pane to the left"),
    row(Panes, "fleet::FocusRight", "Focus the pane to the right"),
    row(Panes, "fleet::FocusUp", "Focus the pane above"),
    row(Panes, "fleet::FocusDown", "Focus the pane below"),
    row(Tabs, "fleet::NewTab", "New tab"),
    row(Tabs, "fleet::CloseTab", "Close tab"),
    row(Tabs, "fleet::NextTab", "Next tab"),
    row(Tabs, "fleet::PrevTab", "Previous tab"),
    row(Tabs, "fleet::SelectTab", "Show tab 1 to 9"),
    row(Terminal, "fleet::Copy", "Copy"),
    row(Terminal, "fleet::Paste", "Paste"),
    row(Terminal, "fleet::SelectAll", "Select all"),
    row(Terminal, "fleet::Find", "Find"),
    row(Terminal, "fleet::FindNext", "Find next"),
    row(
        Terminal,
        "fleet::FindPrevious",
        "Find previous (while finding)",
    ),
    row(Terminal, "fleet::ScrollPageUp", "Scroll up a page"),
    row(Terminal, "fleet::ScrollPageDown", "Scroll down a page"),
    row(Terminal, "fleet::ScrollToTop", "Scroll to the top"),
    row(Terminal, "fleet::ScrollToBottom", "Scroll to the bottom"),
    row(Terminal, "fleet::ClearScrollback", "Clear the scrollback"),
    row(App, "fleet::CommandPalette", "Command palette"),
    row(App, "fleet::SwitchProject", "Switch project"),
    row(App, "fleet::ToggleGraph", "Show or hide the graph"),
    row(
        App,
        "fleet::OpenAgentPanel",
        "Graph: open the agent's panel",
    ),
    row(App, "fleet::OpenInMainView", "Graph: open in the main view"),
    row(App, "fleet::ToggleChildren", "Graph: show or hide children"),
    row(App, "fleet::BackToGraph", "Graph: back from the panel"),
    row(App, "fleet::ZoomIn", "Bigger font (all panes, not saved)"),
    row(App, "fleet::ZoomOut", "Smaller font"),
    row(App, "fleet::ZoomReset", "Font size from Settings"),
    row(App, "fleet::OpenSettings", "Settings"),
    row(App, "fleet::ShowShortcuts", "Shortcut cheat sheet"),
    row(App, "fleet::Quit", "Quit (agents keep running)"),
];
