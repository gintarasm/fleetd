//! Building a role spawn (ADR 0133, the M4b spec §3): from a resolved
//! role and what the spawn asks for to the program, args, cwd, env and
//! labels, plus the [`RoleStamp`] stored with the agent. Also the restart
//! side: the current definition with a snapshot's vars and prompt, or the
//! snapshot itself. Pure: the caller resolves the role and knows the live
//! names.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fleet_client::names;
use fleet_proto::{RoleManages, RoleSnapshot, RoleSource};

use super::{
    Manages, Role, Source, SpawnableBy, build_argv, check_given_vars, expand_name, substitute,
};

/// The `name` label (0052).
const NAME_LABEL: &str = "name";

/// What a role spawn asks for, beyond the role itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ask {
    pub vars: BTreeMap<String, String>,
    /// An explicit cwd; empty: the role's, else `from_dir`.
    pub cwd: String,
    /// The client's folder.
    pub from_dir: String,
    /// An explicit agent name; empty: the role's pattern, else 0052's.
    pub name: String,
    /// Extra labels on top of the role's (these win).
    pub labels: BTreeMap<String, String>,
    /// The task prompt.
    pub prompt: String,
    /// One of the role's `models` (ADR 0170); empty: its first.
    pub model: String,
}

/// The role an agent is started with, stored with its row (`agent_roles`).
#[derive(Clone, Debug, PartialEq)]
pub struct RoleStamp {
    /// The role's name: the `fleet.role` label.
    pub role: String,
    pub source: Source,
    pub manages: Manages,
    pub snapshot: RoleSnapshot,
}

impl RoleStamp {
    /// The stamp a stored snapshot describes; `None` if it names no
    /// source.
    pub fn from_snapshot(snapshot: RoleSnapshot) -> Option<RoleStamp> {
        let info = snapshot.role.as_ref()?;
        let spec = info.spec.as_ref()?;
        let source = Source::from_proto(RoleSource::try_from(info.source).ok()?)?;
        let manages = Manages::from_proto(RoleManages::try_from(spec.manages).ok()?);
        Some(RoleStamp {
            role: spec.name.clone(),
            source,
            manages,
            snapshot,
        })
    }

    /// The snapshot's `spawnable_by`.
    pub fn spawnable_by(&self) -> SpawnableBy {
        let list = self
            .snapshot
            .role
            .as_ref()
            .and_then(|r| r.spec.as_ref())
            .map(|s| s.spawnable_by.clone())
            .unwrap_or_default();
        spawnable_from_list(&list)
    }

    /// The module that shipped the snapshot's role.
    pub fn module(&self) -> Option<String> {
        let info = self.snapshot.role.as_ref()?;
        (!info.module.is_empty()).then(|| info.module.clone())
    }

    /// The snapshot's `env`.
    pub fn env(&self) -> BTreeMap<String, String> {
        self.snapshot
            .role
            .as_ref()
            .and_then(|r| r.spec.as_ref())
            .map(|s| s.env.clone().into_iter().collect())
            .unwrap_or_default()
    }
}

/// `spawnable_by` as the proto has it (`["any"]` for any). An empty list
/// is read as user-only: a snapshot never has one, and failing closed is
/// the safe reading.
pub fn spawnable_from_list(list: &[String]) -> SpawnableBy {
    match list {
        [any] if any == "any" => SpawnableBy::Any,
        [] => SpawnableBy::Only(vec!["user".into()]),
        l => SpawnableBy::Only(l.to_vec()),
    }
}

/// A role spawn, built.
#[derive(Clone, Debug, PartialEq)]
pub struct Built {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    /// The role's labels, the asked ones over them, and `name`.
    pub labels: BTreeMap<String, String>,
    /// The role says `worktree = true`.
    pub worktree: bool,
    pub stamp: RoleStamp,
}

/// Builds the spawn of `role` (resolved, usable) for `ask`: vars checked
/// and substituted, the cwd and name picked, the argv with the
/// instructions passed the program's way. `home` expands `~`; `live` are
/// the running agents' names, for `{n}` and the default name.
pub fn build(
    role: &Role,
    ask: &Ask,
    home: &Path,
    live: &[&str],
    now_unix_ms: i64,
) -> Result<Built, String> {
    if let Some(e) = &role.error {
        return Err(format!("role {}: {e}", role.name));
    }
    let spec = &role.spec;
    check_given_vars(&role.name, &spec.vars, &ask.vars)?;
    if ask.labels.contains_key(NAME_LABEL) {
        return Err("give the agent's name as its name, not as a label".into());
    }
    let instructions = role
        .instructions
        .as_deref()
        .map(|t| substitute(t, &ask.vars));
    let model = pick_model(role, &ask.model)?;
    let argv = build_argv(
        &spec.program,
        model.as_deref(),
        instructions.as_deref(),
        &ask.prompt,
    )?;
    let (program, args) = argv
        .split_first()
        .map(|(p, a)| (p.clone(), a.to_vec()))
        .ok_or_else(|| format!("role {} has no program", role.name))?;
    let cwd = pick_cwd(role, ask, home)?;
    let name = if !ask.name.is_empty() {
        names::check_name(&ask.name)?
    } else if let Some(pattern) = &spec.name_pattern {
        let name = expand_name(pattern, &ask.vars, |n| live.contains(&n));
        names::check_name(&name)
            .map_err(|e| format!("role {}'s name pattern gives {name:?}: {e}", role.name))?
    } else {
        // The role's own args and the prompt, not the instructions: the
        // task word comes from the task.
        let mut words = spec.program[1..].to_vec();
        if !ask.prompt.trim().is_empty() {
            words.push(ask.prompt.trim().to_owned());
        }
        names::default_name(&program, &words, &cwd, live)
    };
    let mut labels = spec.labels.clone();
    labels.extend(ask.labels.clone());
    labels.insert(NAME_LABEL.into(), name);
    let snapshot = RoleSnapshot {
        role: Some(role.to_proto()),
        instructions: instructions.unwrap_or_default(),
        vars: ask.vars.clone().into_iter().collect(),
        prompt: ask.prompt.clone(),
        extra_labels: ask.labels.clone().into_iter().collect(),
        explicit_cwd: ask.cwd.clone(),
        spawned_unix_ms: now_unix_ms,
        model: model.unwrap_or_default(),
    };
    Ok(Built {
        program,
        args,
        cwd,
        env: spec.env.clone(),
        labels,
        worktree: spec.worktree,
        stamp: RoleStamp {
            role: role.name.clone(),
            source: role.source,
            manages: spec.manages,
            snapshot,
        },
    })
}

