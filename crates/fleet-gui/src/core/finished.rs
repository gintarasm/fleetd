//! Finished agents (issue #317, ADR 0194): how an ended agent finished,
//! whether it folds out of the sidebar tree into the group's Finished
//! list, and that list's entries. Plain data, no gpui.

use std::collections::{HashMap, HashSet};

use fleet_client::tree::Tree;
use fleet_proto::{AgentState, ReportedState};

use super::session::AgentRow;
use super::sidebar::ended;
use super::status::is_shell;

/// How long a finished agent stays in the Finished list.
pub const KEEP_MS: i64 = 24 * 60 * 60 * 1000;

/// The most entries the Finished list of a group shows (top-level ones;
/// their finished helpers come with them).
pub const KEEP_ENTRIES: usize = 50;

/// How an ended agent finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    /// It reported done (`fleet report done`), whatever its exit code: an
    /// `ends_on_done` role is stopped by fleetd with code 1 (ADR 0175). A
    /// shell that exited 0 too.
    Clean,
    /// It exited 0 without a done report: it may have produced nothing.
    Unreported,
    /// It reported an error, exited non-zero without a done report, or is
    /// lost.
    Failed,
}

impl Finish {
    /// Words for the badge's tooltip and the toast.
    pub fn label(self) -> &'static str {
        match self {
            Finish::Clean => "Done",
            Finish::Unreported => "Ended without a report",
            Finish::Failed => "Failed",
        }
    }
}

/// How `row` finished; `None` while it runs.
pub fn finish_of(row: &AgentRow) -> Option<Finish> {
    if !ended(row) {
        return None;
    }
    let info = &row.info;
    if info.state() == AgentState::Lost {
        return Some(Finish::Failed);
    }
    let reported = info
        .reported
        .as_ref()
        .map(|r| r.state())
        .filter(|s| *s != ReportedState::Unspecified);
    Some(match (reported, info.exit_code) {
        (Some(ReportedState::ReportedDone), _) => Finish::Clean,
        (Some(ReportedState::ReportedError), _) => Finish::Failed,
        (_, Some(0)) if is_shell(info) => Finish::Clean,
        (_, Some(0)) => Finish::Unreported,
        _ => Finish::Failed,
    })
}

/// The `[gui]` settings that shape finished agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FinishedPrefs {
    /// `fold_finished`: finished agents leave the tree for the Finished
    /// list. Off: every agent keeps its row, as before.
    pub fold: bool,
    /// `keep_failed`: a failed or unreported finish keeps its row, badged,
    /// until dismissed. Off: it folds like a clean one.
    pub keep_failed: bool,
}

impl Default for FinishedPrefs {
    fn default() -> Self {
        FinishedPrefs {
            fold: true,
            keep_failed: true,
        }
    }
}

/// Whether a finish keeps its row (badged) until dismissed.
pub fn badged(finish: Finish, dismissed: bool, prefs: FinishedPrefs) -> bool {
    finish != Finish::Clean && prefs.keep_failed && !dismissed
}

/// What folds out of the tree, over every agent shown (not one sidebar
/// group: a worktree child sits in another group than its supervisor),
/// with the tree and rows the Finished lists are built from.
pub struct Folds<'a> {
    tree: Tree,
    rows: HashMap<u64, &'a AgentRow>,
    /// The folded agents: ended, not [`badged`], with no running agent
    /// and no badged one below them (a parent stays while its subtree has
    /// something to show).
    pub gone: HashSet<u64>,
}

