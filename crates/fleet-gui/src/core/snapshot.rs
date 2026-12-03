//! `fleet-gui --snapshot` (ADR 0193): one PNG of the app's own window,
//! taken unattended, for agents working on the GUI. This part is the
//! launch's settings; `app::snapshot` takes the shot.

use std::path::PathBuf;
use std::time::Duration;

use super::config::GuiConfig;
use super::glass::GlassChoice;
use super::settings::ThemeChoice;

/// What to show before the shot, and where it goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// The PNG to write.
    pub path: PathBuf,
    /// Overrides `[gui] theme` for this launch only (never saved).
    pub theme: Option<ThemeChoice>,
    /// Overrides `[gui] glass` for this launch only (never saved).
    pub glass: Option<GlassChoice>,
    /// Agents to show: the first in the focused pane, the rest in splits.
    pub open: Vec<u64>,
    /// How long the window draws, once the agents are listed (and shown),
    /// before the shot.
    pub settle: Duration,
}

/// The default [`Snapshot::settle`]: the panes' snapshots and the glass
/// views arrive within it.
pub const DEFAULT_SETTLE: Duration = Duration::from_millis(1500);

impl Snapshot {
    /// The launch's config: `config` with this shot's overrides.
    pub fn apply(&self, config: &mut GuiConfig) {
        if let Some(theme) = self.theme {
            config.theme = theme;
        }
        if let Some(glass) = self.glass {
            config.glass = glass;
        }
    }
}

/// `--theme`: `light`, `dark` or `system`.
pub fn parse_theme(s: &str) -> Result<ThemeChoice, String> {
    ThemeChoice::ALL
        .into_iter()
        .find(|t| t.title().eq_ignore_ascii_case(s.trim()))
        .ok_or_else(|| format!("not a theme: {s:?} (light, dark or system)"))
}

/// `--glass`: `off`, `window` or `chrome`, as `[gui] glass`.
pub fn parse_glass(s: &str) -> Result<GlassChoice, String> {
    GlassChoice::ALL
        .into_iter()
        .find(|g| g.as_str().eq_ignore_ascii_case(s.trim()))
        .ok_or_else(|| format!("not a glass setting: {s:?} (off, window or chrome)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot() -> Snapshot {
        Snapshot {
            path: PathBuf::from("/tmp/x.png"),
            theme: None,
            glass: None,
            open: Vec::new(),
            settle: DEFAULT_SETTLE,
        }
    }

    #[test]
    fn overrides_only_what_is_given() {
        let mut config = GuiConfig {
            theme: ThemeChoice::Light,
            glass: GlassChoice::Chrome,
            ..GuiConfig::default()
        };
        shot().apply(&mut config);
        assert_eq!(config.theme, ThemeChoice::Light);
        assert_eq!(config.glass, GlassChoice::Chrome);

        let s = Snapshot {
            theme: Some(ThemeChoice::Dark),
            glass: Some(GlassChoice::Window),
            ..shot()
        };
        s.apply(&mut config);
        assert_eq!(config.theme, ThemeChoice::Dark);
        assert_eq!(config.glass, GlassChoice::Window);
    }

    #[test]
    fn parses_theme_and_glass() {
        assert_eq!(parse_theme("dark"), Ok(ThemeChoice::Dark));
        assert_eq!(parse_theme("Light"), Ok(ThemeChoice::Light));
        assert_eq!(parse_theme("system"), Ok(ThemeChoice::System));
        assert!(parse_theme("dim").is_err());
        assert_eq!(parse_glass("window"), Ok(GlassChoice::Window));
        assert_eq!(parse_glass("chrome"), Ok(GlassChoice::Chrome));
        assert_eq!(parse_glass("off"), Ok(GlassChoice::Off));
        assert!(parse_glass("on").is_err());
    }
}
