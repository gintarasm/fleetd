//! What a module declares it uses (ADR 0007's plugin capabilities, ADR
//! 0092): the host holds every module to it, built-ins too.

/// One capability, as a manifest writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Capability {
    /// `exec:<bin>`: run `bin` (exactly as `argv[0]`, looked up on the
    /// node's `PATH`); `exec:*` runs anything.
    Exec(String),
    /// `fs:read:<prefix>`: read files and list directories under an
    /// absolute path prefix; `fs:read:*` anywhere.
    FsRead(String),
    /// `spawn`: start agents (as the caller) and forget them.
    Spawn,
    /// `labels:<prefix>`: the label prefix the module owns (at most one).
    Labels(String),
    /// `storage:own`: the module's own key-value storage.
    StorageOwn,
    /// `stamp:<key>`: the spawn hook may add label `key` (exactly that
    /// key, not a prefix) to the user's spawns (ADR 0144).
    Stamp(String),
    /// `action:<module>.<action>`: call another module's action through
    /// `RunAction`; `<module>.*` any of that module's, `*` any.
    Action(String),
    /// `ui:pane`: open terminal panes (manifest-only `pane` actions).
    UiPane,
    /// `notify`: show the user a notification.
    Notify,
    /// `message`: write to the mailbox of an agent in the caller's scope
    /// (ADR 0183).
    Message,
    /// `net:<host>`: reach `host` (`*.example.com` and `host:port` too).
    /// Parsed and kept, but not granted until a slice implements network
    /// access (ADR 0181).
    Net(String),
}

/// The only label keys a spawn hook may stamp (ADR 0144): an allow-list,
/// extended only by an ADR. A key like `kind` (`kind=shell` makes an agent
/// a root shell, ADR 0071) must never be stampable.
pub const STAMP_KEYS: &[&str] = &["project"];

/// Whether `key` may be stamped: one of [`STAMP_KEYS`].
pub fn valid_stamp_key(key: &str) -> bool {
    STAMP_KEYS.contains(&key)
}

/// Whether `prefix` may be an owned label prefix: the node's rule
/// (`fleet_node::scope::check_owned_prefix`), checked here too so a bad
/// manifest fails when the registry is built.
pub fn valid_label_prefix(prefix: &str) -> bool {
    prefix.len() >= 2
        && prefix.len() <= 32
        && prefix.ends_with('.')
        && !prefix.starts_with('.')
        && !prefix.contains("..")
        && !prefix.starts_with("fleet.")
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Whether `name` is a module name or an action's short name:
/// `[a-z0-9-]+`, at most 64 bytes.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `pattern` is what `action:` takes: `<module>.<action>`,
/// `<module>.*` or `*`.
fn valid_action_pattern(pattern: &str) -> bool {
    pattern == "*"
        || pattern
            .split_once('.')
            .is_some_and(|(m, a)| valid_name(m) && (a == "*" || valid_name(a)))
}

/// Whether `host` is what `net:` takes: a host name (optionally
/// `*.`-prefixed) with an optional `:port`, no scheme or path.
fn valid_net_host(host: &str) -> bool {
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (host, None),
    };
    let name = name.strip_prefix("*.").unwrap_or(name);
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p > 0))
}

/// Whether `path` is absolute with no `.` or `..` components (so a prefix
/// check on it means what it says).
pub fn plain_absolute(path: &str) -> bool {
    path.starts_with('/') && !path.split('/').any(|c| c == ".." || c == ".")
}

/// As a manifest writes it: `Capability::parse(&c.to_string()) == Ok(c)`.
impl std::fmt::Display for Capability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Capability::Exec(b) => write!(f, "exec:{b}"),
            Capability::FsRead(p) => write!(f, "fs:read:{p}"),
            Capability::Spawn => f.write_str("spawn"),
            Capability::Labels(p) => write!(f, "labels:{p}"),
            Capability::StorageOwn => f.write_str("storage:own"),
            Capability::Stamp(k) => write!(f, "stamp:{k}"),
            Capability::Action(p) => write!(f, "action:{p}"),
            Capability::UiPane => f.write_str("ui:pane"),
            Capability::Notify => f.write_str("notify"),
            Capability::Message => f.write_str("message"),
            Capability::Net(h) => write!(f, "net:{h}"),
        }
    }
}

