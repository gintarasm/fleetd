//! `fleet module` (ADR 0182; modules spec §2): install, update, remove,
//! enable, disable and check the modules in `~/.fleet/modules`. Only the
//! user may: an agent's request is refused (exit 3).
//!
//! `add` and `update` show what the package declares and ask before
//! installing; the daemon installs only the exact content the user saw (its
//! hash). Exit codes: 0 ok; 1 an unknown module, an install not approved,
//! or a `reload` that found a problem; 2 usage or other error; 3 forbidden.

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;

use clap::{Args as ClapArgs, Subcommand};
use fleet_client::{Connection, Error, Result};
use fleet_proto::{
    InstalledModule, ModuleAdd, ModuleDisable, ModuleEnable, ModuleList, ModulePlan, ModuleReload,
    ModuleRemove, ModuleUpdate, request, response,
};
use serde_json::{Value, json};

#[derive(ClapArgs, Debug)]
pub struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// List the modules (the built-ins, then the installed ones), and
    /// whether each can be loaded
    #[command(alias = "list")]
    Ls {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Install a module from a folder (outside any git repository) or a git
    /// URL, after approving the capabilities it declares
    Add {
        /// A folder, or a git URL (pinned at its head commit)
        source: String,
        /// Approve without asking (after reading what it declares)
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Reinstall a module from its source; asks again when it declares a
    /// new capability
    Update {
        name: String,
        /// Approve new capabilities without asking
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Uninstall a module (its stored state is kept unless --purge)
    #[command(alias = "remove")]
    Rm {
        name: String,
        /// Delete its stored state too
        #[arg(long)]
        purge: bool,
    },
    /// Enable an installed module
    Enable { name: String },
    /// Disable an installed module
    Disable { name: String },
    /// Check installed modules against their pins and manifests again
    /// (all enabled ones without a name)
    Reload { name: Option<String> },
}

/// Package text (a description, a version, a path), safe to print in an
/// approval prompt: control characters escaped as `fleet role` does, and
/// also bidi overrides and zero-width characters, which could make text
/// read as something it is not.
fn safe(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let hidden = matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}' | '\u{feff}');
            let escaped: Vec<char> = if c.is_control() {
                c.escape_default().collect()
            } else if hidden {
                c.escape_unicode().collect()
            } else {
                vec![c]
            };
            escaped
        })
        .collect()
}

/// Runs `fleet module`; the exit code.
pub fn run(client: &mut Connection, args: Args) -> Result<u8> {
    let outcome = match args.cmd {
        Cmd::Ls { json } => call_list(client, request::Kind::ModuleList(ModuleList {})).map(|l| {
            if json {
                println!("{}", list_json(&l));
            } else {
                print!("{}", render_list(&l));
            }
            0
        }),
        Cmd::Add { source, yes } => add(client, &source, yes),
        Cmd::Update { name, yes } => update(client, &name, yes),
        Cmd::Rm { name, purge } => {
            let req = ModuleRemove {
                name: name.clone(),
                purge,
            };
            ack(client, request::Kind::ModuleRemove(req)).map(|()| {
                println!("removed {}", safe(&name));
                0
            })
        }
        Cmd::Enable { name } => {
            ack(client, request::Kind::ModuleEnable(ModuleEnable { name })).map(|()| 0)
        }
        Cmd::Disable { name } => {
            ack(client, request::Kind::ModuleDisable(ModuleDisable { name })).map(|()| 0)
        }
        Cmd::Reload { name } => {
            let req = ModuleReload {
                name: name.unwrap_or_default(),
            };
            call_list(client, request::Kind::ModuleReload(req)).map(|l| {
                print!("{}", render_list(&l));
                u8::from(l.iter().any(|m| !m.problem.is_empty()))
            })
        }
    };
    match outcome {
        Ok(code) => Ok(code),
        Err(e) => exit_code(e),
    }
}

/// 3 forbidden, 1 an unknown module, else 2. The daemon's text quotes
/// package files, so it is escaped.
fn exit_code(e: Error) -> Result<u8> {
    let code = match &e {
        e if e.is_forbidden() => 3,
        Error::Server(m) if m.starts_with("unknown module ") => 1,
        _ => 2,
    };
    eprintln!("fleet: {}", safe(&e.to_string()));
    Ok(code)
}

/// A daemon from before ADR 0182 does not know the module requests.
fn too_old(e: Error) -> Error {
    match e {
        Error::Server(m) if m == "empty request" => Error::Server(
            "the daemon is too old for fleet module (restart it onto this fleet's fleetd: fleet \
             daemon restart)"
                .into(),
        ),
        e => e,
    }
}

