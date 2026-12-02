//! A module's settings (modules spec §3): `[modules.<name>]` in
//! `~/.fleet/config.toml`, checked against the module's `[core.settings]`
//! and read through [`crate::Host::settings`].
//!
//! Only the asking module's table is read, and only when it asks: nothing
//! at startup, and nothing of a disabled module (it makes no host calls).
//! A built-in with its own parser (git-worktree, for its `repos` tables)
//! declares no settings and does not ask.
//!
//! The daemon reads them when it builds its live registry (slice 4), once
//! per build, and a save of `config.toml` rebuilds it (spec §2): calls in
//! flight keep the settings they started with, the next call sees the
//! new ones.

use std::collections::BTreeMap;

use fleet_proto::ParamSpec;

use crate::package::toml_value;
use crate::params::Params;

/// Module `module`'s settings from a config file's text (`None`: no file):
/// each of `specs` with its configured value, else its default. `nodes`
/// are the names a `node` setting may have. `Err` names the table and key:
/// an unknown key, a value of the wrong kind, a required setting missing.
pub fn read(
    module: &str,
    specs: &[ParamSpec],
    text: Option<&str>,
    nodes: &[&str],
) -> Result<Params, String> {
    let at = format!("config.toml: [modules.{module}]");
    let mut doc: toml::Table = match text {
        Some(text) => text.parse().map_err(|e| parse_error(text, &e))?,
        None => toml::Table::new(),
    };
    let mut table = match doc.remove("modules") {
        None => toml::Table::new(),
        Some(toml::Value::Table(mut modules)) => match modules.remove(module) {
            None => toml::Table::new(),
            Some(toml::Value::Table(t)) => t,
            Some(_) => return Err(format!("{at} is not a table")),
        },
        Some(_) => return Err("config.toml: modules is not a table".into()),
    };
    // Before the required ones, so a mistyped key is the error.
    if let Some(key) = table.keys().find(|k| !specs.iter().any(|p| &p.key == *k)) {
        return Err(format!("{at} has no setting {key:?}"));
    }
    let mut out = BTreeMap::new();
    for p in specs {
        let at = format!("{at} {}", p.key);
        let value = match table.remove(&p.key) {
            Some(v) => toml_value(&at, "the value", p.kind(), v, &p.choices, nodes)?,
            None => match &p.default {
                Some(default) => default.clone(),
                None if p.required => return Err(format!("{at} is required")),
                None => continue,
            },
        };
        out.insert(p.key.clone(), value);
    }
    Ok(Params::checked(out))
}

/// A TOML error without the source line its `Display` quotes: an agent may
/// get it, and the line may be any table's.
fn parse_error(text: &str, e: &toml::de::Error) -> String {
    let start = e.span().map_or(0, |s| s.start);
    let before = text.as_bytes().iter().take(start);
    let line = 1 + before.filter(|b| **b == b'\n').count();
    format!("config.toml: line {line}: {}", e.message())
}

#[cfg(test)]
mod tests {
    use fleet_proto::param_value::Value;

    use super::*;
    use crate::params::LOCAL_NODE;

    const NODES: &[&str] = &[LOCAL_NODE];

    /// The settings a package with these `[core.settings]` lines declares.
    fn specs(settings: &str) -> Vec<ParamSpec> {
        let text = format!(
            "schema = 1\nname = \"k8s\"\nversion = \"1\"\napi = \"fleet:module@1\"\n[core.settings]\n{settings}"
        );
        crate::package::parse(&text, NODES).unwrap().core.settings
    }

    fn k8s() -> Vec<ParamSpec> {
        specs(
            r#"context = { kind = "string", default = "" }
namespace = { kind = "string", default = "default" }
limit = { kind = "int" }
every = { kind = "duration", default = "1m" }
mode = { kind = "choice", choices = ["a", "b"], default = "a" }"#,
        )
    }

    fn get(text: Option<&str>) -> Result<Params, String> {
        read("k8s", &k8s(), text, NODES)
    }

    #[track_caller]
    fn refused(text: &str, needles: &[&str]) {
        let e = get(Some(text)).expect_err("should be refused");
        for n in needles {
            assert!(e.contains(n), "{e:?} should mention {n:?}");
        }
    }

    #[test]
    fn defaults_apply_without_a_file_or_a_table() {
        for text in [None, Some(""), Some("[node]\nmax_children = 3\n")] {
            let s = get(text).unwrap();
            assert_eq!(s.string("context"), Some(""));
            assert_eq!(s.string("namespace"), Some("default"));
            assert_eq!(s.int("every"), Some(60_000));
            assert_eq!(s.string("mode"), Some("a"));
            assert_eq!(s.get("limit"), None, "no default, not required");
        }
    }