impl Capability {
    pub fn parse(s: &str) -> Result<Capability, String> {
        let bad = || Err(format!("unknown or malformed capability {s:?}"));
        // Printable ASCII only: a capability is shown for approval and
        // stored, so it may not hide a newline, a control or a bidi
        // character (ADR 0182).
        if !s.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return bad();
        }
        if s == "spawn" {
            return Ok(Capability::Spawn);
        }
        if s == "storage:own" {
            return Ok(Capability::StorageOwn);
        }
        if s == "ui:pane" {
            return Ok(Capability::UiPane);
        }
        if s == "notify" {
            return Ok(Capability::Notify);
        }
        if s == "message" {
            return Ok(Capability::Message);
        }
        if let Some(pattern) = s.strip_prefix("action:") {
            if !valid_action_pattern(pattern) {
                return bad();
            }
            return Ok(Capability::Action(pattern.into()));
        }
        if let Some(host) = s.strip_prefix("net:") {
            if !valid_net_host(host) {
                return bad();
            }
            return Ok(Capability::Net(host.into()));
        }
        if let Some(bin) = s.strip_prefix("exec:") {
            if bin.is_empty() || bin.contains('/') {
                return bad();
            }
            return Ok(Capability::Exec(bin.into()));
        }
        if let Some(prefix) = s.strip_prefix("fs:read:") {
            if prefix != "*" && !plain_absolute(prefix) {
                return bad();
            }
            return Ok(Capability::FsRead(prefix.into()));
        }
        if let Some(key) = s.strip_prefix("stamp:") {
            if !valid_stamp_key(key) {
                return bad();
            }
            return Ok(Capability::Stamp(key.into()));
        }
        if let Some(prefix) = s.strip_prefix("labels:") {
            if !valid_label_prefix(prefix) {
                return bad();
            }
            return Ok(Capability::Labels(prefix.into()));
        }
        bad()
    }
}

/// A module's declared capabilities.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    capabilities: Vec<Capability>,
}

impl Manifest {
    /// A manifest from capability strings; `Err` names the first bad one.
    pub fn parse(capabilities: &[&str]) -> Result<Manifest, String> {
        let capabilities = capabilities
            .iter()
            .map(|c| Capability::parse(c))
            .collect::<Result<Vec<_>, _>>()?;
        let prefixes = capabilities
            .iter()
            .filter(|c| matches!(c, Capability::Labels(_)))
            .count();
        if prefixes > 1 {
            return Err("a module owns at most one label prefix".into());
        }
        Ok(Manifest { capabilities })
    }

