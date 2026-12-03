use std::path::PathBuf;

use clap::Parser;
use fleet_gui::core::glass::GlassChoice;
use fleet_gui::core::settings::ThemeChoice;
use fleet_gui::core::snapshot;

/// Native client for fleetd.
#[derive(Parser, Debug)]
#[command(name = "fleet-gui", version)]
pub struct Cli {
    /// State directory (config.toml, gui-state.toml, sockets). Default: ~/.fleet
    #[arg(long, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
    /// Connect to `local` or `ssh://[user@]host` for this launch, overriding the saved connection.
    #[arg(long, value_name = "TARGET")]
    pub target: Option<fleet_gui::core::target::Target>,
    /// Write a PNG of the window once the agents are listed, then
    /// exit (no Screen Recording permission needed; ADR 0193). Use
    /// `scripts/gui-shot.sh`, which runs it against a throwaway fleetd.
    #[arg(long, value_name = "PNG")]
    pub snapshot: Option<PathBuf>,
    /// With --snapshot: `light`, `dark` or `system`, for this launch only.
    #[arg(long, value_name = "THEME", requires = "snapshot", value_parser = snapshot::parse_theme)]
    pub theme: Option<ThemeChoice>,
    /// With --snapshot: `off`, `window` or `chrome`, for this launch only.
    #[arg(long, value_name = "GLASS", requires = "snapshot", value_parser = snapshot::parse_glass)]
    pub glass: Option<GlassChoice>,
    /// With --snapshot: agent ids to show, the first in the focused pane,
    /// the rest in splits (comma-separated).
    #[arg(long, value_name = "IDS", requires = "snapshot", value_delimiter = ',')]
    pub open: Vec<u64>,
    /// With --snapshot: milliseconds the window draws before the shot.
    #[arg(long, value_name = "MS", requires = "snapshot")]
    pub settle_ms: Option<u64>,
}

#[cfg(target_os = "macos")]
impl Cli {
    fn shot(&self) -> Option<snapshot::Snapshot> {
        Some(snapshot::Snapshot {
            path: self.snapshot.clone()?,
            theme: self.theme,
            glass: self.glass,
            open: self.open.clone(),
            settle: self
                .settle_ms
                .map(std::time::Duration::from_millis)
                .unwrap_or(snapshot::DEFAULT_SETTLE),
        })
    }
}

#[cfg(target_os = "macos")]
fn main() {
    let cli = Cli::parse();
    let shot = cli.shot();
    let state_dir = cli
        .state_dir
        .unwrap_or_else(fleet_gui::core::state::default_state_dir);
    fleet_gui::app::run(state_dir, cli.target, shot);
}

#[cfg(not(target_os = "macos"))]
fn main() {
    let _ = Cli::parse();
    eprintln!("fleet-gui is macOS-only");
    std::process::exit(1);
}
