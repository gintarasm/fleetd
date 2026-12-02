//! The built-in modules (ADR 0180 §6): git-worktree and projects stay
//! native Rust in fleetd, but each declares itself in a `module.toml` of
//! the same schema as an installed module's (ADR 0181), compiled in. Its
//! capabilities and actions come from that manifest, and the registry, the
//! capability checks and the [`crate::Host`] treat it as any other module.
//! `fleet module ls` lists them as built-in; they cannot be removed,
//! disabled or replaced by an installed module of the same name.

use std::sync::LazyLock;

use crate::package::{Package, parse_builtin};

/// What `fleet module ls` shows as a built-in's source.
pub const SOURCE: &str = "built-in";

/// Parses a compiled-in manifest; a malformed one is a bug the tests
/// below catch before it ships.
fn parsed(text: &str) -> Package {
    match parse_builtin(text) {
        Ok(p) => p,
        Err(e) => panic!("a built-in module.toml is malformed: {e}"),
    }
}

pub(crate) static GIT_WORKTREE: LazyLock<Package> =
    LazyLock::new(|| parsed(include_str!("git_worktree/module.toml")));

pub(crate) static PROJECTS: LazyLock<Package> =
    LazyLock::new(|| parsed(include_str!("projects/module.toml")));

/// Every built-in's manifest, in the registry's order.
pub fn packages() -> [&'static Package; 2] {
    [&GIT_WORKTREE, &PROJECTS]
}

/// Built-in `name`'s manifest, if `name` is a built-in.
pub fn package(name: &str) -> Option<&'static Package> {
    packages().into_iter().find(|p| p.name == name)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::git_worktree::{GitWorktree, Settings};
    use crate::package::{Code, parse};
    use crate::projects::Projects;
    use crate::registry::{Module, Registry};

    fn modules() -> Vec<Arc<dyn Module>> {
        vec![
            Arc::new(GitWorktree::new(Arc::new(|| Settings {
                config: None,
                home: "/home/u".into(),
            }))),
            Arc::new(Projects::on_this_host()),
        ]
    }

    #[test]
    fn each_built_in_is_declared_by_its_compiled_in_manifest() {
        let modules = modules();
        assert_eq!(modules.len(), packages().len());
        for (module, package) in modules.iter().zip(packages()) {
            assert_eq!(module.id(), package.name);
            assert_eq!(package.core.code, Code::Native);
            assert_eq!(package.version, env!("CARGO_PKG_VERSION"));
            assert!(!package.description.is_empty(), "{}", package.name);
            assert_eq!(module.manifest().unwrap(), package.core.manifest);
            let declared: Vec<_> = package.core.actions.iter().map(|a| &a.spec).collect();
            assert_eq!(module.actions().iter().collect::<Vec<_>>(), declared);
            assert!(package.core.actions.iter().all(|a| a.run.is_none()));
            assert_eq!(module.settings(), package.core.settings);
        }
        assert!(Registry::new(modules).is_ok());
    }

    #[test]
    fn the_built_ins_keep_their_capabilities() {
        let caps = |p: &Package| {
            p.core
                .manifest
                .capabilities()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            caps(&GIT_WORKTREE),
            [
                "exec:git",
                "fs:read:*",
                "spawn",
                "labels:git.",
                "storage:own"
            ]
        );
        assert_eq!(caps(&PROJECTS), ["storage:own", "stamp:project"]);
    }

    /// What clients call (the GUI, `fleet wt`, `fleet action`): a change to
    /// a module.toml that changes these is an API change, not an edit.
    #[test]
    fn the_built_ins_keep_their_client_facing_actions() {
        use fleet_proto::ActionCallers::{User, UserAndAgents};
        let shape = |p: &Package| {
            p.core
                .actions
                .iter()
                .map(|a| {
                    let s = &a.spec;
                    let params: Vec<String> = s
                        .params
                        .iter()
                        .map(|p| {
                            let mut k = format!("{}:{:?}", p.key, p.kind());
                            if p.required {
                                k.push('!');
                            }
                            if p.user_only {
                                k.push_str("(user)");
                            }
                            k
                        })
                        .collect();
                    (
                        s.name.clone(),
                        s.callers(),
                        s.destructive,
                        s.target_param.clone(),
                        params.join(" "),
                    )
                })
                .collect::<Vec<_>>()
        };
        let row =
            |n: &str, c, d, t: &str, p: &str| (n.to_string(), c, d, t.to_string(), p.to_string());
        assert_eq!(
            shape(&GIT_WORKTREE),
            [
                row(
                    "git-worktree.new-agent",
                    UserAndAgents,
                    false,
                    "",
                    "slug:ParamString! command:ParamArgv! repo:ParamPath base:ParamString \
                     branch:ParamString name:ParamString labels:ParamLabels reuse:ParamBool \
                     shared:ParamBool"
                ),
                row(
                    "git-worktree.diff",
                    UserAndAgents,
                    false,
                    "agent",
                    "agent:ParamAgent path:ParamPath against:ParamChoice file:ParamString \
                     context:ParamInt"
                ),
                row(
                    "git-worktree.archive",
                    UserAndAgents,
                    true,
                    "agent",
                    "agent:ParamAgent path:ParamPath force:ParamBool(user) keep_branch:ParamBool"
                ),
                row(
                    "git-worktree.ls",
                    UserAndAgents,
                    false,
                    "",
                    "repo:ParamPath"
                ),
                row(
                    "git-worktree.prune",
                    User,
                    true,
                    "",
                    "repo:ParamPath dry_run:ParamBool"
                ),
            ]
        );
        assert_eq!(
            shape(&PROJECTS),
            [
                row("projects.ls", UserAndAgents, false, "", ""),
                row(
                    "projects.new",
                    User,
                    false,
                    "",
                    "name:ParamString! folders:ParamArgv! default_folder:ParamString"
                ),
                row(
                    "projects.edit",
                    User,
                    false,
                    "",
                    "name:ParamString! folders:ParamArgv default_folder:ParamString \
                     rename_to:ParamString"
                ),
                row("projects.delete", User, true, "", "name:ParamString!"),
            ]
        );
    }

    #[test]
    fn a_built_ins_manifest_does_not_install_as_a_package() {
        // Without the native code it names, an installed copy has nothing
        // to run its actions.
        let err = parse(include_str!("projects/module.toml"), &[]).unwrap_err();
        assert!(err.contains("has no run or pane"), "{err}");
    }

    #[test]
    fn a_built_in_takes_no_wasm_or_command() {
        let text = "schema = 1\nname = \"x\"\nversion = \"1\"\napi = \"fleet:module@1\"\n\
                    [core]\nwasm = \"core.wasm\"\n";
        let err = parse_builtin(text).unwrap_err();
        assert!(err.contains("native"), "{err}");
    }

    #[test]
    fn package_finds_built_ins_by_name_only() {
        assert_eq!(
            package("projects").map(|p| p.name.as_str()),
            Some("projects")
        );
        assert_eq!(
            package("git-worktree").map(|p| p.name.as_str()),
            Some("git-worktree")
        );
        assert!(package("gh").is_none());
    }
}