    pub fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }

    /// Whether `argv0` may be run.
    pub fn allows_exec(&self, argv0: &str) -> bool {
        !argv0.is_empty()
            && self
                .capabilities
                .iter()
                .any(|c| matches!(c, Capability::Exec(bin) if bin == "*" || bin == argv0))
    }

    /// Whether `path` may be read or listed.
    pub fn allows_read(&self, path: &str) -> bool {
        plain_absolute(path)
            && self.capabilities.iter().any(|c| match c {
                Capability::FsRead(p) if p == "*" => true,
                Capability::FsRead(p) => {
                    let p = p.trim_end_matches('/');
                    path == p
                        || path
                            .strip_prefix(p)
                            .is_some_and(|rest| rest.starts_with('/'))
                }
                _ => false,
            })
    }

    pub fn allows_spawn(&self) -> bool {
        self.capabilities.contains(&Capability::Spawn)
    }

    pub fn allows_storage(&self) -> bool {
        self.capabilities.contains(&Capability::StorageOwn)
    }

    /// Whether it may call action `name` (`<module>.<action>`).
    pub fn allows_action(&self, name: &str) -> bool {
        let Some((module, _)) = name.split_once('.') else {
            return false;
        };
        self.capabilities.iter().any(|c| match c {
            Capability::Action(p) if p == "*" => true,
            Capability::Action(p) => match p.strip_suffix(".*") {
                Some(m) => m == module,
                None => p == name,
            },
            _ => false,
        })
    }

    pub fn allows_pane(&self) -> bool {
        self.capabilities.contains(&Capability::UiPane)
    }

    pub fn allows_notify(&self) -> bool {
        self.capabilities.contains(&Capability::Notify)
    }

    pub fn allows_message(&self) -> bool {
        self.capabilities.contains(&Capability::Message)
    }

    /// The label prefix the module owns.
    pub fn owned_prefix(&self) -> Option<&str> {
        self.capabilities.iter().find_map(|c| match c {
            Capability::Labels(p) => Some(p.as_str()),
            _ => None,
        })
    }

    /// Whether the module may write label `key`.
    pub fn allows_label(&self, key: &str) -> bool {
        self.owned_prefix().is_some_and(|p| key.starts_with(p))
    }

    /// A manifest of `capabilities` as given, unchecked: for tests of the
    /// registry's own checks.
    #[cfg(test)]
    pub(crate) fn unchecked(capabilities: Vec<Capability>) -> Manifest {
        Manifest { capabilities }
    }

    /// The label keys its spawn hook may add (its `stamp:` capabilities).
    pub fn stamp_keys(&self) -> impl Iterator<Item = &str> {
        self.capabilities.iter().filter_map(|c| match c {
            Capability::Stamp(k) => Some(k.as_str()),
            _ => None,
        })
    }

    /// Whether its spawn hook may add label `key` (ADR 0144).
    pub fn allows_stamp(&self, key: &str) -> bool {
        self.stamp_keys().any(|k| k == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(caps: &[&str]) -> Manifest {
        Manifest::parse(caps).unwrap()
    }

    #[test]
    fn capabilities_are_printable_ascii() {
        for bad in [
            "fs:read:/tmp\nexec:*",
            "exec:x\rspawn",
            "exec:g\u{202e}h",
            "fs:read:/caf\u{e9}",
            "exec:a\tb",
        ] {
            assert!(Capability::parse(bad).is_err(), "{bad:?}");
        }
        assert!(Capability::parse("fs:read:/Users/A B").is_ok());
    }

    #[test]
    fn capabilities_print_as_written() {
        for s in [
            "exec:git",
            "exec:*",
            "fs:read:/home/x",
            "spawn",
            "labels:git.",
            "storage:own",
            "stamp:project",
            "action:k8s.*",
            "ui:pane",
            "notify",
            "message",
            "net:*.example.com:443",
        ] {
            assert_eq!(Capability::parse(s).unwrap().to_string(), s);
        }
    }

    #[test]
    fn capabilities_parse() {
        assert_eq!(
            Capability::parse("exec:git"),
            Ok(Capability::Exec("git".into()))
        );
        assert_eq!(
            Capability::parse("exec:*"),
            Ok(Capability::Exec("*".into()))
        );
        assert_eq!(
            Capability::parse("fs:read:/home/x"),
            Ok(Capability::FsRead("/home/x".into()))
        );
        assert_eq!(
            Capability::parse("fs:read:*"),
            Ok(Capability::FsRead("*".into()))
        );
        assert_eq!(Capability::parse("spawn"), Ok(Capability::Spawn));
        assert_eq!(
            Capability::parse("labels:git."),
            Ok(Capability::Labels("git.".into()))
        );
        assert_eq!(Capability::parse("storage:own"), Ok(Capability::StorageOwn));
        for bad in [
            "",
            "exec:",
            "exec:a/b",
            "fs:read:",
            "fs:read:rel",
            "fs:write:/x",
            "labels:git",
            "labels:fleet.",
            "labels:",
            "storage:all",
            "net",
        ] {
            assert!(Capability::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn module_capabilities_parse() {
        assert_eq!(Capability::parse("ui:pane"), Ok(Capability::UiPane));
        assert_eq!(Capability::parse("notify"), Ok(Capability::Notify));
        assert_eq!(
            Capability::parse("net:api.github.com"),
            Ok(Capability::Net("api.github.com".into()))
        );
        assert_eq!(
            Capability::parse("net:*.example.com"),
            Ok(Capability::Net("*.example.com".into()))
        );
        assert_eq!(
            Capability::parse("net:localhost:8080"),
            Ok(Capability::Net("localhost:8080".into()))
        );
        assert_eq!(
            Capability::parse("action:k8s.*"),
            Ok(Capability::Action("k8s.*".into()))
        );
        assert_eq!(
            Capability::parse("action:git-worktree.new-agent"),
            Ok(Capability::Action("git-worktree.new-agent".into()))
        );
        assert_eq!(
            Capability::parse("action:*"),
            Ok(Capability::Action("*".into()))
        );
        for bad in [
            "ui:",
            "ui:sidebar",
            "notify:x",
            "net:",
            "net:a/b",
            "net:http://x",
            "net:a b",
            "action:",
            "action:k8s",
            "action:k8s.",
            "action:.exec",
            "action:K8s.exec",
            "action:k8s.*.x",
            "action:k*.exec",
            "action:k8s.ex*",
            "net:..",
            "net:-",
            "net:a..b",
            "net:.a",
            "net:a.*.b",
            "net:*",
            "net:a:0",
            "net:a:x",
        ] {
            assert!(Capability::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn action_capabilities_match_names_and_wildcards() {
        let m = manifest(&["action:k8s.*", "action:git-worktree.new-agent"]);
        assert!(m.allows_action("k8s.exec"));
        assert!(m.allows_action("k8s.logs"));
        assert!(!m.allows_action("k8s"));
        assert!(!m.allows_action("k8sx.exec"), "the module, not a prefix");
        assert!(m.allows_action("git-worktree.new-agent"));
        assert!(!m.allows_action("git-worktree.prune"));
        assert!(manifest(&["action:*"]).allows_action("projects.ls"));
        assert!(!manifest(&[]).allows_action("k8s.exec"));
    }

    #[test]
    fn pane_notify_and_message_are_flags() {
        let m = manifest(&["ui:pane", "notify", "message"]);
        assert!(m.allows_pane() && m.allows_notify() && m.allows_message());
        let none = manifest(&["net:x.y"]);
        assert!(!none.allows_pane() && !none.allows_notify() && !none.allows_message());
        assert!(Capability::parse("message:x").is_err());
    }

    #[test]
    fn a_manifest_has_at_most_one_label_prefix() {
        assert!(Manifest::parse(&["labels:a.", "labels:b."]).is_err());
        assert_eq!(manifest(&["labels:git."]).owned_prefix(), Some("git."));
        assert_eq!(manifest(&["spawn"]).owned_prefix(), None);
    }

    #[test]
    fn exec_allows_the_named_program_only() {
        let m = manifest(&["exec:git"]);
        assert!(m.allows_exec("git"));
        assert!(!m.allows_exec("/usr/bin/git"), "a path is not the bin");
        assert!(!m.allows_exec("sh"));
        assert!(!m.allows_exec(""));
        assert!(manifest(&["exec:*"]).allows_exec("/bin/sh"));
        assert!(!manifest(&[]).allows_exec("git"));
    }

    #[test]
    fn reads_stay_under_the_prefix() {
        let m = manifest(&["fs:read:/home/u/repo"]);
        assert!(m.allows_read("/home/u/repo"));
        assert!(m.allows_read("/home/u/repo/src/a.rs"));
        assert!(!m.allows_read("/home/u/repository"), "component-wise");
        assert!(!m.allows_read("/home/u/repo/../secret"), "no ..");
        assert!(!m.allows_read("relative/path"));
        let any = manifest(&["fs:read:*"]);
        assert!(any.allows_read("/etc/hosts"));
        assert!(!any.allows_read("/a/../b"), "no .. even for *");
        assert!(!any.allows_read("rel"));
        assert!(!manifest(&[]).allows_read("/x"));
    }

    #[test]
    fn spawn_storage_and_labels_are_flags() {
        let m = manifest(&["spawn", "storage:own", "labels:git."]);
        assert!(m.allows_spawn() && m.allows_storage());
        assert!(m.allows_label("git.repo"));
        assert!(!m.allows_label("git"));
        assert!(!m.allows_label("project"));
        let none = manifest(&[]);
        assert!(!none.allows_spawn() && !none.allows_storage());
        assert!(!none.allows_label("git.repo"));
    }

    #[test]
    fn only_allow_listed_keys_are_stampable() {
        assert_eq!(
            Capability::parse("stamp:project"),
            Ok(Capability::Stamp("project".into()))
        );
        for bad in [
            "stamp:",
            "stamp:kind",
            "stamp:team",
            "stamp:fleet.parent",
            "stamp:fleet.role",
            "stamp:name",
            "stamp:projects",
            "stamp:project.",
            "stamp:Project",
            "stamp:git.repo",
        ] {
            assert!(Capability::parse(bad).is_err(), "{bad:?}");
        }
        let m = manifest(&["storage:own", "stamp:project"]);
        assert!(m.allows_stamp("project"));
        assert!(!m.allows_stamp("projects"), "a key, not a prefix");
        assert!(!m.allows_stamp("kind"));
        assert_eq!(m.stamp_keys().collect::<Vec<_>>(), ["project"]);
        assert!(!manifest(&["labels:project."]).allows_stamp("project"));
        assert!(!manifest(&[]).allows_stamp("project"));
    }
}
