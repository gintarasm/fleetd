use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};

use super::layout::{Layout, SavedLayout};
use super::settings::Section;
use super::sidebar::GroupBy;
use super::tabs::{SavedTabs, Tabs};
use super::target::Target;

pub const MAX_RECENT_TARGETS: usize = 10;
pub const MAX_RECENT_DIRS: usize = 20;
pub const MAX_RECENT_COMMANDS: usize = 20;

/// `$HOME/.fleet`.
pub fn default_state_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".fleet")
}

/// GUI-owned state in `<state-dir>/gui-state.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuiState {
    /// Entries that do not parse are dropped.
    #[serde(deserialize_with = "lenient_targets")]
    pub recent_targets: Vec<Target>,
    /// Keyed by target string.
    pub recent_dirs: BTreeMap<String, Vec<String>>,
    /// Keyed by target string: the New agent sheet's commands, as typed
    /// (without the first prompt), most recent first (ADR 0084).
    pub recent_commands: BTreeMap<String, Vec<String>>,
    /// Keyed by target string. Entries that do not parse (old or unknown shape) are dropped.
    #[serde(deserialize_with = "lenient_layouts")]
    pub layouts: BTreeMap<String, SavedLayout>,
    /// Keyed by target string: the workspace tabs (ADR 0061). Where
    /// present it wins over `layouts`, which keeps the shown tab's layout
    /// for older builds. Entries that do not parse are dropped.
    #[serde(deserialize_with = "lenient_tabs")]
    pub tabs: BTreeMap<String, SavedTabs>,
    /// Keyed by target string: the titles of the sidebar groups shown
    /// collapsed (issue #40).
    pub collapsed_groups: BTreeMap<String, BTreeSet<String>>,
    /// What the sidebar groups by (ADR 0085), for every target. A value
    /// this build does not know reads as the default.
    #[serde(deserialize_with = "lenient_group_by")]
    pub sidebar_group_by: GroupBy,
    /// Target strings whose New agent sheet last spawned into a new
    /// worktree: its "New worktree" checkbox starts checked (ADR 0094).
    pub new_worktree: BTreeSet<String>,
    /// Keyed by target string, then project name: each project's own tabs
    /// (projects spec §4). `tabs` and `layouts` keep meaning the All view,
    /// so older builds still read them. Entries that do not parse are
    /// dropped.
    #[serde(deserialize_with = "lenient_project_tabs")]
    pub project_tabs: BTreeMap<String, BTreeMap<String, SavedTabs>>,
    /// Keyed by target string: the project shown (absent: All). Entries
    /// that do not parse are dropped.
    #[serde(deserialize_with = "lenient_names")]
    pub current_project: BTreeMap<String, String>,
    /// The Settings section shown last (ADR 0163): Settings opens on it.
    /// One this build does not know reads as none.
    #[serde(deserialize_with = "lenient_option")]
    pub settings_section: Option<Section>,
    /// The Settings window's frame when it last moved or was resized
    /// (ADR 0163). A malformed one reads as none.
    #[serde(deserialize_with = "lenient_option")]
    pub settings_frame: Option<SavedFrame>,
    /// Keyed by target string: the sidebar tree's parents the user opened
    /// or folded (ADR 0192), by agent id. Entries that do not parse are
    /// dropped.
    #[serde(deserialize_with = "lenient_tree_choices")]
    pub tree_disclosure: BTreeMap<String, TreeChoices>,
    /// Keyed by target string: failed or unreported agents the user
    /// dismissed, which fold like clean ones (ADR 0193).
    pub dismissed_finished: BTreeMap<String, BTreeSet<u64>>,
    /// Keyed by target string: the sidebar groups whose Finished list is
    /// open (ADR 0193).
    pub finished_open: BTreeMap<String, BTreeSet<String>>,
}

/// The sidebar tree's parents the user opened or folded, on one target
/// (ADR 0192). Ids that left the agent list are dropped at the next
/// change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TreeChoices {
    pub open: BTreeSet<u64>,
    pub closed: BTreeSet<u64>,
}

