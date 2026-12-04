use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::cursor_blink::BlinkChoice;
use super::glass::GlassChoice;
use super::roles::Preset;
use super::settings::{DEFAULT_BLUR, DEFAULT_OPACITY, MotionChoice, OptionAsMeta, ThemeChoice};
use super::state::write_atomic;
use super::target::Target;

/// The terminal font when the config names none: SF Mono, the macOS
/// terminal face. It is rarely installed for apps (only with Apple's
/// developer download), but every Mac carries its static faces inside
/// Terminal.app ([`SF_MONO_DIR`]); the GUI registers those with its own
/// text system (see [`sf_mono_files`]).
pub const DEFAULT_FONT_FAMILY: &str = "SF Mono";

/// Where Terminal.app keeps SF Mono (macOS 10.15 and later).
pub const SF_MONO_DIR: &str =
    "/System/Applications/Utilities/Terminal.app/Contents/Resources/Fonts";

/// The SF Mono faces a terminal draws with: regular, bold, italic, bold
/// italic.
pub const SF_MONO_FACES: [&str; 4] = [
    "SF-Mono-Regular.otf",
    "SF-Mono-Bold.otf",
    "SF-Mono-RegularItalic.otf",
    "SF-Mono-BoldItalic.otf",
];

/// The font files to register for the configured terminal family: SF
/// Mono's faces from `dir` when the family is SF Mono, else none (other
/// families come from the system as installed).
pub fn sf_mono_files(configured: &str, dir: &Path) -> Vec<PathBuf> {
    if configured.trim() != DEFAULT_FONT_FAMILY {
        return Vec::new();
    }
    SF_MONO_FACES.iter().map(|f| dir.join(f)).collect()
}
/// Used when the configured family (or SF Mono) is not installed.
pub const FALLBACK_FONT_FAMILY: &str = "Menlo";

/// The terminal font families to try, in order: the configured one, then
/// Menlo (always on macOS).
pub fn font_families(configured: &str) -> Vec<&str> {
    let configured = configured.trim();
    let mut out = Vec::with_capacity(2);
    if !configured.is_empty() {
        out.push(configured);
    }
    if configured != FALLBACK_FONT_FAMILY {
        out.push(FALLBACK_FONT_FAMILY);
    }
    out
}

/// `[gui]` table of `<state-dir>/config.toml`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct GuiConfig {
    pub connection: Option<Target>,
    pub default_command: Vec<String>,
    pub font_family: String,
    pub font_size: f32,
    pub option_as_meta: OptionAsMeta,
    /// Light, dark, or the system's appearance.
    pub theme: ThemeChoice,
    /// The window backdrop's blur radius, in points.
    pub blur: f32,
    /// The alpha of the window tint over the blurred desktop.
    pub window_opacity: f32,
    /// Overrides System Settings' Reduce Motion, or follows it.
    pub reduce_motion: MotionChoice,
    /// The terminal cursor blinks as the app asks, always or never
    /// (ADR 0096).
    pub cursor_blink: BlinkChoice,
    /// Kill asks first.
    pub confirm_kill: bool,
    /// macOS notifications when an agent needs you or ends while the
    /// window is not focused (ADR 0042). Off unless asked for.
    pub notifications: bool,
    /// The New agent sheet's directory; empty: the most recent one.
    pub default_dir: String,
    /// Focus mode: panes without focus are dimmed.
    pub focus_mode: bool,
    /// A soft sound and a small burst when an agent exits with code 0.
    pub celebrate: bool,
    /// Liquid glass behind the window or its chrome (macOS 26; ADR 0049).
    pub glass: GlassChoice,
    /// The command line that opens ⌘-clicked files (`zed`, `code -r`);
    /// blank means `$VISUAL`, then `$EDITOR` (ADR 0046).
    pub editor: String,
    /// Each agent's emoji (ADR 0064) in place of its colour swatch on the
    /// sidebar row and of the terminal icon in its pane header.
    pub agent_emoji: bool,
    /// `[[gui.presets]]`: the New agent sheet's, split chooser's and
    /// palette's one-click commands (ADR 0084). Unset: the agents found
    /// on `PATH`; an empty list: none.
    pub presets: Option<Vec<Preset>>,
    /// Agents may copy text to the clipboard with OSC 52; each copy shows
    /// a notice naming the agent (ADR 0168). Reading it is never allowed.
    pub agent_clipboard: bool,
    /// Finished agents fold out of the sidebar tree into its Finished list
    /// (ADR 0194).
    pub fold_finished: bool,
    /// A failed or unreported finish keeps its row, badged, until
    /// dismissed (ADR 0194).
    pub keep_failed: bool,
    /// Panes of cleanly finished agents close after a short grace
    /// (ADR 0194).
    pub close_finished_panes: bool,
}

