//! Editing an agent's labels after it started (issue #99, ADR 0087): the
//! Edit Labels sheet's rows, what they change, and the sidebar chip that
//! filters by its label.

use std::collections::HashMap;

use fleet_client::names::NAME_LABEL;

/// Label keys the core keeps for itself (ADR 0025); fleetd refuses to set
/// or remove them.
pub const RESERVED_PREFIX: &str = "fleet.";

/// The key is shown in the Edit Labels sheet but not edited there: the
/// core's `fleet.*` labels, and the name (which Rename changes).
pub fn read_only(key: &str) -> bool {
    key == NAME_LABEL || key.starts_with(RESERVED_PREFIX)
}

/// The labels the sheet lists as editable rows, sorted by key.
pub fn editable_labels(labels: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut out: Vec<_> = labels
        .iter()
        .filter(|(k, _)| !read_only(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    out.sort();
    out
}

/// The labels the sheet shows read-only: the name first, then the
/// core's, sorted.
pub fn read_only_labels(labels: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut out: Vec<_> = labels
        .iter()
        .filter(|(k, _)| read_only(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    out.sort_by_key(|(k, _)| (k != NAME_LABEL, k.clone()));
    out
}

/// One `key=value` item, trimmed around the key and the value. The key
/// must not be empty or the core's; the value may be.
pub fn parse_label(item: &str) -> Result<(String, String), String> {
    let (k, v) = match item.split_once('=') {
        Some((k, v)) if !k.trim().is_empty() => (k.trim(), v.trim()),
        _ => return Err(format!("label {item:?}: expected key=value")),
    };
    if k.starts_with(RESERVED_PREFIX) {
        return Err(format!(
            "label {k:?}: {RESERVED_PREFIX}* labels are fleetd's"
        ));
    }
    Ok((k.to_owned(), v.to_owned()))
}

/// What a save asks fleetd for: one `SetLabels` (set, then remove).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelEdit {
    pub set: HashMap<String, String>,
    /// Sorted.
    pub remove: Vec<String>,
}

impl LabelEdit {
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.remove.is_empty()
    }
}

/// The change from the agent's labels `old` to the sheet's `rows`
/// (`key=value` each; blank rows are skipped): the labels added or
/// changed, and the editable ones no row keeps. A key given twice, the
/// name or a `fleet.*` key is an error. Read-only labels are never
/// removed.
pub fn label_edit<S: AsRef<str>>(
    old: &HashMap<String, String>,
    rows: &[S],
) -> Result<LabelEdit, String> {
    let mut new = HashMap::new();
    for row in rows.iter().map(|r| r.as_ref().trim()) {
        if row.is_empty() {
            continue;
        }
        let (k, v) = parse_label(row)?;
        if k == NAME_LABEL {
            return Err("change the name with Rename…".into());
        }
        if new.insert(k.clone(), v).is_some() {
            return Err(format!("label {k:?} is given twice"));
        }
    }
    let set = new
        .iter()
        .filter(|(k, v)| old.get(*k) != Some(*v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut remove: Vec<String> = old
        .keys()
        .filter(|k| !read_only(k) && !new.contains_key(*k))
        .cloned()
        .collect();
    remove.sort();
    Ok(LabelEdit { set, remove })
}

/// The sidebar filter after a click on the chip `key=value`: the chip's
/// word is added to the filter's words, or taken out if it is there
/// already (a second click undoes the first).
pub fn chip_filter(query: &str, key: &str, value: &str) -> String {
    toggle_word(query, &format!("{key}={value}"))
}

/// The sidebar filter after a click on a role chip (ADR 0135):
/// `role:<name>` added, or taken out on a second click.
pub fn role_chip_filter(query: &str, role: &str) -> String {
    toggle_word(query, &format!("role:{role}"))
}

/// What a sidebar chip stands for (ADR 0162): one of the agent's labels,
/// or its role (ADR 0135).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChipTarget {
    Label { key: String, value: String },
    Role(String),
}

impl ChipTarget {
    /// The chip's filter word: `key=value`, or `role:<name>`.
    pub fn word(&self) -> String {
        match self {
            ChipTarget::Label { key, value } => format!("{key}={value}"),
            ChipTarget::Role(role) => format!("role:{role}"),
        }
    }

    /// The sidebar filter after filtering by the chip: its word added, or
    /// taken out if there ([`chip_filter`], [`role_chip_filter`]).
    pub fn filter(&self, query: &str) -> String {
        match self {
            ChipTarget::Label { key, value } => chip_filter(query, key, value),
            ChipTarget::Role(role) => role_chip_filter(query, role),
        }
    }

    /// The chip's tooltip: its word, and how to filter by it.
    pub fn tip(&self) -> String {
        format!("{} — ⌥-click to filter", self.word())
    }
}

/// A line of a chip's right-click menu (ADR 0162).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipMenuItem {
    /// Toggle the chip's word in the sidebar filter (as ⌥-click).
    Filter,
    /// The chip's word to the clipboard.
    Copy,
}

/// A chip's menu, in order.
pub const CHIP_MENU: [ChipMenuItem; 2] = [ChipMenuItem::Filter, ChipMenuItem::Copy];

impl ChipMenuItem {
    pub fn title(self, target: &ChipTarget) -> String {
        match self {
            ChipMenuItem::Filter => format!("Filter by {}", target.word()),
            ChipMenuItem::Copy => format!("Copy {}", target.word()),
        }
    }
}

/// Columns a chip takes beyond its text (its padding and the gap).
pub const CHIP_PAD: usize = 2;

/// How many chips of text lengths `lens` (in columns) are shown on one
/// line of `budget` columns: all if they fit, else as many as fit beside
/// a "+N" chip for the rest (ADR 0162).
pub fn chips_that_fit(lens: &[usize], budget: usize) -> usize {
    let cost = |l: usize| l + CHIP_PAD;
    if lens.iter().map(|l| cost(*l)).sum::<usize>() <= budget {
        return lens.len();
    }
    let mut used = 0;
    for (i, l) in lens.iter().enumerate() {
        let plus = cost(format!("+{}", lens.len() - i - 1).len());
        if used + cost(*l) + plus > budget {
            return i;
        }
        used += cost(*l);
    }
    lens.len()
}

/// `token` added to `query`'s words, or taken out if there (any case).
fn toggle_word(query: &str, token: &str) -> String {
    let words: Vec<&str> = query.split_whitespace().collect();
    let lower = token.to_lowercase();
    let kept: Vec<&str> = words
        .iter()
        .copied()
        .filter(|w| w.to_lowercase() != lower)
        .collect();
    if kept.len() == words.len() {
        let mut out = kept;
        out.push(token);
        out.join(" ")
    } else {
        kept.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chip_names_its_word_filters_by_it_and_says_how() {
        let label = ChipTarget::Label {
            key: "team".into(),
            value: "core".into(),
        };
        let role = ChipTarget::Role("coder".into());
        assert_eq!(label.word(), "team=core");
        assert_eq!(role.word(), "role:coder");
        assert_eq!(label.filter("x"), "x team=core");
        assert_eq!(label.filter("x team=core"), "x");
        assert_eq!(role.filter(""), "role:coder");
        assert_eq!(label.tip(), "team=core — ⌥-click to filter");
        assert_eq!(ChipMenuItem::Filter.title(&label), "Filter by team=core");
        assert_eq!(ChipMenuItem::Copy.title(&role), "Copy role:coder");
        assert_eq!(CHIP_MENU, [ChipMenuItem::Filter, ChipMenuItem::Copy]);
    }

    #[test]
    fn chips_fit_on_one_line_then_plus_n() {
        // All fit: all shown, no +N.
        assert_eq!(chips_that_fit(&[3, 4], 20), 2);
        assert_eq!(chips_that_fit(&[], 20), 0);
        // Ten chips of 5 in 30 columns: as many as fit beside "+N".
        let ten = [5; 10];
        let n = chips_that_fit(&ten, 30);
        assert!(n < 10);
        let used: usize = ten[..n].iter().map(|l| l + CHIP_PAD).sum();
        let plus = format!("+{}", 10 - n).len() + CHIP_PAD;
        assert!(used + plus <= 30, "{n}");
        assert!(
            used + ten[n] + CHIP_PAD + plus > 30,
            "{n}: one more would fit"
        );
        // A chip wider than the line still leaves room for +N.
        assert_eq!(chips_that_fit(&[100, 3], 30), 0);
    }

    fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn the_sheet_splits_editable_and_read_only_labels() {
        let l = labels(&[
            ("role", "reviewer"),
            ("name", "otter"),
            ("fleet.parent", "3"),
            ("project", "fleetd"),
            ("fleet.depth", "1"),
        ]);
        assert_eq!(
            editable_labels(&l),
            [
                ("project".to_owned(), "fleetd".to_owned()),
                ("role".to_owned(), "reviewer".to_owned())
            ]
        );
        let ro: Vec<_> = read_only_labels(&l).into_iter().map(|(k, _)| k).collect();
        assert_eq!(ro, ["name", "fleet.depth", "fleet.parent"]);
    }

    #[test]
    fn parse_label_trims_and_refuses_the_cores_keys() {
        assert_eq!(
            parse_label(" role = reviewer "),
            Ok(("role".into(), "reviewer".into()))
        );
        assert_eq!(parse_label("k="), Ok(("k".into(), String::new())));
        assert_eq!(parse_label("k=a=b"), Ok(("k".into(), "a=b".into())));
        assert!(parse_label("role").is_err());
        assert!(parse_label(" =x").is_err());
        assert!(parse_label("fleet.parent=1").is_err());
    }

    #[test]
    fn label_edit_sets_what_changed_and_removes_what_went() {
        let old = labels(&[
            ("role", "coder"),
            ("team", "core"),
            ("gone", "x"),
            ("name", "otter"),
            ("fleet.parent", "3"),
        ]);
        let e = label_edit(&old, &["role=reviewer", "team=core", "", "new=1"]).unwrap();
        assert_eq!(e.set, labels(&[("role", "reviewer"), ("new", "1")]));
        // Neither the name nor the core's labels are removed.
        assert_eq!(e.remove, ["gone"]);
        // Nothing changed: nothing to send.
        let same = label_edit(&old, &["gone=x", "team=core", "role=coder"]).unwrap();
        assert!(same.is_empty());
    }

    #[test]
    fn label_edit_refuses_bad_rows() {
        let old = HashMap::new();
        assert!(label_edit(&old, &["role"]).is_err());
        assert!(label_edit(&old, &["name=x"]).is_err());
        assert!(label_edit(&old, &["fleet.depth=2"]).is_err());
        let twice = label_edit(&old, &["a=1", " a = 2"]).unwrap_err();
        assert!(twice.contains("twice"), "{twice}");
    }

    #[test]
    fn a_role_chip_toggles_role_in_the_filter() {
        assert_eq!(role_chip_filter("", "coder"), "role:coder");
        assert_eq!(role_chip_filter("x role:Coder", "coder"), "x");
    }

    #[test]
    fn a_chip_adds_its_label_to_the_filter_and_a_second_click_takes_it_out() {
        assert_eq!(chip_filter("", "role", "reviewer"), "role=reviewer");
        assert_eq!(
            chip_filter("claude", "role", "reviewer"),
            "claude role=reviewer"
        );
        assert_eq!(
            chip_filter("claude Role=Reviewer", "role", "reviewer"),
            "claude"
        );
        assert_eq!(chip_filter("  role=reviewer  ", "role", "reviewer"), "");
    }
}