impl TreeChoices {
    /// As the tree reads them: id → open.
    pub fn to_map(&self) -> std::collections::HashMap<u64, bool> {
        self.open
            .iter()
            .map(|&id| (id, true))
            .chain(self.closed.iter().map(|&id| (id, false)))
            .collect()
    }

    /// From the tree's map, keeping only the ids `listed` accepts.
    pub fn from_map(
        map: &std::collections::HashMap<u64, bool>,
        listed: &dyn Fn(u64) -> bool,
    ) -> TreeChoices {
        let mut out = TreeChoices::default();
        for (&id, &open) in map.iter().filter(|(id, _)| listed(**id)) {
            if open {
                out.open.insert(id);
            } else {
                out.closed.insert(id);
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty() && self.closed.is_empty()
    }
}

fn lenient_tree_choices<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, TreeChoices>, D::Error> {
    let raw = BTreeMap::<String, toml::Value>::deserialize(d).unwrap_or_default();
    Ok(raw
        .into_iter()
        .filter_map(|(k, v)| v.try_into().ok().map(|c| (k, c)))
        .collect())
}

/// A window's frame in points: its top-left corner, relative to its
/// display's, and its size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedFrame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// The display's UUID; empty when unknown.
    #[serde(default)]
    pub display: String,
}

impl SavedFrame {
    /// The frame grown to at least `width` × `height` (a window's
    /// minimum size), its corner kept.
    pub fn at_least(self, width: f32, height: f32) -> SavedFrame {
        SavedFrame {
            width: self.width.max(width),
            height: self.height.max(height),
            ..self
        }
    }
}

fn lenient_option<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned>(
    d: D,
) -> Result<Option<T>, D::Error> {
    let raw = toml::Value::deserialize(d)?;
    Ok(raw.try_into().ok())
}

fn lenient_names<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, String>, D::Error> {
    let raw = BTreeMap::<String, toml::Value>::deserialize(d).unwrap_or_default();
    Ok(raw
        .into_iter()
        .filter_map(|(k, v)| match v {
            toml::Value::String(s) => Some((k, s)),
            _ => None,
        })
        .collect())
}

fn lenient_project_tabs<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, BTreeMap<String, SavedTabs>>, D::Error> {
    let raw = BTreeMap::<String, BTreeMap<String, toml::Value>>::deserialize(d).unwrap_or_default();
    Ok(raw
        .into_iter()
        .map(|(target, projects)| {
            let projects = projects
                .into_iter()
                .filter_map(|(k, v)| v.try_into().ok().map(|t| (k, t)))
                .collect();
            (target, projects)
        })
        .collect())
}

fn lenient_group_by<'de, D: Deserializer<'de>>(d: D) -> Result<GroupBy, D::Error> {
    let raw = toml::Value::deserialize(d)?;
    Ok(raw.try_into().unwrap_or_default())
}

fn lenient_targets<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Target>, D::Error> {
    let raw = Vec::<toml::Value>::deserialize(d)?;
    Ok(raw.into_iter().filter_map(|v| v.try_into().ok()).collect())
}

fn lenient_layouts<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, SavedLayout>, D::Error> {
    let raw = BTreeMap::<String, toml::Value>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .filter_map(|(k, v)| v.try_into().ok().map(|l| (k, l)))
        .collect())
}

fn lenient_tabs<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, SavedTabs>, D::Error> {
    let raw = BTreeMap::<String, toml::Value>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .filter_map(|(k, v)| v.try_into().ok().map(|t| (k, t)))
        .collect())
}

fn state_path(state_dir: &Path) -> PathBuf {
    state_dir.join("gui-state.toml")
}

impl GuiState {
    /// A missing or corrupt file gives the default; see
    /// [`GuiState::load_reporting`] for what happens to a bad file.
    pub fn load(state_dir: &Path) -> GuiState {
        Self::load_reporting(state_dir).0
    }