fn call_list(client: &mut Connection, kind: request::Kind) -> Result<Vec<InstalledModule>> {
    match client.call(kind).map_err(too_old)? {
        response::Kind::InstalledModules(l) => Ok(l.modules),
        _ => Err(Error::Protocol(
            "unexpected reply to a module request".into(),
        )),
    }
}

fn ack(client: &mut Connection, kind: request::Kind) -> Result<()> {
    match client.call(kind).map_err(too_old)? {
        response::Kind::Ack(_) => Ok(()),
        _ => Err(Error::Protocol(
            "unexpected reply to a module request".into(),
        )),
    }
}

fn call_plan(client: &mut Connection, kind: request::Kind) -> Result<ModulePlan> {
    match client.call(kind).map_err(too_old)? {
        response::Kind::ModulePlan(p) => Ok(*p),
        _ => Err(Error::Protocol(
            "unexpected reply to a module request".into(),
        )),
    }
}

/// An existing local folder made absolute (the daemon has its own cwd);
/// anything else (a git URL) as given.
fn source_arg(source: &str) -> String {
    let p = Path::new(source);
    if p.exists()
        && let Ok(abs) = std::fs::canonicalize(p)
    {
        return abs.to_string_lossy().into_owned();
    }
    source.to_string()
}

fn add(client: &mut Connection, source: &str, yes: bool) -> Result<u8> {
    let source = source_arg(source);
    let req = |approve_hash: String| {
        request::Kind::ModuleAdd(ModuleAdd {
            source: source.clone(),
            approve_hash,
        })
    };
    let plan = call_plan(client, req(String::new()))?;
    print!("{}", render_plan(&plan, false));
    if !approved(yes, &format!("Install {}?", safe(&plan.name)))? {
        return Ok(1);
    }
    let done = call_plan(client, req(plan.hash.clone()))?;
    if !done.done {
        // The package changed between the two requests.
        eprintln!("fleet: the package changed while you were asked; run fleet module add again");
        return Ok(1);
    }
    println!("installed {} {}", safe(&done.name), safe(&done.version));
    Ok(0)
}

fn update(client: &mut Connection, name: &str, yes: bool) -> Result<u8> {
    let req = |approve_hash: String| {
        request::Kind::ModuleUpdate(ModuleUpdate {
            name: name.to_string(),
            approve_hash,
        })
    };
    let plan = call_plan(client, req(String::new()))?;
    if plan.done {
        print!("{}", render_plan(&plan, true));
        println!("updated {} to {}", safe(&plan.name), safe(&plan.version));
        return Ok(0);
    }
    print!("{}", render_plan(&plan, true));
    if !approved(yes, "Approve the new capabilities?")? {
        return Ok(1);
    }
    let done = call_plan(client, req(plan.hash.clone()))?;
    if !done.done {
        eprintln!("fleet: the package changed while you were asked; run fleet module update again");
        return Ok(1);
    }
    println!("updated {} to {}", safe(&done.name), safe(&done.version));
    Ok(0)
}

/// `--yes`, else the user's answer on a terminal; without a terminal, no.
fn approved(yes: bool, question: &str) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        eprintln!("fleet: not approved (no terminal to ask; pass --yes to approve)");
        return Ok(false);
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    let yes = matches!(line.trim(), "y" | "Y" | "yes");
    if !yes {
        eprintln!("fleet: not approved");
    }
    Ok(yes)
}

fn render_plan(p: &ModulePlan, update: bool) -> String {
    let mut out = format!("module   {} {}\n", safe(&p.name), safe(&p.version));
    if !p.description.is_empty() {
        out.push_str(&format!("about    {}\n", safe(&p.description)));
    }
    out.push_str(&format!("source   {}\n", safe(&p.source)));
    if !p.commit.is_empty() {
        out.push_str(&format!("commit   {}\n", safe(&p.commit)));
    }
    out.push_str(&format!("hash     {}\n", safe(&p.hash)));
    let list = |caps: &[String]| -> String {
        caps.iter()
            .map(|c| format!("  {}\n", safe(c)))
            .collect::<String>()
    };
    if update {
        if !p.added.is_empty() {
            out.push_str("new capabilities:\n");
            out.push_str(&list(&p.added));
        }
        if !p.removed.is_empty() {
            out.push_str("capabilities no longer declared:\n");
            out.push_str(&list(&p.removed));
        }
    } else if p.capabilities.is_empty() {
        out.push_str("capabilities: none\n");
    } else {
        out.push_str("capabilities:\n");
        out.push_str(&list(&p.capabilities));
    }
    out
}