impl<'a> Folds<'a> {
    /// Folds over `rows`; nothing folds when `prefs.fold` is off.
    pub fn of(
        rows: &'a [AgentRow],
        dismissed: &dyn Fn(u64) -> bool,
        prefs: FinishedPrefs,
    ) -> Folds<'a> {
        if !prefs.fold || !rows.iter().any(ended) {
            return Folds::with(rows, HashSet::new());
        }
        let mut folds = Folds::with(rows, HashSet::new());
        let quiet = |id: u64| {
            folds
                .rows
                .get(&id)
                .and_then(|r| finish_of(r))
                .is_some_and(|f| !badged(f, dismissed(id), prefs))
        };
        // Pre-order, then children before parents: one pass, no walk
        // per row.
        let mut order: Vec<u64> = Vec::with_capacity(rows.len());
        let mut stack: Vec<u64> = folds.tree.roots().iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            order.push(id);
            stack.extend(folds.tree.children(id).iter().rev());
        }
        let mut gone = HashSet::new();
        for &id in order.iter().rev() {
            if quiet(id) && folds.tree.children(id).iter().all(|k| gone.contains(k)) {
                gone.insert(id);
            }
        }
        folds.gone = gone;
        folds
    }

    /// `gone` over `rows`, as given.
    pub fn with(rows: &'a [AgentRow], gone: HashSet<u64>) -> Folds<'a> {
        let mut by_id: Vec<&AgentRow> = rows.iter().collect();
        by_id.sort_by_key(|r| r.info.id);
        Folds {
            tree: Tree::of(by_id.iter().map(|r| &r.info)),
            rows: rows.iter().map(|r| (r.info.id, r)).collect(),
            gone,
        }
    }

    /// A top entry's owner: the live agent that spawned it, if listed.
    pub fn owner(&self, top: u64) -> Option<u64> {
        self.tree.parent(top)
    }

    /// The top entries (folded agents whose parent is not folded), kept
    /// by retention: ended within [`KEEP_MS`] of `now_ms`, the newest
    /// [`KEEP_ENTRIES`] of those `here` accepts, newest first.
    fn tops(&self, here: &dyn Fn(u64) -> bool, now_ms: i64) -> Vec<&'a AgentRow> {
        let mut tops: Vec<&AgentRow> = self
            .gone
            .iter()
            .filter(|id| {
                self.tree
                    .parent(**id)
                    .is_none_or(|p| !self.gone.contains(&p))
            })
            .filter(|id| here(**id))
            .filter_map(|id| self.rows.get(id).copied())
            .filter(|r| now_ms - ended_at(r) <= KEEP_MS)
            .collect();
        tops.sort_by_key(|r| (std::cmp::Reverse(ended_at(r)), std::cmp::Reverse(r.info.id)));
        tops.truncate(KEEP_ENTRIES);
        tops
    }

    /// The Finished list of the tops `here` accepts (a sidebar group's:
    /// those whose owner is in it, or that have none and are in it). Each
    /// top's folded descendants come under it, folded unless `chosen`
    /// opened it (the tree's choices, ADR 0192). Without `entries` (the
    /// list is closed) only the count is made: nothing is cloned.
    pub fn list(
        &self,
        here: &dyn Fn(u64) -> bool,
        now_ms: i64,
        chosen: &HashMap<u64, bool>,
        entries: bool,
    ) -> FinishedList {
        let mut list = FinishedList::default();
        if self.gone.is_empty() {
            return list;
        }
        for top in self.tops(here, now_ms) {
            let below = self.tree.descendants(top.info.id).len();
            list.count += 1 + below;
            if !entries {
                continue;
            }
            let owner = self.owner(top.info.id);
            let mut out = Vec::new();
            let mut stack = vec![(top.info.id, 0usize)];
            while let Some((id, depth)) = stack.pop() {
                let kids = self.tree.children(id);
                let open = chosen.get(&id).copied().unwrap_or(false);
                let row = self.rows[&id];
                out.push(FinishedEntry {
                    row: row.clone(),
                    finish: finish_of(row).unwrap_or(Finish::Clean),
                    depth,
                    children: kids.len(),
                    open,
                });
                if open {
                    stack.extend(kids.iter().rev().map(|&k| (k, depth + 1)));
                }
            }
            match list.owners.iter_mut().find(|(o, _)| *o == owner) {
                Some((_, e)) => e.extend(out),
                None => list.owners.push((owner, out)),
            }
        }
        list
    }

    /// How many of each live agent's children folded away and are still
    /// within [`KEEP_MS`]: the count its graph card shows (ADR 0194).
    pub fn finished_children(&self, now_ms: i64) -> HashMap<u64, usize> {
        let mut out = HashMap::new();
        for top in self.tops(&|_| true, now_ms) {
            if let Some(p) = self.owner(top.info.id) {
                *out.entry(p).or_insert(0) += 1;
            }
        }
        out
    }
}