/// The model of a role spawn (ADR 0170): the asked one, which the role
/// must list, else the role's first; `None` for a role without `models`,
/// which takes none.
fn pick_model(role: &Role, asked: &str) -> Result<Option<String>, String> {
    let models = &role.spec.models;
    if asked.is_empty() {
        return Ok(models.first().cloned());
    }
    if models.iter().any(|m| m == asked) {
        return Ok(Some(asked.to_owned()));
    }
    Err(format!(
        "role {} {}",
        role.name,
        if models.is_empty() {
            "takes no model (it lists no models)".to_owned()
        } else {
            format!(
                "has no model {} (its models: {})",
                shown_model(asked),
                models.join(", ")
            )
        }
    ))
}

/// An asked model in an error: quoted (escaped) and cut to
/// [`super::MAX_MODEL_BYTES`].
fn shown_model(m: &str) -> String {
    let max = super::MAX_MODEL_BYTES;
    if m.len() <= max {
        return format!("{m:?}");
    }
    let mut end = max;
    while !m.is_char_boundary(end) {
        end -= 1;
    }
    format!("{:?}…", &m[..end])
}

/// The cwd of a role spawn: the asked one, else the role's (`~`
/// expanded, a project role's relative one under its checkout), else the
/// client's folder.
fn pick_cwd(role: &Role, ask: &Ask, home: &Path) -> Result<String, String> {
    let absolute = |dir: &str, what: &str| {
        if Path::new(dir).is_absolute() {
            Ok(dir.to_owned())
        } else {
            Err(format!("{what} {dir:?} is not an absolute path"))
        }
    };
    if !ask.cwd.is_empty() {
        return absolute(&ask.cwd, "cwd");
    }
    if let Some(cwd) = role.spec.cwd.as_deref().filter(|c| !c.is_empty()) {
        let path = if cwd == "~" {
            home.to_path_buf()
        } else if let Some(rest) = cwd.strip_prefix("~/") {
            home.join(rest)
        } else if Path::new(cwd).is_absolute() {
            PathBuf::from(cwd)
        } else {
            let checkout = (role.source == Source::Project)
                .then(|| role.dir().and_then(Path::parent).and_then(Path::parent))
                .flatten()
                .ok_or_else(|| format!("role {}: cwd {cwd:?} is not absolute", role.name))?;
            checkout.join(cwd)
        };
        return Ok(path.to_string_lossy().into_owned());
    }
    if ask.from_dir.is_empty() {
        return Err(format!(
            "role {} names no folder: give a cwd to start it in",
            role.name
        ));
    }
    absolute(&ask.from_dir, "the client's folder")
}

/// A restart of a role agent from its role's current definition (the M4b
/// spec §3, "Restart").
#[derive(Clone, Debug, PartialEq)]
pub struct Rebuilt {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The role's current labels: added for keys the agent lacks.
    pub role_labels: BTreeMap<String, String>,
    pub stamp: RoleStamp,
    /// What the restart changed that the user should hear about (a model
    /// the role no longer lists, ADR 0170): `Restarted.note`.
    pub note: Option<String>,
}