    /// Loads the saved state, with the error to show when the file could
    /// not be used (ADR 0154). A missing file is no error. A corrupt or
    /// unreadable one is moved aside to `gui-state.toml.bad-<unix>` first,
    /// so the next save does not overwrite it, and the defaults are used.
    pub fn load_reporting(state_dir: &Path) -> (GuiState, Option<String>) {
        let path = state_path(state_dir);
        let problem = match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str(&text) {
                Ok(state) => return (state, None),
                Err(e) => format!("it is corrupt ({})", e.message().trim()),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (GuiState::default(), None),
            Err(e) => format!("it cannot be read ({e})"),
        };
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let backup = state_dir.join(format!("gui-state.toml.bad-{unix}"));
        let message = match std::fs::rename(&path, &backup) {
            Ok(()) => format!(
                "Saved tabs and recents were reset: {} {problem}; it was kept as {}",
                path.display(),
                backup.display()
            ),
            Err(e) => format!(
                "Saved tabs and recents were reset: {} {problem}, and moving it aside failed ({e})",
                path.display()
            ),
        };
        eprintln!("fleet-gui: {message}");
        (GuiState::default(), Some(message))
    }

    /// `target`'s saved tabs; else one tab with its layout saved before
    /// tabs; else one empty pane.
    pub fn saved_tabs(&self, target: &Target) -> Tabs {
        let key = target.to_string();
        match (self.tabs.get(&key), self.layouts.get(&key)) {
            (Some(t), _) => Tabs::from_saved(t),
            (None, Some(l)) => Tabs::from_layout(Layout::from_saved(l)),
            (None, None) => Tabs::single(),
        }
    }

    /// Records `tabs` for `target`, and the shown tab's layout as the
    /// target's single layout (what older builds read).
    pub fn set_tabs(&mut self, target: &Target, tabs: &Tabs) {
        let key = target.to_string();
        self.layouts.insert(key.clone(), tabs.layout().to_saved());
        self.tabs.insert(key, tabs.to_saved());
    }

    /// Project `project`'s saved tabs on `target` (`None`: All, as
    /// [`GuiState::saved_tabs`]); `None` for a project never opened.
    pub fn saved_project_tabs(&self, target: &Target, project: Option<&str>) -> Option<Tabs> {
        match project {
            None => Some(self.saved_tabs(target)),
            Some(p) => self
                .project_tabs
                .get(&target.to_string())
                .and_then(|m| m.get(p))
                .map(Tabs::from_saved),
        }
    }

    /// Records `tabs` as project `project`'s on `target` (`None`: All,
    /// as [`GuiState::set_tabs`]).
    pub fn set_project_tabs(&mut self, target: &Target, project: Option<&str>, tabs: &Tabs) {
        match project {
            None => self.set_tabs(target, tabs),
            Some(p) => {
                self.project_tabs
                    .entry(target.to_string())
                    .or_default()
                    .insert(p.to_owned(), tabs.to_saved());
            }
        }
    }

    /// The lowest pane id no saved tabs of `target` use (All's and every
    /// project's): what new panes start from, so pane ids stay unique
    /// across projects.
    pub fn pane_floor(&self, target: &Target) -> u32 {
        let key = target.to_string();
        let all = self.saved_tabs(target).next_free();
        self.project_tabs
            .get(&key)
            .into_iter()
            .flat_map(|m| m.values())
            .flat_map(|t| t.tabs.iter())
            .map(|l| Layout::from_saved(l).next_id())
            .fold(all, u32::max)
    }

    /// Whether `target` has saved tabs for project `name`.
    pub fn has_project_tabs(&self, target: &Target, name: &str) -> bool {
        self.project_tabs
            .get(&target.to_string())
            .is_some_and(|m| m.contains_key(name))
    }