    #[test]
    fn configured_values_replace_defaults() {
        let s = get(Some(
            "[modules.k8s]\nnamespace = \"infra\"\nlimit = 7\nevery = \"15s\"\nmode = \"b\"\n",
        ))
        .unwrap();
        assert_eq!(s.string("namespace"), Some("infra"));
        assert_eq!(s.string("context"), Some(""));
        assert_eq!(s.int("limit"), Some(7));
        assert_eq!(s.int("every"), Some(15_000));
        assert_eq!(s.string("mode"), Some("b"));
    }

    #[test]
    fn every_kind_reads_its_toml_value() {
        let specs = specs(
            r#"b = { kind = "bool" }
path = { kind = "path" }
cmd = { kind = "argv" }
l = { kind = "labels" }
n = { kind = "node" }
t = { kind = "text" }"#,
        );
        let text = "[modules.k8s]\nb = true\npath = \"/tmp\"\ncmd = [\"ls\", \"-l\"]\nt = \"x\\ny\"\nn = \"local\"\n[modules.k8s.l]\nteam = \"a\"\n";
        let s = read("k8s", &specs, Some(text), NODES).unwrap();
        assert_eq!(s.bool("b"), Some(true));
        assert_eq!(s.string("path"), Some("/tmp"));
        assert_eq!(s.list("cmd").map(<[String]>::len), Some(2));
        assert_eq!(
            s.map("l").and_then(|m| m.get("team")).map(String::as_str),
            Some("a")
        );
        assert!(matches!(s.get("t"), Some(Value::String(v)) if v == "x\ny"));
        assert_eq!(s.string("n"), Some("local"));
    }

    #[test]
    fn a_wrong_kind_names_the_table_and_key() {
        refused(
            "[modules.k8s]\nlimit = \"seven\"\n",
            &["[modules.k8s] limit", "int"],
        );
        refused(
            "[modules.k8s]\nnamespace = 1\n",
            &["[modules.k8s] namespace", "string"],
        );
        refused(
            "[modules.k8s]\nmode = \"c\"\n",
            &["[modules.k8s] mode", "choices"],
        );
        refused(
            "[modules.k8s]\nevery = \"soon\"\n",
            &["[modules.k8s] every", "duration"],
        );
        let node = specs("n = { kind = \"node\" }");
        let e = read("k8s", &node, Some("[modules.k8s]\nn = \"mini\"\n"), NODES).unwrap_err();
        assert!(e.contains("[modules.k8s] n") && e.contains("mini"), "{e}");
    }

    #[test]
    fn an_unknown_key_is_an_error() {
        refused(
            "[modules.k8s]\ncolour = \"red\"\n",
            &["[modules.k8s]", "\"colour\""],
        );
        let e = read("bare", &[], Some("[modules.bare]\nx = 1\n"), NODES).unwrap_err();
        assert!(e.contains("[modules.bare]") && e.contains("\"x\""), "{e}");
    }

    #[test]
    fn a_required_setting_without_a_value_is_an_error() {
        let specs = specs("token = { kind = \"string\", required = true }");
        let e = read("k8s", &specs, None, NODES).unwrap_err();
        assert!(
            e.contains("[modules.k8s] token") && e.contains("required"),
            "{e}"
        );
        assert!(read("k8s", &specs, Some("[modules.k8s]\ntoken = \"t\"\n"), NODES).is_ok());
    }

    #[test]
    fn a_broken_file_or_a_non_table_is_an_error() {
        refused("not toml [", &["config.toml"]);
        refused("modules = 1\n", &["config.toml", "modules"]);
        refused("[modules]\nk8s = 1\n", &["[modules.k8s]", "table"]);
    }

    #[test]
    fn a_parse_error_names_the_line_without_quoting_it() {
        // Agents may see the error, and the line may be another table's.
        let e = get(Some("[modules.off]\ntoken = \"sk-secret\n")).unwrap_err();
        assert!(e.contains("config.toml") && e.contains("line 2"), "{e}");
        assert!(!e.contains("sk-secret"), "{e}");
    }

    #[test]
    fn a_mistyped_required_setting_is_named_as_unknown() {
        let specs = specs("token = { kind = \"string\", required = true }");
        let e = read("k8s", &specs, Some("[modules.k8s]\ntokn = \"t\"\n"), NODES).unwrap_err();
        assert!(e.contains("\"tokn\""), "{e}");
    }

    #[test]
    fn only_the_modules_own_table_is_read() {
        // A disabled (or any other) module's table is never checked.
        let text = "[modules.off]\nanything = [1, { a = 2 }]\n[modules.k8s]\nlimit = 1\n";
        assert_eq!(get(Some(text)).unwrap().int("limit"), Some(1));
        assert!(get(Some("[modules]\noff = 3\n")).is_ok());
    }
}