fn render_list(l: &[InstalledModule]) -> String {
    if l.is_empty() {
        return "no modules installed\n".into();
    }
    let rows: Vec<[String; 4]> = l
        .iter()
        .map(|m| {
            let state = if !m.problem.is_empty() {
                "error"
            } else if m.enabled {
                "enabled"
            } else {
                "disabled"
            };
            let mut source = safe(&m.source);
            if !m.commit.is_empty() {
                source.push_str(&format!(" @ {}", safe(&m.commit[..m.commit.len().min(12)])));
            }
            [safe(&m.name), safe(&m.version), state.into(), source]
        })
        .collect();
    let header = ["NAME", "VERSION", "STATE", "SOURCE"];
    let width = |i: usize| {
        rows.iter()
            .map(|r| r[i].chars().count())
            .chain([header[i].len()])
            .max()
            .unwrap_or(0)
    };
    let (w0, w1, w2) = (width(0), width(1), width(2));
    let mut out = format!(
        "{:w0$}  {:w1$}  {:w2$}  {}\n",
        header[0], header[1], header[2], header[3]
    );
    for (r, m) in rows.iter().zip(l) {
        out.push_str(&format!(
            "{:w0$}  {:w1$}  {:w2$}  {}\n",
            r[0], r[1], r[2], r[3]
        ));
        if !m.problem.is_empty() {
            out.push_str(&format!("  {}\n", safe(&m.problem)));
        }
    }
    out
}

fn list_json(l: &[InstalledModule]) -> Value {
    Value::Array(
        l.iter()
            .map(|m| {
                json!({
                    "name": m.name,
                    "version": m.version,
                    "description": m.description,
                    "source": m.source,
                    "commit": m.commit,
                    "hash": m.hash,
                    "capabilities": m.capabilities,
                    "enabled": m.enabled,
                    "problem": m.problem,
                    "installed_unix_ms": m.installed_unix_ms,
                    "updated_unix_ms": m.updated_unix_ms,
                    "builtin": m.builtin,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(name: &str) -> InstalledModule {
        InstalledModule {
            name: name.into(),
            version: "0.1.0".into(),
            source: "/src/k8s".into(),
            hash: "sha256:00".into(),
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn the_list_shows_state_pins_and_problems() {
        let mut gh = module("gh-prs");
        gh.source = "https://example.com/gh.git".into();
        gh.commit = "0123456789abcdef0123".into();
        gh.enabled = false;
        let mut bad = module("k8s");
        bad.problem = "module k8s: its files changed\x1b[2J".into();
        let text = render_list(&[gh, bad]);
        assert_eq!(
            text,
            "NAME    VERSION  STATE     SOURCE\n\
             gh-prs  0.1.0    disabled  https://example.com/gh.git @ 0123456789ab\n\
             k8s     0.1.0    error     /src/k8s\n  \
             module k8s: its files changed\\u{1b}[2J\n"
        );
        assert_eq!(render_list(&[]), "no modules installed\n");
    }

    #[test]
    fn a_built_in_is_listed_as_built_in() {
        let builtin = InstalledModule {
            name: "projects".into(),
            version: "0.1.0".into(),
            source: "built-in".into(),
            enabled: true,
            builtin: true,
            ..Default::default()
        };
        assert_eq!(
            render_list(std::slice::from_ref(&builtin)),
            "NAME      VERSION  STATE    SOURCE\n\
             projects  0.1.0    enabled  built-in\n"
        );
        assert_eq!(list_json(&[builtin])[0]["builtin"], true);
        assert_eq!(list_json(&[module("k8s")])[0]["builtin"], false);
    }

    #[test]
    fn a_plan_lists_capabilities_and_an_update_its_diff() {
        let p = ModulePlan {
            name: "k8s".into(),
            version: "0.2.0".into(),
            description: "Pods".into(),
            source: "/src/k8s".into(),
            hash: "sha256:00".into(),
            capabilities: vec!["exec:kubectl".into(), "spawn".into()],
            added: vec!["spawn".into()],
            removed: vec!["notify".into()],
            ..Default::default()
        };
        assert_eq!(
            render_plan(&p, false),
            "module   k8s 0.2.0\nabout    Pods\nsource   /src/k8s\nhash     sha256:00\n\
             capabilities:\n  exec:kubectl\n  spawn\n"
        );
        assert_eq!(
            render_plan(&p, true),
            "module   k8s 0.2.0\nabout    Pods\nsource   /src/k8s\nhash     sha256:00\n\
             new capabilities:\n  spawn\ncapabilities no longer declared:\n  notify\n"
        );
    }

    #[test]
    fn hidden_characters_are_escaped() {
        assert_eq!(safe("a\u{202e}b\u{200b}c\nd"), "a\\u{202e}b\\u{200b}c\\nd");
        assert_eq!(safe("café"), "café");
    }

    #[test]
    fn an_old_daemon_is_named() {
        let e = too_old(Error::Server("empty request".into()));
        assert!(e.to_string().contains("too old for fleet module"), "{e}");
    }
}