/// The agents of `rows` that fold ([`Folds::of`]).
pub fn folded(
    rows: &[AgentRow],
    dismissed: &dyn Fn(u64) -> bool,
    prefs: FinishedPrefs,
) -> HashSet<u64> {
    Folds::of(rows, dismissed, prefs).gone
}

/// One line of the Finished list.
#[derive(Clone, Debug, PartialEq)]
pub struct FinishedEntry {
    pub row: AgentRow,
    pub finish: Finish,
    /// 0 for a top entry; its finished helpers are 1, and so on.
    pub depth: usize,
    /// Finished agents under it, shown or not.
    pub children: usize,
    pub open: bool,
}

/// The Finished list of one sidebar group (ADR 0194): the folded agents,
/// each under the live agent that spawned it (its owner), newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FinishedList {
    /// Every folded agent kept (within [`KEEP_MS`] and [`KEEP_ENTRIES`]),
    /// drawn or not.
    pub count: usize,
    /// By owner: the nearest ancestor still in the tree (`None`: none).
    pub owners: Vec<(Option<u64>, Vec<FinishedEntry>)>,
}

/// When `row` ended, for the list's order and retention: its exit time,
/// else its start (a lost agent, an old node).
fn ended_at(row: &AgentRow) -> i64 {
    row.info.exited_unix_ms.unwrap_or(row.info.created_unix_ms)
}

/// The whole Finished list of `rows`, given what folds ([`Folds::list`]).
pub fn finished_list(
    rows: &[AgentRow],
    gone: &HashSet<u64>,
    now_ms: i64,
    chosen: &HashMap<u64, bool>,
) -> FinishedList {
    Folds::with(rows, gone.clone()).list(&|_| true, now_ms, chosen, true)
}

/// The first web link in `text` (a report note such as "PR: https://…"),
/// for the Finished list's clickable result.
pub fn first_link(text: &str) -> Option<&str> {
    text.split_whitespace()
        .map(|w| w.trim_end_matches(['.', ',', ';', ')', ']']))
        .find(|w| w.starts_with("https://") || w.starts_with("http://"))
}

/// A link as the Finished list shows it, short enough to tell apart: a
/// GitHub pull request or issue as `repo#N`, else the host and the last
/// part of the path.
pub fn link_label(url: &str) -> String {
    let bare = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .trim_end_matches('/');
    let parts: Vec<&str> = bare.split('/').collect();
    match parts.as_slice() {
        ["github.com", _, repo, "pull" | "issues", n] => format!("{repo}#{n}"),
        [host, _, .., last] => format!("{host}/…/{last}"),
        _ => bare.to_owned(),
    }
}

/// `note` without `url` (shown on its own as a link) and without the
/// "PR:" that only introduced it.
pub fn note_without(note: &str, url: &str) -> String {
    let rest: Vec<&str> = note
        .split_whitespace()
        // The link's own word, whatever punctuation trails it.
        .filter(|w| {
            !w.strip_prefix(url)
                .is_some_and(|tail| tail.chars().all(|c| ".,;)]".contains(c)))
        })
        .filter(|w| !w.eq_ignore_ascii_case("PR:"))
        .collect();
    rest.join(" ")
}

