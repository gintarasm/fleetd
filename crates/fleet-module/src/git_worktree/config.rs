//! `[modules.git-worktree]` in `~/.fleet/config.toml` (ADR 0093), read
//! each time an action runs, with per-repository overrides in
//! `[modules.git-worktree.repos.<name>]`. The table was
//! `[workflows.git-worktree]` before ADR 0180; that key is still read, with
//! a deprecation note, for one milestone.

/// The settings for one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Where new worktrees go; `{repo}` is the repository's name, `~` the
    /// user's home, and a relative root is relative to the main checkout.
    pub root: String,
    /// A new branch is this + the slug, unless `branch` is given.
    pub branch_prefix: String,
    /// Fetch the base from its remote before branching (falls back to the
    /// local ref, with a note).
    pub fetch_base: bool,
    /// A deprecation note when the settings came from, or ignored, the old
    /// `[workflows.git-worktree]` table (ADR 0180).
    pub note: Option<String>,
}

/// The top-level key of the table before ADR 0180.
const OLD_TOP: &str = "workflows";

impl Default for Config {
    fn default() -> Self {
        Config {
            root: "~/.fleet/worktrees/{repo}".into(),
            branch_prefix: "fleet/".into(),
            fetch_base: true,
            note: None,
        }
    }
}

impl Config {
    /// The settings for repository `repo` from a config file's text (`None`:
    /// no file). `Err` names what is wrong.
    pub fn for_repo(text: Option<&str>, repo: &str) -> Result<Config, String> {
        let mut config = Config::default();
        let Some(text) = text else {
            return Ok(config);
        };
        let doc: toml::Table = text.parse().map_err(|e| format!("config.toml: {e}"))?;
        let table_in = |top: &str| doc.get(top).and_then(|t| t.get("git-worktree"));
        let (top, table) = match (table_in("modules"), table_in(OLD_TOP)) {
            (Some(t), old) => {
                config.note = old.map(|_| {
                    format!("config.toml: [{OLD_TOP}.git-worktree] is ignored (deprecated): [modules.git-worktree] is set")
                });
                ("modules", t)
            }
            (None, Some(t)) => {
                config.note = Some(format!(
                    "config.toml: [{OLD_TOP}.git-worktree] is deprecated: rename it [modules.git-worktree]"
                ));
                (OLD_TOP, t)
            }
            (None, None) => return Ok(config),
        };
        let at = format!("[{top}.git-worktree]");
        let table = table
            .as_table()
            .ok_or_else(|| format!("config.toml: {at} is not a table"))?;
        config.apply(table, &at, true)?;
        if let Some(own) = table.get("repos").and_then(|r| r.get(repo)) {
            let at = format!("[{top}.git-worktree.repos.{repo}]");
            let own = own
                .as_table()
                .ok_or_else(|| format!("config.toml: {at} is not a table"))?;
            config.apply(own, &at, false)?;
        }
        Ok(config)
    }

    /// `top`: the module's own table, which may hold `repos`.
    fn apply(&mut self, table: &toml::Table, at: &str, top: bool) -> Result<(), String> {
        for (key, value) in table {
            let wrong = |what: &str| format!("config.toml: {at} {key} must be {what}");
            match key.as_str() {
                "root" => {
                    let v = value.as_str().filter(|s| !s.is_empty());
                    self.root = v.ok_or_else(|| wrong("a non-empty string"))?.to_owned();
                }
                "branch_prefix" => {
                    let v = value.as_str().ok_or_else(|| wrong("a string"))?;
                    self.branch_prefix = v.to_owned();
                }
                "fetch_base" => {
                    self.fetch_base = value.as_bool().ok_or_else(|| wrong("true or false"))?;
                }
                // Per-repository tables, read by `for_repo`.
                "repos" if top => {}
                other => return Err(format!("config.toml: {at} has no setting {other:?}")),
            }
        }
        Ok(())
    }
}

/// The folder new worktrees of a repository go in: `root` with `{repo}` and
/// `~` filled in, relative to `main_checkout` when relative, without `.`
/// or `..`.
pub fn resolve_root(root: &str, repo: &str, main_checkout: &str, home: &str) -> String {
    let root = root.replace("{repo}", repo);
    let full = if root == "~" {
        home.to_owned()
    } else if let Some(rest) = root.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else if root.starts_with('/') {
        root
    } else {
        format!("{main_checkout}/{root}")
    };
    normalize(&full)
}