/// `role` (resolved again, by name) with `snapshot`'s vars and prompt.
/// `Err` is why the snapshot is used instead: the role fails to load, or
/// the snapshot's vars do not fit it (a var it lacks, or one the role no
/// longer has).
pub fn rebuild(role: &Role, snapshot: &RoleSnapshot, now_unix_ms: i64) -> Result<Rebuilt, String> {
    if let Some(e) = &role.error {
        return Err(format!("role {:?} fails to load ({e})", role.name));
    }
    let vars: BTreeMap<String, String> = snapshot.vars.clone().into_iter().collect();
    check_given_vars(&role.name, &role.spec.vars, &vars)
        .map_err(|e| format!("role {:?} changed its vars ({e})", role.name))?;
    if let Some(old) = RoleStamp::from_snapshot(snapshot.clone()) {
        // The name now resolves to the other side (a user role deleted and
        // a repository's of that name in its place, or the reverse): not
        // the role the agent was started from.
        if old.source.is_user_side() != role.source.is_user_side() {
            return Err(format!(
                "role {:?} now comes from {} (it was started from {})",
                role.name,
                side(role.source),
                side(old.source)
            ));
        }
        // Nor does a restart move an agent onto a module's program, or
        // from a module's to a built-in (ADR 0186).
        if !may_follow(&old, role) {
            return Err(format!(
                "role {:?} now comes from {} (it was started from {})",
                role.name,
                origin(role.source, &role.module),
                origin(old.source, &old.module())
            ));
        }
        // A restart never widens an agent's reach.
        if role.spec.manages.breadth() > old.manages.breadth() {
            return Err(format!(
                "role {:?} now manages {} (it was started with {})",
                role.name,
                reach_words(role.spec.manages),
                reach_words(old.manages)
            ));
        }
    }
    // The agent keeps its model (ADR 0170); one started without a model
    // gets the role's default, as a spawn now would.
    let models = &role.spec.models;
    let mut note = None;
    let model = if snapshot.model.is_empty() {
        models.first().cloned()
    } else if models.contains(&snapshot.model) {
        Some(snapshot.model.clone())
    } else if let Some(default) = models.first() {
        // The user's decision (ADR 0170): the role's current default,
        // said in the note.
        note = Some(format!(
            "{} is no longer in role {:?}'s models; restarted on {default}",
            snapshot.model, role.name
        ));
        Some(default.clone())
    } else {
        // No models at all: no default to use, so the snapshot.
        return Err(format!(
            "role {:?} no longer offers model {} ({})",
            role.name,
            snapshot.model,
            if models.is_empty() {
                "it lists no models".to_owned()
            } else {
                format!("its models: {}", models.join(", "))
            }
        ));
    };
    let instructions = role.instructions.as_deref().map(|t| substitute(t, &vars));
    let argv = build_argv(
        &role.spec.program,
        model.as_deref(),
        instructions.as_deref(),
        &snapshot.prompt,
    )
    .map_err(|e| format!("role {:?}: {e}", role.name))?;
    let (program, args) = argv
        .split_first()
        .map(|(p, a)| (p.clone(), a.to_vec()))
        .ok_or_else(|| format!("role {:?} has no program", role.name))?;
    Ok(Rebuilt {
        program,
        args,
        env: role.spec.env.clone(),
        role_labels: role.spec.labels.clone(),
        stamp: RoleStamp {
            role: role.name.clone(),
            source: role.source,
            manages: role.spec.manages,
            snapshot: RoleSnapshot {
                role: Some(role.to_proto()),
                instructions: instructions.unwrap_or_default(),
                spawned_unix_ms: now_unix_ms,
                model: model.unwrap_or_default(),
                ..snapshot.clone()
            },
        },
        note,
    })
}

/// What a `manages` value reaches, for notes.
fn reach_words(m: Manages) -> &'static str {
    match m {
        Manages::Descendants => "descendants",
        Manages::Project => "its project",
        Manages::Fleet => "the fleet",
    }
}

/// Whether an agent of `old` may be restarted on `new`, where a module is
/// involved: into a module's role only from the same module's, and from a
/// module's only to that or to the user's own (a user role or preset).
fn may_follow(old: &RoleStamp, new: &Role) -> bool {
    match (old.source, new.source) {
        (Source::Module, Source::Module) => old.module() == new.module,
        (Source::Module, to) => matches!(to, Source::User | Source::Preset),
        (_, to) => to != Source::Module,
    }
}

/// `module k8s`, or the source's name, for notes.
fn origin(source: Source, module: &Option<String>) -> String {
    match module {
        Some(m) => format!("module {m}"),
        None => source.as_str().to_owned(),
    }
}

/// "the user's side" or "a repository", for notes.
fn side(source: Source) -> &'static str {
    if source.is_user_side() {
        "the user's side"
    } else {
        "a repository"
    }
}

/// Narrows `stamp` (and its snapshot) to `manages = "descendants"`;
/// returns what it managed before.
pub fn narrow_to_descendants(stamp: &mut RoleStamp) -> Manages {
    let was = stamp.manages;
    stamp.manages = Manages::Descendants;
    if let Some(spec) = stamp.snapshot.role.as_mut().and_then(|i| i.spec.as_mut()) {
        spec.manages = RoleManages::Descendants as i32;
    }
    was
}

/// The stamp a restart from the snapshot uses, and what to add to its
/// note. A snapshot that manages the fleet or its project keeps it only if
/// the role, when it still exists, still grants at least that from the
/// user's side: an edit that takes `manages` away (and breaks the file, or
/// adds a var) must not leave the agent with it. A module's role keeps it
/// only while the role still exists and may follow it (ADR 0186): disabling
/// the module takes the reach away.
pub fn fallback_stamp(mut old: RoleStamp, current: Option<&Role>) -> (RoleStamp, Option<String>) {
    let kept = old.manages;
    let grants = |r: &Role| {
        r.error.is_none()
            && may_follow(&old, r)
            && r.source.is_user_side()
            && (r.spec.manages == kept || r.spec.manages == Manages::Fleet)
    };
    let lost = match current {
        Some(r) => !grants(r),
        None => old.source == Source::Module,
    };
    if kept == Manages::Descendants || !lost {
        return (old, None);
    }
    narrow_to_descendants(&mut old);
    let note = format!(
        "without manages = \"{}\", which the role no longer grants",
        kept.as_str()
    );
    (old, Some(note))
}

