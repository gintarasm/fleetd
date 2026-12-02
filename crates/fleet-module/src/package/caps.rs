//! What a manifest-only action needs (modules spec §4, ADR 0181): `run`
//! needs `exec:<argv[0]>`, `pane` needs `ui:pane` too, and every
//! `{param}` placeholder names a declared param that fits in one argv
//! element.

use fleet_proto::{ActionSpec, ParamKind};

use super::manifest::{ActionRun, kind_name};
use crate::manifest::Manifest;

/// One piece of an argv element: literal text, or a param's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    Text(String),
    Param(&'a str),
}

/// Splits `element` into text and `{param}` pieces; `{{` and `}}` are
/// literal braces.
pub fn pieces(element: &str) -> Result<Vec<Piece<'_>>, String> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut rest = element;
    while let Some(i) = rest.find(['{', '}']) {
        text.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(after) = tail.strip_prefix("{{") {
            text.push('{');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("}}") {
            text.push('}');
            rest = after;
        } else if let Some(after) = tail.strip_prefix('{') {
            let end = after
                .find('}')
                .ok_or_else(|| format!("{element:?} has an unclosed {{"))?;
            if !text.is_empty() {
                out.push(Piece::Text(std::mem::take(&mut text)));
            }
            out.push(Piece::Param(&after[..end]));
            rest = &after[end + 1..];
        } else {
            return Err(format!("{element:?} has a lone }} (write }}}} for one)"));
        }
    }
    text.push_str(rest);
    if !text.is_empty() {
        out.push(Piece::Text(text));
    }
    Ok(out)
}

/// Checks a manifest-only action against its module's capabilities and
/// its own params.
pub fn check_run(spec: &ActionSpec, run: &ActionRun, manifest: &Manifest) -> Result<(), String> {
    let name = &spec.name;
    let (what, argv) = match run {
        ActionRun::Run(argv) => ("run", argv),
        ActionRun::Pane(argv) => ("pane", argv),
    };
    let Some(program) = argv.first() else {
        return Err(format!("{name}: {what} is empty"));
    };
    if program.is_empty() || program.contains(['{', '}']) {
        return Err(format!(
            "{name}: the program {program:?} must be a literal name"
        ));
    }
    if matches!(run, ActionRun::Pane(_)) && !manifest.allows_pane() {
        return Err(format!(
            "{name}: opens a terminal pane, which needs capability ui:pane"
        ));
    }
    if !manifest.allows_exec(program) {
        return Err(format!(
            "{name}: runs {program:?}, which needs capability exec:{program}"
        ));
    }
    for element in argv {
        for piece in pieces(element).map_err(|e| format!("{name}: {e}"))? {
            let Piece::Param(key) = piece else { continue };
            let Some(p) = spec.params.iter().find(|p| p.key == key) else {
                return Err(format!("{name}: {{{key}}} names no param"));
            };
            if matches!(p.kind(), ParamKind::ParamArgv | ParamKind::ParamLabels) {
                return Err(format!(
                    "{name}: {{{key}}} is a {} param, which is not one argv element",
                    kind_name(p.kind())
                ));
            }
            if !p.required && p.default.is_none() {
                return Err(format!(
                    "{name}: {{{key}}} names a param that may be missing: make it required or give it a default"
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_split_text_and_params() {
        assert_eq!(pieces("plain").unwrap(), [Piece::Text("plain".into())]);
        assert_eq!(pieces("").unwrap(), []);
        assert_eq!(
            pieces("--repo={repo}/x").unwrap(),
            [
                Piece::Text("--repo=".into()),
                Piece::Param("repo"),
                Piece::Text("/x".into())
            ]
        );
        assert_eq!(
            pieces("{{a}} {b}").unwrap(),
            [Piece::Text("{a} ".into()), Piece::Param("b")]
        );
        assert!(pieces("{a").is_err());
        assert!(pieces("a}").is_err());
    }
}