/// The note a finished agent left: its last report's message.
pub fn result_note(row: &AgentRow) -> &str {
    row.info.reported.as_ref().map_or("", |r| r.message.trim())
}

/// How long ago `row` ended, in its largest unit: "42s ago", "3m ago",
/// "2h ago", "1d ago".
pub fn ago(row: &AgentRow, now_ms: i64) -> String {
    let secs = (now_ms - ended_at(row)).max(0) / 1000;
    let text = match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    };
    format!("{text} ago")
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_proto::{AgentInfo, Reported};

    const HOUR: i64 = 60 * 60 * 1000;
    const NOW: i64 = 100 * HOUR;

    fn row(id: u64, parent: Option<u64>) -> AgentRow {
        let mut info = AgentInfo {
            id,
            created_unix_ms: id as i64,
            ..Default::default()
        };
        info.set_state(AgentState::Running);
        if let Some(p) = parent {
            info.labels.insert("fleet.parent".into(), p.to_string());
        }
        AgentRow {
            info,
            last_line: String::new(),
            last_output_unix_ms: None,
        }
    }

    fn report(mut r: AgentRow, state: ReportedState, note: &str) -> AgentRow {
        r.info.reported = Some(Reported {
            state: state.into(),
            message: note.into(),
            at_unix_ms: 1,
            question: None,
        });
        r
    }

    fn exit(mut r: AgentRow, code: i32, at: i64) -> AgentRow {
        r.info.set_state(AgentState::Exited);
        r.info.exit_code = Some(code);
        r.info.exited_unix_ms = Some(at);
        r
    }

    fn done(id: u64, parent: Option<u64>, at: i64) -> AgentRow {
        // As fleetd stops an ends_on_done agent: code 1 (ADR 0175).
        exit(
            report(
                row(id, parent),
                ReportedState::ReportedDone,
                "PR: https://x/pull/1",
            ),
            1,
            at,
        )
    }

    fn none(_: u64) -> bool {
        false
    }

    fn sorted(set: &HashSet<u64>) -> Vec<u64> {
        let mut v: Vec<u64> = set.iter().copied().collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn a_done_report_is_clean_whatever_the_code_and_the_rest_is_badged() {
        assert_eq!(finish_of(&row(1, None)), None);
        assert_eq!(finish_of(&done(1, None, 0)), Some(Finish::Clean));
        assert_eq!(
            finish_of(&exit(row(1, None), 0, 0)),
            Some(Finish::Unreported)
        );
        assert_eq!(finish_of(&exit(row(1, None), 2, 0)), Some(Finish::Failed));
        let error = exit(report(row(1, None), ReportedState::ReportedError, ""), 0, 0);
        assert_eq!(finish_of(&error), Some(Finish::Failed));
        let mut lost = done(1, None, 0);
        lost.info.set_state(AgentState::Lost);
        assert_eq!(finish_of(&lost), Some(Finish::Failed));
        let mut shell = exit(row(1, None), 0, 0);
        shell.info.labels.insert("kind".into(), "shell".into());
        assert_eq!(finish_of(&shell), Some(Finish::Clean));
    }

    #[test]
    fn clean_finishes_fold_unless_something_below_runs_or_is_badged() {
        let rows = [
            row(1, None),
            done(2, Some(1), NOW),
            done(3, Some(2), NOW),
            // A done parent of a running helper stays.
            done(4, Some(1), NOW),
            row(5, Some(4)),
            // A done parent of a failed helper stays, and so does the failure.
            done(6, Some(1), NOW),
            exit(row(7, Some(6)), 2, NOW),
        ];
        let prefs = FinishedPrefs::default();
        assert_eq!(sorted(&folded(&rows, &none, prefs)), [2, 3]);
        // Dismissed, the failure folds, and its parent with it.
        assert_eq!(sorted(&folded(&rows, &|id| id == 7, prefs)), [2, 3, 6, 7]);
        // Not keeping failures: the same.
        let loose = FinishedPrefs {
            keep_failed: false,
            ..prefs
        };
        assert_eq!(sorted(&folded(&rows, &none, loose)), [2, 3, 6, 7]);
        // Folding off: nothing.
        let off = FinishedPrefs {
            fold: false,
            ..prefs
        };
        assert!(folded(&rows, &none, off).is_empty());
    }

    #[test]
    fn the_list_groups_by_owner_newest_first_with_helpers_under_their_task() {
        let rows = [
            row(1, None),
            done(2, Some(1), NOW - 3 * HOUR),
            done(3, Some(2), NOW - 3 * HOUR),
            done(4, Some(1), NOW - HOUR),
            done(9, None, NOW - 2 * HOUR),
        ];
        let gone = folded(&rows, &none, FinishedPrefs::default());
        let list = finished_list(&rows, &gone, NOW, &HashMap::new());
        assert_eq!(list.count, 4);
        type Shape = Vec<(Option<u64>, Vec<(u64, usize, usize)>)>;
        let shape: Shape = list
            .owners
            .iter()
            .map(|(o, es)| {
                (
                    *o,
                    es.iter()
                        .map(|e| (e.row.info.id, e.depth, e.children))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                (Some(1), vec![(4, 0, 0), (2, 0, 1)]),
                (None, vec![(9, 0, 0)]),
            ]
        );
        // Opened, the finished helper shows under its task agent.
        let chosen: HashMap<u64, bool> = [(2, true)].into();
        let list = finished_list(&rows, &gone, NOW, &chosen);
        let ids: Vec<(u64, usize)> = list.owners[0]
            .1
            .iter()
            .map(|e| (e.row.info.id, e.depth))
            .collect();
        assert_eq!(ids, [(4, 0), (2, 0), (3, 1)]);
        assert_eq!(list.count, 4);
    }

    #[test]
    fn old_and_surplus_entries_age_out_of_the_list() {
        let mut rows = vec![done(1, None, NOW - 25 * HOUR)];
        rows.extend((10..10 + KEEP_ENTRIES as u64 + 5).map(|id| done(id, None, NOW - id as i64)));
        let gone = folded(&rows, &none, FinishedPrefs::default());
        let list = finished_list(&rows, &gone, NOW, &HashMap::new());
        assert_eq!(list.count, KEEP_ENTRIES);
        let first = &list.owners[0].1;
        assert_eq!(first[0].row.info.id, 10, "newest first");
        assert!(first.iter().all(|e| e.row.info.id != 1), "a day old");
    }

    #[test]
    fn notes_links_and_ages() {
        assert_eq!(
            first_link("PR: https://github.com/o/r/pull/3, CI green."),
            Some("https://github.com/o/r/pull/3")
        );
        assert_eq!(first_link("no link"), None);
        let r = done(1, None, NOW - 2 * HOUR - 5);
        assert_eq!(result_note(&r), "PR: https://x/pull/1");
        assert_eq!(ago(&r, NOW), "2h ago");
        assert_eq!(ago(&done(1, None, NOW - 42_000), NOW), "42s ago");
    }

    #[test]
    fn a_link_is_shown_short_and_the_rest_of_the_note_kept() {
        let pr = "https://github.com/o/fleetd/pull/408";
        assert_eq!(link_label(pr), "fleetd#408");
        assert_eq!(link_label("https://github.com/o/r/issues/7/"), "r#7");
        assert_eq!(
            link_label("https://ci.example.com/a/b/run-12"),
            "ci.example.com/…/run-12"
        );
        assert_eq!(link_label("http://example.com/x"), "example.com/x");
        let note = format!("PR: {pr} ready; CI pass");
        assert_eq!(note_without(&note, pr), "ready; CI pass");
        assert_eq!(note_without(&format!("PR: {pr}"), pr), "");
        assert_eq!(note_without(&format!("opened {pr}."), pr), "opened");
    }
}