/// `path` with `.` and `..` resolved lexically (absolute in, absolute out).
pub fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    format!("/{}", parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_or_no_table_is_the_default() {
        assert_eq!(Config::for_repo(None, "r").unwrap(), Config::default());
        assert_eq!(
            Config::for_repo(Some("[node]\nmax_children = 3\n"), "r").unwrap(),
            Config::default()
        );
    }

    #[test]
    fn the_module_table_and_a_repos_table_override_in_order() {
        let text = r#"
[modules.git-worktree]
root = "../{repo}-wt"
fetch_base = false

[modules.git-worktree.repos.fleetd]
root = "~/Developer/fleetd-wt"
branch_prefix = ""
"#;
        let other = Config::for_repo(Some(text), "other").unwrap();
        assert_eq!(other.root, "../{repo}-wt");
        assert_eq!(other.branch_prefix, "fleet/");
        assert!(!other.fetch_base);
        let fleetd = Config::for_repo(Some(text), "fleetd").unwrap();
        assert_eq!(fleetd.root, "~/Developer/fleetd-wt");
        assert_eq!(fleetd.branch_prefix, "");
        assert!(!fleetd.fetch_base);
    }

    #[test]
    fn the_old_workflows_table_is_still_read_with_a_note() {
        let text = r#"
[workflows.git-worktree]
root = "../{repo}-wt"

[workflows.git-worktree.repos.fleetd]
branch_prefix = ""
"#;
        let c = Config::for_repo(Some(text), "fleetd").unwrap();
        assert_eq!(c.root, "../{repo}-wt");
        assert_eq!(c.branch_prefix, "");
        let note = c.note.expect("a deprecation note");
        assert!(note.contains("[workflows.git-worktree]"), "{note}");
        assert!(note.contains("[modules.git-worktree]"), "{note}");
        let e = Config::for_repo(
            Some(
                "[workflows.git-worktree]
roots = \"x\"\n",
            ),
            "r",
        )
        .unwrap_err();
        assert!(e.contains("[workflows.git-worktree]"), "{e}");
    }

    #[test]
    fn the_modules_table_wins_over_the_old_one() {
        let text = r#"
[modules.git-worktree]
root = "new"

[workflows.git-worktree]
root = "old"
"#;
        let c = Config::for_repo(Some(text), "r").unwrap();
        assert_eq!(c.root, "new");
        let note = c.note.expect("the old table is ignored, with a note");
        assert!(note.contains("ignored"), "{note}");
        assert_eq!(
            Config::for_repo(Some("[modules.git-worktree]\nroot = \"x\"\n"), "r")
                .unwrap()
                .note,
            None
        );
    }

    #[test]
    fn bad_values_are_errors() {
        let e = Config::for_repo(Some("[modules.git-worktree]\nfetch_base = \"yes\"\n"), "r")
            .unwrap_err();
        assert!(e.contains("fetch_base"), "{e}");
        let e = Config::for_repo(Some("[modules.git-worktree]\nroots = \"x\"\n"), "r").unwrap_err();
        assert!(e.contains("roots"), "{e}");
        assert!(Config::for_repo(Some("not toml ["), "r").is_err());
        let e = Config::for_repo(Some("[modules.git-worktree]\nroot = \"\"\n"), "r").unwrap_err();
        assert!(e.contains("root"), "{e}");
    }

    #[test]
    fn roots_resolve_home_repo_and_relative() {
        assert_eq!(
            resolve_root(
                "~/.fleet/worktrees/{repo}",
                "fleetd",
                "/src/fleetd",
                "/Users/u"
            ),
            "/Users/u/.fleet/worktrees/fleetd"
        );
        assert_eq!(
            resolve_root("../{repo}-wt", "fleetd", "/src/fleetd", "/Users/u"),
            "/src/fleetd-wt"
        );
        assert_eq!(resolve_root("/abs/x/", "r", "/m", "/h"), "/abs/x");
        assert_eq!(resolve_root("~", "r", "/m", "/h"), "/h");
    }

    #[test]
    fn normalize_is_lexical() {
        assert_eq!(normalize("/a/b/../c/./d/"), "/a/c/d");
        assert_eq!(normalize("/../a"), "/a");
        assert_eq!(normalize("/"), "/");
    }
}