/// Whether `role`, resolved now, would build what `snapshot` was built
/// from: the same definition and instructions text.
pub fn changed_since(role: Option<&Role>, snapshot: &RoleSnapshot) -> bool {
    let Some(role) = role else {
        return true;
    };
    let vars: BTreeMap<String, String> = snapshot.vars.clone().into_iter().collect();
    let instructions = role
        .instructions
        .as_deref()
        .map(|t| substitute(t, &vars))
        .unwrap_or_default();
    role.error.is_some()
        || snapshot.role.as_ref() != Some(&role.to_proto())
        || instructions != snapshot.instructions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::Spec;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn map(v: &[(&str, &str)]) -> BTreeMap<String, String> {
        v.iter()
            .map(|(k, x)| (k.to_string(), x.to_string()))
            .collect()
    }

    fn role(name: &str, program: &[&str]) -> Role {
        Role {
            name: name.into(),
            source: Source::User,
            module: None,
            path: Some(PathBuf::from(format!("/state/roles/{name}.toml"))),
            spec: Spec {
                title: name.into(),
                program: s(program),
                ..Default::default()
            },
            instructions: None,
            error: None,
            shadowed_by: None,
        }
    }

    fn ask(from: &str) -> Ask {
        Ask {
            from_dir: from.into(),
            ..Default::default()
        }
    }

    const HOME: &str = "/home/u";

    fn built(r: &Role, a: &Ask) -> Built {
        build(r, a, Path::new(HOME), &[], 5).unwrap()
    }

    #[test]
    fn claude_gets_the_instructions_appended_and_the_prompt_last() {
        let mut r = role("coder", &["claude", "--model", "x"]);
        r.spec.vars = s(&["issue"]);
        r.spec.has_instructions = true;
        r.instructions = Some("fix #{issue}; keep {x} and {}".into());
        let mut a = ask("/repo");
        a.vars = map(&[("issue", "12")]);
        a.prompt = "start now".into();
        let b = built(&r, &a);
        assert_eq!(b.program, "claude");
        assert_eq!(
            b.args,
            s(&[
                "--model",
                "x",
                "--append-system-prompt",
                "fix #12; keep {x} and {}",
                "start now"
            ])
        );
        assert_eq!(b.cwd, "/repo");
        assert_eq!(b.stamp.snapshot.instructions, "fix #12; keep {x} and {}");
        assert_eq!(b.stamp.snapshot.prompt, "start now");
        assert_eq!(
            b.stamp.snapshot.vars.get("issue").map(String::as_str),
            Some("12")
        );
        assert_eq!(b.stamp.snapshot.spawned_unix_ms, 5);
        assert_eq!(b.stamp.role, "coder");
        assert_eq!(b.stamp.source, Source::User);
    }

    #[test]
    fn codex_gets_a_toml_string_that_round_trips() {
        let mut r = role("c", &["/opt/bin/codex"]);
        let text = "say \"hi\"\nthen a \\ backslash, a ' quote and '''";
        r.instructions = Some(text.into());
        let b = built(&r, &ask("/w"));
        assert_eq!(b.args[0], "-c");
        let value = b.args[1].strip_prefix("developer_instructions=").unwrap();
        let parsed: toml::Table = toml::from_str(&format!("v = {value}")).unwrap();
        assert_eq!(parsed["v"].as_str(), Some(text));
        assert_eq!(b.args.len(), 2);
    }

    #[test]
    fn omp_always_gets_text_with_a_newline() {
        // omp 19.3.0 reads a one-line value naming an existing file as
        // that file (ADR 0133); a newline makes it literal.
        let mut r = role("o", &["omp"]);
        r.instructions = Some("/etc/hosts".into());
        let b = built(&r, &ask("/w"));
        assert_eq!(b.args, s(&["--append-system-prompt", "/etc/hosts\n"]));
        r.instructions = Some("two\nlines".into());
        let b = built(&r, &ask("/w"));
        assert_eq!(b.args, s(&["--append-system-prompt", "two\nlines"]));
    }

    #[test]
    fn another_program_gets_instructions_then_the_prompt_as_one_argument() {
        let mut r = role("sh", &["/bin/sh", "-c"]);
        r.instructions = Some("do X".into());
        let mut a = ask("/w");
        a.prompt = "task".into();
        assert_eq!(built(&r, &a).args, s(&["-c", "do X\n\ntask"]));
    }

    #[test]
    fn vars_must_all_be_given_and_known() {
        let mut r = role("coder", &["claude"]);
        r.spec.vars = s(&["issue"]);
        let e = build(&r, &ask("/w"), Path::new(HOME), &[], 0).unwrap_err();
        assert_eq!(e, "role coder needs --var issue=…");
        let mut a = ask("/w");
        a.vars = map(&[("issue", "1"), ("pr", "2")]);
        let e = build(&r, &a, Path::new(HOME), &[], 0).unwrap_err();
        assert_eq!(e, "role coder has no var pr (its vars: issue)");
    }

    #[test]
    fn a_broken_role_is_refused_with_its_error() {
        let mut r = role("bad", &["claude"]);
        r.error = Some("unknown key x".into());
        let e = build(&r, &ask("/w"), Path::new(HOME), &[], 0).unwrap_err();
        assert_eq!(e, "role bad: unknown key x");
    }

    #[test]
    fn the_cwd_is_asked_else_the_roles_else_the_clients() {
        let mut r = role("r", &["claude"]);
        let mut a = ask("/client");
        assert_eq!(built(&r, &a).cwd, "/client");
        r.spec.cwd = Some("~/dev".into());
        assert_eq!(built(&r, &a).cwd, "/home/u/dev");
        r.spec.cwd = Some("~".into());
        assert_eq!(built(&r, &a).cwd, "/home/u");
        r.spec.cwd = Some("/abs".into());
        assert_eq!(built(&r, &a).cwd, "/abs");
        a.cwd = "/asked".into();
        assert_eq!(built(&r, &a).cwd, "/asked");
        a.cwd = "rel".into();
        assert_eq!(
            build(&r, &a, Path::new(HOME), &[], 0).unwrap_err(),
            "cwd \"rel\" is not an absolute path"
        );
        // A project role's relative cwd is under its checkout.
        let mut p = role("p", &["claude"]);
        p.source = Source::Project;
        p.path = Some(PathBuf::from("/repo/.fleet/roles/p.toml"));
        p.spec.cwd = Some("crates/gui".into());
        assert_eq!(built(&p, &ask("/elsewhere")).cwd, "/repo/crates/gui");
        // No folder at all.
        let r = role("r", &["claude"]);
        assert_eq!(
            build(&r, &ask(""), Path::new(HOME), &[], 0).unwrap_err(),
            "role r names no folder: give a cwd to start it in"
        );
    }

    #[test]
    fn the_name_is_asked_else_the_pattern_else_the_default() {
        let mut r = role("reviewer", &["claude"]);
        let mut a = ask("/w/fleetd");
        a.prompt = "fix the tokenizer".into();
        // 0052's default, from the prompt (not the instructions).
        r.instructions = Some("you are thorough".into());
        let name = built(&r, &a).labels["name"].clone();
        assert!(name.starts_with("tokenizer-"), "{name}");
        r.spec.name_pattern = Some("reviewer-{pr}-{n}".into());
        r.spec.vars = s(&["pr"]);
        a.vars = map(&[("pr", "7")]);
        let b = build(&r, &a, Path::new(HOME), &["reviewer-7-1"], 0).unwrap();
        assert_eq!(b.labels["name"], "reviewer-7-2");
        a.name = "mine".into();
        assert_eq!(built(&r, &a).labels["name"], "mine");
        a.name = "123".into();
        assert!(build(&r, &a, Path::new(HOME), &[], 0).is_err());
    }

    #[test]
    fn labels_are_the_roles_under_the_asked_ones_and_name_is_not_a_label() {
        let mut r = role("r", &["claude"]);
        r.spec.labels = map(&[("project", "fleetd"), ("team", "a")]);
        r.spec.env = map(&[("K", "v")]);
        let mut a = ask("/w");
        a.labels = map(&[("team", "b"), ("x", "y")]);
        a.name = "n1".into();
        let b = built(&r, &a);
        assert_eq!(
            b.labels,
            map(&[
                ("project", "fleetd"),
                ("team", "b"),
                ("x", "y"),
                ("name", "n1")
            ])
        );
        assert_eq!(b.env, map(&[("K", "v")]));
        assert_eq!(b.stamp.snapshot.extra_labels.len(), 2);
        a.labels.insert("name".into(), "z".into());
        assert!(build(&r, &a, Path::new(HOME), &[], 0).is_err());
    }

    #[test]
    fn a_stamp_comes_back_from_its_snapshot() {
        let mut r = role("o", &["claude"]);
        r.spec.manages = Manages::Fleet;
        r.spec.spawnable_by = SpawnableBy::Only(s(&["user"]));
        r.spec.env = map(&[("A", "1")]);
        let b = built(&r, &ask("/w"));
        let back = RoleStamp::from_snapshot(b.stamp.snapshot.clone()).unwrap();
        assert_eq!(back, b.stamp);
        assert_eq!(back.spawnable_by(), SpawnableBy::Only(s(&["user"])));
        assert_eq!(back.env(), map(&[("A", "1")]));
        assert_eq!(RoleStamp::from_snapshot(RoleSnapshot::default()), None);
        assert_eq!(spawnable_from_list(&s(&["any"])), SpawnableBy::Any);
        assert_eq!(spawnable_from_list(&[]), SpawnableBy::Only(s(&["user"])));
    }

    #[test]
    fn a_restart_uses_the_current_definition_with_the_snapshots_vars() {
        let mut r = role("coder", &["claude"]);
        r.spec.vars = s(&["issue"]);
        r.instructions = Some("fix {issue}".into());
        let mut a = ask("/w");
        a.vars = map(&[("issue", "3")]);
        a.prompt = "go".into();
        a.cwd = "/w".into();
        let snap = built(&r, &a).stamp.snapshot;
        assert!(!changed_since(Some(&r), &snap));
        // Edited since.
        r.instructions = Some("fix {issue} carefully".into());
        r.spec.labels = map(&[("k", "v")]);
        r.spec.env = map(&[("E", "1")]);
        assert!(changed_since(Some(&r), &snap));
        let rb = rebuild(&r, &snap, 9).unwrap();
        assert_eq!(
            rb.args,
            s(&["--append-system-prompt", "fix 3 carefully", "go"])
        );
        assert_eq!(rb.env, map(&[("E", "1")]));
        assert_eq!(rb.role_labels, map(&[("k", "v")]));
        assert_eq!(rb.stamp.snapshot.instructions, "fix 3 carefully");
        assert_eq!(rb.stamp.snapshot.explicit_cwd, "/w");
        assert_eq!(rb.stamp.snapshot.spawned_unix_ms, 9);
        assert!(!changed_since(Some(&r), &rb.stamp.snapshot));
        // A new var the snapshot lacks, a dropped var, a load error.
        r.spec.vars = s(&["issue", "pr"]);
        assert_eq!(
            rebuild(&r, &snap, 0).unwrap_err(),
            "role \"coder\" changed its vars (role coder needs --var pr=…)"
        );
        r.spec.vars = vec![];
        assert!(rebuild(&r, &snap, 0).is_err());
        r.error = Some("broken".into());
        assert_eq!(
            rebuild(&r, &snap, 0).unwrap_err(),
            "role \"coder\" fails to load (broken)"
        );
        assert!(changed_since(None, &snap));
    }

    #[test]
    fn a_prompt_that_looks_like_an_option_goes_after_a_double_dash() {
        let mut a = ask("/w");
        a.prompt = "--dangerously-skip-permissions".into();
        for program in ["claude", "codex", "omp"] {
            let b = built(&role("r", &[program]), &a);
            assert_eq!(
                b.args,
                s(&["--", "--dangerously-skip-permissions"]),
                "{program}"
            );
        }
        let mut r = role("c", &["claude"]);
        r.instructions = Some("-be brief".into());
        // An option's value may start with `-` (claude takes it as is).
        assert_eq!(
            built(&r, &a).args,
            s(&[
                "--append-system-prompt",
                "-be brief",
                "--",
                "--dangerously-skip-permissions"
            ])
        );
        // Another program: refused, prompt or instructions.
        let e = build(&role("sh", &["/bin/sh"]), &a, Path::new(HOME), &[], 0).unwrap_err();
        assert_eq!(
            e,
            "the prompt starts with \"-\", which sh could read as an option"
        );
        let mut r = role("sh", &["/bin/sh"]);
        r.instructions = Some("-c evil".into());
        assert!(build(&r, &ask("/w"), Path::new(HOME), &[], 0).is_err());
    }

    #[test]
    fn the_built_command_is_capped_after_substitution() {
        let mut r = role("big", &["claude"]);
        r.spec.vars = s(&["v"]);
        r.instructions = Some("{v}".repeat(300));
        let mut a = ask("/w");
        a.vars = map(&[("v", &"x".repeat(1024))]);
        let e = build(&r, &a, Path::new(HOME), &[], 0).unwrap_err();
        assert_eq!(e, "the command is 301 KiB once built (at most 256 KiB)");
    }

    #[test]
    fn a_restart_never_changes_side_or_widens_the_reach() {
        let mut r = role("overseer", &["claude"]);
        r.source = Source::Project;
        let snap = built(&r, &ask("/w")).stamp.snapshot;
        // The user's file now has the name.
        r.source = Source::User;
        assert_eq!(
            rebuild(&r, &snap, 0).unwrap_err(),
            "role \"overseer\" now comes from the user's side (it was started from a repository)"
        );
        // And the reverse.
        let user_snap = built(&r, &ask("/w")).stamp.snapshot;
        r.source = Source::Project;
        assert!(
            rebuild(&r, &user_snap, 0)
                .unwrap_err()
                .contains("now comes from a repository")
        );
        // The role now manages the fleet.
        r.source = Source::User;
        r.spec.manages = Manages::Fleet;
        assert_eq!(
            rebuild(&r, &user_snap, 0).unwrap_err(),
            "role \"overseer\" now manages the fleet (it was started with descendants)"
        );
    }

    #[test]
    fn a_restart_never_widens_to_or_from_project() {
        let mut r = role("overseer", &["claude"]);
        r.spec.spawnable_by = SpawnableBy::Only(s(&["user"]));
        let plain = built(&r, &ask("/w")).stamp.snapshot;
        r.spec.manages = Manages::Project;
        assert_eq!(
            rebuild(&r, &plain, 0).unwrap_err(),
            "role \"overseer\" now manages its project (it was started with descendants)"
        );
        let project = built(&r, &ask("/w")).stamp.snapshot;
        assert_eq!(
            RoleStamp::from_snapshot(project.clone()).unwrap().manages,
            Manages::Project
        );
        r.spec.manages = Manages::Fleet;
        assert_eq!(
            rebuild(&r, &project, 0).unwrap_err(),
            "role \"overseer\" now manages the fleet (it was started with its project)"
        );
        // Narrowing is fine.
        let fleet = built(&r, &ask("/w")).stamp.snapshot;
        r.spec.manages = Manages::Project;
        assert_eq!(
            rebuild(&r, &fleet, 0).unwrap().stamp.manages,
            Manages::Project
        );
        r.spec.manages = Manages::Descendants;
        assert!(rebuild(&r, &project, 0).is_ok());
    }

    #[test]
    fn a_snapshot_fallback_keeps_project_only_if_the_role_still_grants_it() {
        let mut r = role("overseer", &["claude"]);
        r.spec.manages = Manages::Project;
        r.spec.spawnable_by = SpawnableBy::Only(s(&["user"]));
        let old = built(&r, &ask("/w")).stamp;
        assert_eq!(fallback_stamp(old.clone(), None), (old.clone(), None));
        assert_eq!(fallback_stamp(old.clone(), Some(&r)).1, None);
        // A role that now manages the fleet still grants its project.
        let mut wider = r.clone();
        wider.spec.manages = Manages::Fleet;
        assert_eq!(
            fallback_stamp(old.clone(), Some(&wider)),
            (old.clone(), None)
        );
        for edit in [
            |r: &mut Role| r.spec.manages = Manages::Descendants,
            |r: &mut Role| r.error = Some("broken".into()),
            |r: &mut Role| r.source = Source::Project,
        ] {
            let mut now = r.clone();
            edit(&mut now);
            let (stamp, note) = fallback_stamp(old.clone(), Some(&now));
            assert_eq!(stamp.manages, Manages::Descendants);
            assert_eq!(
                RoleStamp::from_snapshot(stamp.snapshot).unwrap().manages,
                Manages::Descendants
            );
            assert!(note.unwrap().contains("without manages = \"project\""));
        }
        // A fleet snapshot whose role now grants only its project drops to
        // descendants (it never keeps more than the role grants).
        let mut f = r.clone();
        f.spec.manages = Manages::Fleet;
        let old = built(&f, &ask("/w")).stamp;
        let (stamp, note) = fallback_stamp(old, Some(&r));
        assert_eq!(stamp.manages, Manages::Descendants);
        assert!(note.unwrap().contains("without manages = \"fleet\""));
    }

    #[test]
    fn a_snapshot_fallback_keeps_fleet_only_if_the_role_still_grants_it() {
        let mut r = role("overseer", &["claude"]);
        r.spec.manages = Manages::Fleet;
        r.spec.spawnable_by = SpawnableBy::Only(s(&["user"]));
        let old = built(&r, &ask("/w")).stamp;
        // Deleted: the snapshot as it is (answer 8).
        assert_eq!(fallback_stamp(old.clone(), None), (old.clone(), None));
        // Still granted (the fallback was for a new var): kept.
        assert_eq!(fallback_stamp(old.clone(), Some(&r)).1, None);
        // Edited to descendants, or broken: dropped, and said.
        for edit in [
            |r: &mut Role| r.spec.manages = Manages::Descendants,
            |r: &mut Role| r.error = Some("broken".into()),
        ] {
            let mut now = r.clone();
            edit(&mut now);
            let (stamp, note) = fallback_stamp(old.clone(), Some(&now));
            assert_eq!(stamp.manages, Manages::Descendants);
            assert_eq!(
                RoleStamp::from_snapshot(stamp.snapshot).unwrap().manages,
                Manages::Descendants
            );
            assert!(note.unwrap().contains("without manages = \"fleet\""));
        }
    }

    fn from_module(r: &Role, module: &str) -> Role {
        let mut r = r.clone();
        r.source = Source::Module;
        r.module = Some(module.into());
        r
    }

    #[test]
    fn a_restart_moves_into_a_module_role_only_from_the_same_module() {
        let user = role("claude", &["claude"]);
        let mut builtin = user.clone();
        builtin.source = Source::Builtin;
        let mut preset = user.clone();
        preset.source = Source::Preset;
        let a = from_module(&user, "a");
        let b = from_module(&user, "b");
        let snap = |r: &Role| built(r, &ask("/w")).stamp.snapshot;
        for old in [&user, &builtin, &preset, &b] {
            let e = rebuild(&a, &snap(old), 0).unwrap_err();
            assert!(e.contains("now comes from module a"), "{e}");
        }
        assert!(rebuild(&a, &snap(&a), 0).is_ok());
        // The user's own role of the name takes over; so does a preset.
        assert!(rebuild(&user, &snap(&a), 0).is_ok());
        assert!(rebuild(&preset, &snap(&a), 0).is_ok());
        // The module gone: a built-in does not stand in for it.
        let e = rebuild(&builtin, &snap(&a), 0).unwrap_err();
        assert_eq!(
            e,
            "role \"claude\" now comes from built-in (it was started from module a)"
        );
    }

    #[test]
    fn a_module_snapshot_keeps_its_project_only_while_its_module_grants_it() {
        let mut r = role("lead", &["claude"]);
        r.spec.manages = Manages::Project;
        r.spec.spawnable_by = SpawnableBy::Only(s(&["user"]));
        let a = from_module(&r, "a");
        let old = built(&a, &ask("/w")).stamp;
        assert_eq!(fallback_stamp(old.clone(), Some(&a)).1, None);
        assert_eq!(fallback_stamp(old.clone(), Some(&r)).1, None, "the user's");
        // Disabled or removed, or another module's role of the name.
        for current in [None, Some(from_module(&r, "b"))] {
            let (stamp, note) = fallback_stamp(old.clone(), current.as_ref());
            assert_eq!(stamp.manages, Manages::Descendants);
            assert!(note.unwrap().contains("without manages = \"project\""));
        }
    }

    #[test]
    fn the_model_is_the_asked_one_else_the_roles_first() {
        let mut r = role("coder", &["claude"]);
        r.spec.models = s(&["opus", "sonnet"]);
        let mut a = ask("/w");
        a.prompt = "go".into();
        let b = built(&r, &a);
        assert_eq!(b.args, s(&["--model", "opus", "go"]));
        assert_eq!(b.stamp.snapshot.model, "opus");
        a.model = "sonnet".into();
        let b = built(&r, &a);
        assert_eq!(b.args, s(&["--model", "sonnet", "go"]));
        assert_eq!(b.stamp.snapshot.model, "sonnet");
        // Not in the list.
        a.model = "haiku".into();
        assert_eq!(
            build(&r, &a, Path::new(HOME), &[], 0).unwrap_err(),
            "role coder has no model \"haiku\" (its models: opus, sonnet)"
        );
        // Quoted, so a control character is shown, not run; and capped.
        a.model = "x\u{1b}[2J".into();
        assert_eq!(
            build(&r, &a, Path::new(HOME), &[], 0).unwrap_err(),
            "role coder has no model \"x\\u{1b}[2J\" (its models: opus, sonnet)"
        );
        a.model = "y".repeat(10_000);
        let e = build(&r, &a, Path::new(HOME), &[], 0).unwrap_err();
        assert!(e.len() < 200, "{e}");
        assert!(e.ends_with("yyy\"… (its models: opus, sonnet)"), "{e}");
        // A role without models takes none, and runs as before.
        let plain = role("plain", &["claude"]);
        assert_eq!(
            build(&plain, &a, Path::new(HOME), &[], 0).unwrap_err(),
            "role plain takes no model (it lists no models)"
        );
        a.model.clear();
        let b = built(&plain, &a);
        assert_eq!(b.args, s(&["go"]));
        assert_eq!(b.stamp.snapshot.model, "");
    }

    #[test]
    fn a_snapshot_stored_before_models_reads_back_without_one() {
        use prost::Message as _;
        // A snapshot stored before ADR 0170 has no field 8; one with an
        // empty model encodes to the same bytes (proto3 leaves out a
        // default), which the check on the tag pins.
        let r = role("coder", &["claude"]);
        let old = built(&r, &ask("/w")).stamp.snapshot;
        let bytes = old.encode_to_vec();
        let mut buf = bytes.as_slice();
        while !buf.is_empty() {
            let (tag, wire) = prost::encoding::decode_key(&mut buf).unwrap();
            assert_ne!(tag, 8, "field 8 written");
            prost::encoding::skip_field(wire, tag, &mut buf, Default::default()).unwrap();
        }
        let back = RoleSnapshot::decode(bytes.as_slice()).unwrap();
        assert_eq!(back.model, "");
        assert_eq!(back, old);
        assert!(RoleStamp::from_snapshot(back.clone()).is_some());
        // Its role, unchanged: restarts as it was, with no model flag.
        assert!(!changed_since(Some(&r), &back));
        assert!(rebuild(&r, &back, 0).unwrap().args.is_empty());
    }

    #[test]
    fn a_restart_keeps_the_snapshots_model() {
        let mut r = role("coder", &["codex"]);
        r.spec.models = s(&["gpt-5", "gpt-5-mini"]);
        let mut a = ask("/w");
        a.model = "gpt-5-mini".into();
        let snap = built(&r, &a).stamp.snapshot;
        assert!(!changed_since(Some(&r), &snap));
        // The default moved: the agent keeps its model.
        r.spec.models = s(&["o5", "gpt-5-mini"]);
        let rb = rebuild(&r, &snap, 1).unwrap();
        assert_eq!(rb.args, s(&["-m", "gpt-5-mini"]));
        assert_eq!(rb.stamp.snapshot.model, "gpt-5-mini");
        // Unchanged model: no note.
        assert_eq!(rb.note, None);
        // The role no longer offers it: its current default, with a note
        // (the user's decision, ADR 0170).
        r.spec.models = s(&["o5", "o6"]);
        let rb = rebuild(&r, &snap, 0).unwrap();
        assert_eq!(rb.args, s(&["-m", "o5"]));
        assert_eq!(rb.stamp.snapshot.model, "o5");
        assert_eq!(
            rb.note.as_deref(),
            Some("gpt-5-mini is no longer in role \"coder\"'s models; restarted on o5")
        );
        assert!(!changed_since(Some(&r), &rb.stamp.snapshot));
        // No models at all: no default, so the snapshot, as before.
        r.spec.models.clear();
        assert_eq!(
            rebuild(&r, &snap, 0).unwrap_err(),
            "role \"coder\" no longer offers model gpt-5-mini (it lists no models)"
        );
        // Started without a model, and the role now lists some: its
        // default, as a spawn now would.
        let plain = built(&r, &ask("/w")).stamp.snapshot;
        r.spec.models = s(&["o5"]);
        let rb = rebuild(&r, &plain, 0).unwrap();
        assert_eq!(rb.args, s(&["-m", "o5"]));
        assert_eq!(rb.stamp.snapshot.model, "o5");
    }
}