impl GuiConfig {
    /// The settings that shape finished agents.
    pub fn finished_prefs(&self) -> super::finished::FinishedPrefs {
        super::finished::FinishedPrefs {
            fold: self.fold_finished,
            keep_failed: self.keep_failed,
        }
    }
}

impl Default for GuiConfig {
    fn default() -> Self {
        GuiConfig {
            connection: None,
            default_command: vec!["claude".to_owned()],
            font_family: DEFAULT_FONT_FAMILY.to_owned(),
            font_size: 13.0,
            option_as_meta: OptionAsMeta::Both,
            theme: ThemeChoice::System,
            blur: DEFAULT_BLUR,
            window_opacity: DEFAULT_OPACITY,
            reduce_motion: MotionChoice::System,
            cursor_blink: BlinkChoice::App,
            confirm_kill: true,
            notifications: false,
            default_dir: String::new(),
            focus_mode: false,
            celebrate: false,
            glass: GlassChoice::Off,
            editor: String::new(),
            agent_emoji: false,
            presets: None,
            agent_clipboard: true,
            fold_finished: true,
            keep_failed: true,
            close_finished_panes: true,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {}: {source}", path.display())]
    Read { path: PathBuf, source: io::Error },
    /// The toml error's own text carries the line and column.
    #[error("{}: {source}", path.display())]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

#[derive(Deserialize, Default)]
struct File {
    #[serde(default)]
    gui: GuiConfig,
}

fn config_path(state_dir: &Path) -> PathBuf {
    state_dir.join("config.toml")
}

/// Missing file or missing `[gui]` gives defaults; a malformed file is an error.
pub fn load_config(state_dir: &Path) -> Result<GuiConfig, ConfigError> {
    let path = config_path(state_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(GuiConfig::default()),
        Err(source) => return Err(ConfigError::Read { path, source }),
    };
    toml::from_str::<File>(&text)
        .map(|f| f.gui)
        .map_err(|source| ConfigError::Parse { path, source })
}

/// Sets `[gui] connection`, leaving comments and every other key as they were.
pub fn save_connection(state_dir: &Path, target: &Target) -> io::Result<()> {
    save_gui_values(
        state_dir,
        vec![("connection", toml_edit::Value::from(target.to_string()))],
    )
}

/// Sets `[gui] confirm_kill`, leaving comments and every other key as they
/// were.
pub fn save_confirm_kill(state_dir: &Path, confirm: bool) -> io::Result<()> {
    save_gui_values(
        state_dir,
        vec![("confirm_kill", toml_edit::Value::from(confirm))],
    )
}

/// Sets `[gui] notifications`, leaving comments and every other key as they were.
pub fn save_notifications(state_dir: &Path, on: bool) -> io::Result<()> {
    save_gui_values(
        state_dir,
        vec![("notifications", toml_edit::Value::from(on))],
    )
}

/// Sets these keys of `[gui]`, leaving comments and every other key as
/// they were; creates the file (and the table) when missing. The file's
/// mode is kept.
pub fn save_gui_values(state_dir: &Path, values: Vec<(&str, toml_edit::Value)>) -> io::Result<()> {
    let path = config_path(state_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: {e}", path.display()),
        )
    })?;
    if doc.get("gui").and_then(|i| i.as_table_like()).is_none() {
        doc["gui"] = toml_edit::table();
    }
    let gui = doc["gui"].as_table_like_mut().expect("gui is a table");
    for (key, value) in values {
        // Keep a trailing comment on a key that was already there.
        match gui.get_mut(key).and_then(|i| i.as_value_mut()) {
            Some(old) => {
                let decor = old.decor().clone();
                *old = value;
                *old.decor_mut() = decor;
            }
            None => {
                gui.insert(key, toml_edit::Item::Value(value));
            }
        }
    }
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&path).map_or(0o644, |m| m.permissions().mode() & 0o777);
    write_atomic(&path, doc.to_string().as_bytes(), mode)
}