    /// Project `old` on `target` was renamed `new` (projects are a
    /// daemon's, so other targets keep theirs): its saved tabs and the
    /// shown project move. Saved tabs already under `new` are never
    /// overwritten: then nothing moves and `false` comes back.
    pub fn rename_project(&mut self, target: &Target, old: &str, new: &str) -> bool {
        if self.has_project_tabs(target, new) {
            return false;
        }
        let key = target.to_string();
        if let Some(m) = self.project_tabs.get_mut(&key)
            && let Some(t) = m.remove(old)
        {
            m.insert(new.to_owned(), t);
        }
        if let Some(p) = self.current_project.get_mut(&key)
            && p == old
        {
            *p = new.to_owned();
        }
        true
    }

    #[cfg(test)]
    fn current_project_for(&self, key: &str) -> Option<&str> {
        self.current_project.get(key).map(String::as_str)
    }

    /// The project shown on `target` (`None`: All).
    pub fn current_project(&self, target: &Target) -> Option<&str> {
        self.current_project
            .get(&target.to_string())
            .map(String::as_str)
    }

    pub fn set_current_project(&mut self, target: &Target, project: Option<&str>) {
        let key = target.to_string();
        match project {
            Some(p) => self.current_project.insert(key, p.to_owned()),
            None => self.current_project.remove(&key),
        };
    }

    /// Atomic (temp file + rename), mode 0600.
    pub fn save(&self, state_dir: &Path) -> io::Result<()> {
        let text = toml::to_string(self).map_err(io::Error::other)?;
        write_atomic(&state_path(state_dir), text.as_bytes(), 0o600)
    }
}

/// Moves `item` to the front, removing any earlier equal entry, and keeps at most `cap`.
pub fn push_recent<T: PartialEq>(list: &mut Vec<T>, item: T, cap: usize) {
    list.retain(|x| *x != item);
    list.insert(0, item);
    list.truncate(cap);
}

/// Writes `bytes` to a temp file next to `path` (created with `mode`), then renames it over `path`.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::core::layout::Layout;
    use crate::core::session::PaneId;

    #[test]
    fn state_roundtrip_is_0600_and_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = GuiState::default();
        s.recent_targets.push(Target::Ssh {
            dest: "me@box".into(),
        });
        s.recent_targets.push(Target::Local);
        s.recent_dirs
            .insert("local".into(), vec!["/a".into(), "/b".into()]);
        s.recent_commands
            .insert("local".into(), vec!["claude --continue".into()]);
        s.layouts.insert("local".into(), SavedLayout::default());
        s.collapsed_groups
            .insert("local".into(), ["fleetd".to_owned()].into());
        s.save(dir.path()).unwrap();
        assert_eq!(GuiState::load(dir.path()), s);
        let mode = std::fs::metadata(dir.path().join("gui-state.toml"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["gui-state.toml"]);
    }

    #[test]
    fn tree_choices_roundtrip_per_target_and_a_bad_entry_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let map: std::collections::HashMap<u64, bool> = [(3, true), (7, false), (9, true)].into();
        let choices = TreeChoices::from_map(&map, &|id| id != 9);
        assert_eq!(choices.open, [3].into());
        assert_eq!(choices.closed, [7].into());
        assert_eq!(choices.to_map(), [(3, true), (7, false)].into());
        let mut s = GuiState::default();
        s.tree_disclosure.insert("local".into(), choices);
        s.save(dir.path()).unwrap();
        assert_eq!(GuiState::load(dir.path()), s);
        std::fs::write(
            dir.path().join("gui-state.toml"),
            "[tree_disclosure.local]\nopen = [1]\n[tree_disclosure.other]\nopen = \"x\"\n",
        )
        .unwrap();
        let s = GuiState::load(dir.path());
        assert_eq!(s.tree_disclosure.len(), 1);
        assert_eq!(s.tree_disclosure["local"].open, [1].into());
    }

    #[test]
    fn state_without_collapsed_groups_loads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gui-state.toml"),
            "recent_targets = [\"local\"]\n",
        )
        .unwrap();
        let s = GuiState::load(dir.path());
        assert_eq!(s.recent_targets, [Target::Local]);
        assert!(s.collapsed_groups.is_empty());
        assert!(s.recent_commands.is_empty());
    }

    #[test]
    fn the_sidebar_grouping_roundtrips_and_an_unknown_one_is_the_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(GuiState::load(dir.path()).sidebar_group_by, GroupBy::Folder);
        let s = GuiState {
            sidebar_group_by: GroupBy::Repo,
            ..GuiState::default()
        };
        s.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join("gui-state.toml")).unwrap();
        assert!(text.contains("sidebar_group_by = \"repo\""), "{text}");
        assert_eq!(GuiState::load(dir.path()), s);
        std::fs::write(
            dir.path().join("gui-state.toml"),
            "sidebar_group_by = \"label\"\nrecent_dirs = { local = [\"/w\"] }\n",
        )
        .unwrap();
        let loaded = GuiState::load(dir.path());
        assert_eq!(loaded.sidebar_group_by, GroupBy::Folder);
        assert_eq!(loaded.recent_dirs["local"], ["/w"]);
    }

    /// Settings remembers its last section and frame (ADR 0163); an
    /// unknown section or a malformed frame reads as none.
    #[test]
    fn the_settings_section_and_frame_roundtrip_and_bad_ones_are_dropped() {
        use crate::core::settings::Section;
        let dir = tempfile::tempdir().unwrap();
        let loaded = GuiState::load(dir.path());
        assert_eq!(loaded.settings_section, None);
        assert_eq!(loaded.settings_frame, None);
        let s = GuiState {
            settings_section: Some(Section::Terminal),
            settings_frame: Some(SavedFrame {
                x: 10.0,
                y: 20.0,
                width: 800.0,
                height: 600.0,
                display: "D1".into(),
            }),
            ..GuiState::default()
        };
        s.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join("gui-state.toml")).unwrap();
        assert!(text.contains("settings_section = \"terminal\""), "{text}");
        assert_eq!(GuiState::load(dir.path()), s);
        std::fs::write(
            dir.path().join("gui-state.toml"),
            "settings_section = \"behaviour\"\nsettings_frame = 3\nrecent_dirs = { local = [\"/w\"] }\n",
        )
        .unwrap();
        let loaded = GuiState::load(dir.path());
        assert_eq!(loaded.settings_section, None);
        assert_eq!(loaded.settings_frame, None);
        assert_eq!(loaded.recent_dirs["local"], ["/w"]);
    }

    #[test]
    fn a_saved_frame_grows_to_the_minimum_size() {
        let f = SavedFrame {
            x: 5.0,
            y: 6.0,
            width: 300.0,
            height: 900.0,
            display: String::new(),
        };
        assert_eq!(
            f.at_least(680.0, 480.0),
            SavedFrame {
                x: 5.0,
                y: 6.0,
                width: 680.0,
                height: 900.0,
                display: String::new(),
            }
        );
    }

    #[test]
    fn corrupt_state_loads_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gui-state.toml"), "recent_targets = [[[").unwrap();
        assert_eq!(GuiState::load(dir.path()), GuiState::default());
    }

    /// Issue #241: a corrupt file is kept aside, not overwritten by the
    /// next save, and the caller is told where.
    #[test]
    fn corrupt_state_is_kept_as_a_backup_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gui-state.toml");
        std::fs::write(&path, "recent_targets = [[[").unwrap();
        let (state, error) = GuiState::load_reporting(dir.path());
        assert_eq!(state, GuiState::default());
        let error = error.expect("an error");
        assert!(!path.exists(), "moved aside");
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("gui-state.toml.bad-"))
            .collect();
        assert_eq!(backups.len(), 1, "{backups:?}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(&backups[0])).unwrap(),
            "recent_targets = [[["
        );
        assert!(error.contains(&backups[0]), "{error}");
        // Saving now leaves the backup alone.
        GuiState::default().save(dir.path()).unwrap();
        assert!(dir.path().join(&backups[0]).exists());
    }

    #[test]
    fn a_missing_or_good_state_reports_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            GuiState::load_reporting(dir.path()),
            (GuiState::default(), None)
        );
        let s = GuiState {
            sidebar_group_by: GroupBy::Folder,
            ..GuiState::default()
        };
        s.save(dir.path()).unwrap();
        assert_eq!(GuiState::load_reporting(dir.path()), (s, None));
    }

    /// An unreadable file (here: a directory in its place) is reported too.
    #[test]
    fn unreadable_state_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("gui-state.toml")).unwrap();
        let (state, error) = GuiState::load_reporting(dir.path());
        assert_eq!(state, GuiState::default());
        assert!(error.is_some());
    }

    #[test]
    fn unknown_layout_entry_is_dropped_rest_loads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gui-state.toml"),
            "recent_targets = [\"local\"]\n[layouts]\nlocal = \"old\"\n",
        )
        .unwrap();
        let s = GuiState::load(dir.path());
        assert_eq!(s.recent_targets, [Target::Local]);
        assert!(s.layouts.is_empty());
    }

    #[test]
    fn tabs_roundtrip_and_a_bad_entry_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = Tabs::single();
        tabs.new_tab();
        let mut s = GuiState::default();
        s.tabs.insert("local".into(), tabs.to_saved());
        s.save(dir.path()).unwrap();
        assert_eq!(GuiState::load(dir.path()), s);

        let text = std::fs::read_to_string(dir.path().join("gui-state.toml")).unwrap();
        std::fs::write(
            dir.path().join("gui-state.toml"),
            format!("{text}\n[tabs.\"me@box\"]\ntabs = 3\n"),
        )
        .unwrap();
        let back = GuiState::load(dir.path());
        assert_eq!(back.tabs.len(), 1);
        assert_eq!(back.tabs["local"], tabs.to_saved());
    }

    #[test]
    fn saved_tabs_win_over_an_older_single_layout() {
        let mut s = GuiState::default();
        let mut old = Layout::single();
        old.set_agent(PaneId(1), Some(4));
        s.layouts.insert("local".into(), old.to_saved());
        // Only the old layout: one tab with it.
        let t = s.saved_tabs(&Target::Local);
        assert_eq!((t.len(), t.layout().agent(PaneId(1))), (1, Some(4)));
        // Tabs saved too: they are used.
        let mut tabs = Tabs::single();
        tabs.new_tab();
        s.tabs.insert("local".into(), tabs.to_saved());
        assert_eq!(s.saved_tabs(&Target::Local), tabs);
        // Recording keeps the shown tab as the single layout.
        tabs.select(0);
        s.set_tabs(&Target::Local, &tabs);
        assert_eq!(s.layouts["local"], tabs.layout().to_saved());
        assert_eq!(s.tabs["local"], tabs.to_saved());
        // Nothing saved: one empty pane.
        let ssh = Target::Ssh { dest: "b".into() };
        assert_eq!(s.saved_tabs(&ssh), Tabs::single());
    }

    #[test]
    fn old_state_opens_as_all() {
        // A state file from before projects: its tabs are the All view.
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = Tabs::single();
        tabs.new_tab();
        let old = GuiState {
            tabs: [("local".to_owned(), tabs.to_saved())].into(),
            ..GuiState::default()
        };
        old.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join("gui-state.toml")).unwrap();
        let text: String = text
            .lines()
            .filter(|l| !l.contains("project"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.path().join("gui-state.toml"), text).unwrap();
        let s = GuiState::load(dir.path());
        assert_eq!(s.current_project(&Target::Local), None);
        assert_eq!(s.saved_project_tabs(&Target::Local, None), Some(tabs));
        assert_eq!(s.saved_project_tabs(&Target::Local, Some("rent")), None);
    }

    #[test]
    fn project_tabs_roundtrip_apart_from_all() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = GuiState::default();
        let all = Tabs::single();
        let mut rent = Tabs::single_at(PaneId(5));
        rent.new_tab();
        s.set_project_tabs(&Target::Local, None, &all);
        s.set_project_tabs(&Target::Local, Some("rent"), &rent);
        s.set_current_project(&Target::Local, Some("rent"));
        s.save(dir.path()).unwrap();
        let back = GuiState::load(dir.path());
        assert_eq!(back, s);
        assert_eq!(
            back.saved_project_tabs(&Target::Local, Some("rent")),
            Some(rent)
        );
        // All stays in `tabs`, where older builds read it.
        assert_eq!(back.tabs["local"], all.to_saved());
        assert_eq!(back.current_project(&Target::Local), Some("rent"));
        assert_eq!(back.pane_floor(&Target::Local), 7);
        s.set_current_project(&Target::Local, None);
        assert_eq!(s.current_project(&Target::Local), None);
    }

    #[test]
    fn a_bad_project_tabs_entry_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gui-state.toml"),
            "[project_tabs.local]\nrent = 3\n[project_tabs.local.web]\ntabs = []\n",
        )
        .unwrap();
        let s = GuiState::load(dir.path());
        assert!(!s.project_tabs["local"].contains_key("rent"));
        assert!(s.project_tabs["local"].contains_key("web"));
    }

    #[test]
    fn rename_moves_saved_tabs() {
        let mut s = GuiState::default();
        let t = Tabs::single_at(PaneId(3));
        s.set_project_tabs(&Target::Local, Some("old"), &t);
        s.set_current_project(&Target::Local, Some("old"));
        // Another target has a project of the same name: untouched.
        let ssh = Target::Ssh { dest: "box".into() };
        let theirs = Tabs::single_at(PaneId(9));
        s.set_project_tabs(&ssh, Some("old"), &theirs);
        s.set_current_project(&ssh, Some("old"));
        assert!(s.rename_project(&Target::Local, "old", "new"));
        assert_eq!(
            s.saved_project_tabs(&Target::Local, Some("new")),
            Some(t.clone())
        );
        assert_eq!(s.saved_project_tabs(&Target::Local, Some("old")), None);
        assert_eq!(s.current_project(&Target::Local), Some("new"));
        assert_eq!(
            s.saved_project_tabs(&ssh, Some("old")),
            Some(theirs.clone())
        );
        assert_eq!(s.current_project(&ssh), Some("old"));
        // Tabs already saved under the new name are kept, nothing moves.
        s.set_project_tabs(&ssh, Some("new"), &t);
        assert!(!s.rename_project(&ssh, "old", "new"));
        assert_eq!(s.saved_project_tabs(&ssh, Some("new")), Some(t));
        assert_eq!(s.saved_project_tabs(&ssh, Some("old")), Some(theirs));
        assert_eq!(s.current_project(&ssh), Some("old"));
    }

    #[test]
    fn a_bad_current_project_is_dropped_not_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gui-state.toml"),
            "recent_targets = [\"local\"]\n[current_project]\nlocal = 3\nbox = \"rent\"\n",
        )
        .unwrap();
        let s = GuiState::load(dir.path());
        assert_eq!(s.recent_targets, [Target::Local]);
        assert_eq!(s.current_project(&Target::Local), None);
        assert_eq!(s.current_project_for("box"), Some("rent"));
    }

    #[test]
    fn push_recent_moves_to_front_dedupes_and_caps() {
        let mut v = vec![1, 2, 3];
        push_recent(&mut v, 3, 3);
        assert_eq!(v, [3, 1, 2]);
        push_recent(&mut v, 9, 3);
        assert_eq!(v, [9, 3, 1]);
    }

    #[test]
    fn bad_recent_target_entry_is_dropped_rest_loads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gui-state.toml"),
            "recent_targets = [\"ftp://x\", \"local\", 5]\n[recent_dirs]\nlocal = [\"/a\"]\n",
        )
        .unwrap();
        let s = GuiState::load(dir.path());
        assert_eq!(s.recent_targets, [Target::Local]);
        assert_eq!(s.recent_dirs["local"], ["/a"]);
    }
}