/// Removes these keys from `[gui]` (Settings' Reset to default, #259),
/// leaving every other key and every comment: a comment over a removed
/// key moves to what follows it. A missing file or `[gui]` is left as is.
/// The file's mode is kept.
pub fn remove_gui_keys(state_dir: &Path, keys: &[&str]) -> io::Result<()> {
    let path = config_path(state_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: {e}", path.display()),
        )
    })?;
    let mut removed = false;
    let mut orphans = String::new();
    if let Some(gui) = doc.get_mut("gui").and_then(|i| i.as_table_like_mut()) {
        for key in keys {
            let order: Vec<String> = gui.iter().map(|(k, _)| k.to_owned()).collect();
            let Some(at) = order.iter().position(|k| k == key) else {
                continue;
            };
            let comment = gui
                .key(key)
                .and_then(|k| k.leaf_decor().prefix())
                .and_then(|p| p.as_str())
                .filter(|p| p.contains('#'))
                .map(str::to_owned);
            gui.remove(key);
            removed = true;
            let Some(comment) = comment else {
                continue;
            };
            match order.get(at + 1).and_then(|next| gui.key_mut(next)) {
                Some(mut next) => {
                    let decor = next.leaf_decor_mut();
                    let rest = decor
                        .prefix()
                        .and_then(|p| p.as_str())
                        .unwrap_or("")
                        .to_owned();
                    decor.set_prefix(format!("{comment}{rest}"));
                }
                None => orphans.push_str(comment.trim_start_matches(' ')),
            }
        }
    }
    if !removed {
        return Ok(());
    }
    if !orphans.is_empty() {
        // The last key's comment: before the table after `[gui]`, or at
        // the end of the file.
        let gui_at = doc
            .get("gui")
            .and_then(|i| i.as_table())
            .and_then(|t| t.position());
        let next = gui_at.and_then(|at| {
            doc.as_table()
                .iter()
                .filter_map(|(k, i)| Some((k.to_owned(), i.as_table()?.position()?)))
                .filter(|(_, p)| *p > at)
                .min_by_key(|(_, p)| *p)
                .map(|(k, _)| k)
        });
        match next.and_then(|k| doc.get_mut(&k)?.as_table_mut()) {
            Some(t) => {
                let rest = t
                    .decor()
                    .prefix()
                    .and_then(|p| p.as_str())
                    .unwrap_or("")
                    .to_owned();
                t.decor_mut().set_prefix(format!("{orphans}{rest}"));
            }
            None => {
                let rest = doc.trailing().as_str().unwrap_or("").to_owned();
                doc.set_trailing(format!("{orphans}{rest}"));
            }
        }
    }
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&path).map_or(0o644, |m| m.permissions().mode() & 0o777);
    write_atomic(&path, doc.to_string().as_bytes(), mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, text: &str) {
        std::fs::write(dir.join("config.toml"), text).unwrap();
    }

    #[test]
    fn sf_mono_is_registered_from_terminal_only_when_configured() {
        let dir = Path::new("/T");
        let files = sf_mono_files("SF Mono", dir);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0], Path::new("/T/SF-Mono-Regular.otf"));
        assert!(
            files
                .iter()
                .all(|f| f.extension().is_some_and(|e| e == "otf"))
        );
        assert!(sf_mono_files("Menlo", dir).is_empty());
        assert!(sf_mono_files("Iosevka", dir).is_empty());
    }

    #[test]
    fn font_falls_back_to_menlo() {
        assert_eq!(font_families("SF Mono"), ["SF Mono", "Menlo"]);
        assert_eq!(font_families("Iosevka"), ["Iosevka", "Menlo"]);
        assert_eq!(font_families("Menlo"), ["Menlo"]);
        assert_eq!(font_families("  "), ["Menlo"]);
    }

    #[test]
    fn missing_config_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let c = load_config(dir.path()).unwrap();
        assert_eq!(c.default_command, ["claude"]);
        assert_eq!(c.font_family, "SF Mono");
        assert_eq!(c.font_size, 13.0);
        assert_eq!(c.option_as_meta, OptionAsMeta::Both);
        assert!(!c.notifications);
        assert!(!c.agent_emoji);
        assert_eq!(c.connection, None);
        assert_eq!(c.editor, "");
    }

    #[test]
    fn config_reads_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[gui]\neditor = \"zed\"\n");
        assert_eq!(load_config(dir.path()).unwrap().editor, "zed");
    }

    #[test]
    fn presets_are_read_from_the_gui_table() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_config(dir.path()).unwrap().presets, None);
        write(
            dir.path(),
            "[gui]\nfont_size = 14\n[[gui.presets]]\nname = \"Claude (continue)\"\n\
             command = [\"claude\", \"--continue\"]\nlabels = { role = \"dev\" }\n",
        );
        let c = load_config(dir.path()).unwrap();
        let presets = c.presets.unwrap();
        assert_eq!(presets[0].name, "Claude (continue)");
        assert_eq!(presets[0].command, ["claude", "--continue"]);
        assert_eq!(presets[0].labels["role"], "dev");
        assert_eq!(c.font_size, 14.0);
        write(dir.path(), "[gui]\npresets = []\n");
        assert_eq!(load_config(dir.path()).unwrap().presets, Some(vec![]));
    }

    #[test]
    fn agent_clipboard_is_on_unless_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_config(dir.path()).unwrap().agent_clipboard);
        write(dir.path(), "[gui]\nagent_clipboard = false\n");
        assert!(!load_config(dir.path()).unwrap().agent_clipboard);
    }

    #[test]
    fn agent_emoji_is_read_from_the_gui_table() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[gui]\nagent_emoji = true\n");
        assert!(load_config(dir.path()).unwrap().agent_emoji);
    }

    #[test]
    fn config_reads_gui_table() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "[gui]\ndefault_command = [\"codex\", \"--yolo\"]\nconnection = \"ssh://me@box\"\n",
        );
        let c = load_config(dir.path()).unwrap();
        assert_eq!(c.default_command, ["codex", "--yolo"]);
        assert_eq!(
            c.connection,
            Some(Target::Ssh {
                dest: "me@box".into()
            })
        );
        assert_eq!(c.font_size, 13.0);
    }

    #[test]
    fn malformed_config_error_names_file() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[gui\nfont_size = 1\n");
        let e = load_config(dir.path()).unwrap_err().to_string();
        assert!(e.contains("config.toml"), "{e}");
        assert!(e.contains("line 1"), "{e}");
    }

    #[test]
    fn save_connection_preserves_comments_and_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "# mine\n[gui]\nfont_size = 15 # big\n[other]\nx = 1\n",
        );
        save_connection(dir.path(), &Target::Local).unwrap();
        let out = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(out.contains("# mine"), "{out}");
        assert!(out.contains("font_size = 15 # big"), "{out}");
        assert!(out.contains("[other]"), "{out}");
        assert!(out.contains("connection = \"local\""), "{out}");
        assert_eq!(
            load_config(dir.path()).unwrap().connection,
            Some(Target::Local)
        );
    }

    #[test]
    fn save_connection_preserves_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[gui]\nfont_size = 15\n");
        let path = dir.path().join("config.toml");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        save_connection(dir.path(), &Target::Local).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn save_connection_keeps_inline_gui_table_keys() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "gui = { font_size = 15 }\n");
        save_connection(dir.path(), &Target::Local).unwrap();
        let c = load_config(dir.path()).unwrap();
        assert_eq!(c.font_size, 15.0);
        assert_eq!(c.connection, Some(Target::Local));
    }

    #[test]
    fn save_notifications_round_trips_and_keeps_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[gui]\nfont_size = 15 # big\n");
        save_notifications(dir.path(), true).unwrap();
        let c = load_config(dir.path()).unwrap();
        assert!(c.notifications);
        assert_eq!(c.font_size, 15.0);
        save_notifications(dir.path(), false).unwrap();
        assert!(!load_config(dir.path()).unwrap().notifications);
        let out = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(out.contains("font_size = 15 # big"), "{out}");
    }

    #[test]
    fn removing_gui_keys_keeps_comments_and_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "# mine\n[gui]\n# big text\nfont_size = 15 # big\nblur = 20\n\
             # the end\ntheme = \"dark\"\n[other]\nx = 1 # keep\n",
        );
        remove_gui_keys(dir.path(), &["font_size", "theme", "editor"]).unwrap();
        let out = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(!out.contains("font_size"), "{out}");
        assert!(!out.contains("theme"), "{out}");
        assert!(out.contains("# mine"), "{out}");
        assert!(out.contains("# big text\nblur = 20"), "{out}");
        assert!(out.contains("# the end"), "{out}");
        assert!(out.contains("x = 1 # keep"), "{out}");
        let c = load_config(dir.path()).unwrap();
        assert_eq!(c.font_size, 13.0);
        assert_eq!(c.blur, 20.0);
    }

    #[test]
    fn removing_from_a_missing_file_or_inline_table() {
        let dir = tempfile::tempdir().unwrap();
        remove_gui_keys(dir.path(), &["font_size"]).unwrap();
        assert!(!dir.path().join("config.toml").exists());
        write(dir.path(), "gui = { font_size = 15, blur = 20 }\n");
        remove_gui_keys(dir.path(), &["font_size"]).unwrap();
        let c = load_config(dir.path()).unwrap();
        assert_eq!(c.font_size, 13.0);
        assert_eq!(c.blur, 20.0);
    }
}
