//! The sidebar's tree (ADR 0074, spec §6; guides, folding and bubbled
//! status, ADR 0192): rows nested under the agent that spawned them
//! (`fleet.parent`, via `fleet_client::tree`), the disclosure of parents,
//! the tree guides each row draws, and what Clear exited removes once
//! agents have children. Plain data, no gpui.

use std::collections::{HashMap, HashSet};

use fleet_client::tree::{Tree, parent_of};

use super::session::AgentRow;
use super::sidebar::ended;
use super::status::AgentStatus;

/// A root with more children than this starts collapsed.
pub const COLLAPSE_OVER: usize = 3;

/// Rows this deep are helpers (a task agent's code-reviewer, pr-watcher…,
/// under a supervisor's task agent): drawn on one compact line, and their
/// parent starts folded (ADR 0192).
pub const HELPER_DEPTH: usize = 2;

/// A row's disclosure triangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disclosure {
    /// No children: no triangle.
    Leaf,
    Open,
    Closed,
}

/// How a row sits in the tree; parallel to the rows of a group. Plain
/// `Copy` data: the guides are a bit set, not a list, so a frame's layout
/// allocates nothing per row (#227).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowLayout {
    /// Roots are 0.
    pub depth: usize,
    pub disclosure: Disclosure,
    /// Children under this row (as filtered), shown or not.
    pub children: usize,
    /// Drawn only because a row under it matches the filter.
    pub context: bool,
    /// The last of its siblings as drawn: its elbow ends the parent's
    /// guide (└) instead of passing on (├). False for a root.
    pub last: bool,
    /// The guide levels that pass by this row: bit `l` is set when the
    /// line under the ancestor at depth `l` goes on below this row (that
    /// ancestor has more children after this row's branch). Levels from
    /// `depth - 1` up are never set (the row's own elbow is `last`).
    pub guides: u64,
    /// While its children are folded: the most urgent status below it
    /// ([`urgency`]), so a waiting or failed helper shows on its parent.
    pub folded: Option<AgentStatus>,
}

impl RowLayout {
    pub const FLAT: RowLayout = RowLayout {
        depth: 0,
        disclosure: Disclosure::Leaf,
        children: 0,
        context: false,
        last: false,
        guides: 0,
        folded: None,
    };

    /// A helper's row: one compact line (ADR 0192).
    pub fn compact(&self) -> bool {
        self.depth >= HELPER_DEPTH
    }

    /// Whether the guide at `level` passes by this row.
    pub fn guide_at(&self, level: usize) -> bool {
        level < 64 && self.guides & (1 << level) != 0
    }
}

/// How much a status asks for the user, for what a folded parent shows:
/// needs you, then failed, working, waiting (calm, ADR 0195), idle, done.
pub fn urgency(status: AgentStatus) -> u8 {
    match status {
        AgentStatus::NeedsYou => 5,
        AgentStatus::Failed => 4,
        AgentStatus::Working => 3,
        AgentStatus::Waiting => 2,
        AgentStatus::Idle => 1,
        AgentStatus::Done => 0,
    }
}

/// The more urgent of two statuses.
fn more_urgent(a: Option<AgentStatus>, b: Option<AgentStatus>) -> Option<AgentStatus> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if urgency(y) > urgency(x) { y } else { x }),
        (x, None) => x,
        (None, y) => y,
    }
}

/// Whether a parent at `depth` with `children` shows them: what the user
/// chose (kept across launches, ADR 0192), else a root is open up to
/// [`COLLAPSE_OVER`] children and a deeper parent (its children are
/// helpers) is folded. Never from a status: a fold that opened and closed
/// as a guessed status flickers would move the rows under the pointer.
pub fn is_open(id: u64, children: usize, depth: usize, chosen: &HashMap<u64, bool>) -> bool {
    chosen
        .get(&id)
        .copied()
        .unwrap_or(depth == 0 && children <= COLLAPSE_OVER)
}

/// Opens or folds `id`'s children: the opposite of `open_now`, what is
/// drawn.
pub fn toggle_disclosure(chosen: &mut HashMap<u64, bool>, id: u64, open_now: bool) {
    chosen.insert(id, !open_now);
}

/// One row on the walk: its id, depth, guides and whether it is the last
/// of its siblings.
#[derive(Clone, Copy)]
struct Step {
    id: u64,
    depth: usize,
    guides: u64,
    last: bool,
}

/// `rows` (one group, in the order roots should appear) arranged as a
/// tree: each row's children under it, by id. A parent outside the group
/// makes a row a root here. Returns the rows to draw with their layouts.
///
/// Without `filtering`, every row is kept and collapsed parents hide their
/// children. With it, only rows `matched` accepts and their ancestors are
/// kept, every branch is open, and ancestors that do not match are marked
/// [`RowLayout::context`]. `statuses` give what a folded parent bubbles up.
pub fn arrange(
    rows: &[AgentRow],
    matched: &dyn Fn(&AgentRow) -> bool,
    filtering: bool,
    chosen: &HashMap<u64, bool>,
    statuses: &HashMap<u64, AgentStatus>,
) -> (Vec<AgentRow>, Vec<RowLayout>) {
    arrange_except(rows, &HashSet::new(), matched, filtering, chosen, statuses)
}

/// [`arrange`] leaving out the rows in `except` (finished agents folded
/// into the Finished list, ADR 0194) without copying the rest. A left-out
/// row's live descendants never exist (it folds only with all of them).
pub fn arrange_except(
    rows: &[AgentRow],
    except: &HashSet<u64>,
    matched: &dyn Fn(&AgentRow) -> bool,
    filtering: bool,
    chosen: &HashMap<u64, bool>,
    statuses: &HashMap<u64, AgentStatus>,
) -> (Vec<AgentRow>, Vec<RowLayout>) {
    let mut by_id: Vec<&AgentRow> = rows.iter().collect();
    by_id.sort_by_key(|r| r.info.id);
    let tree = Tree::of(by_id.iter().map(|r| &r.info));
    let row_of: HashMap<u64, &AgentRow> = rows.iter().map(|r| (r.info.id, r)).collect();
    let hits: HashSet<u64> = rows
        .iter()
        .filter(|r| matched(r))
        .map(|r| r.info.id)
        .collect();
    let mut keep: HashSet<u64> = HashSet::new();
    if filtering {
        for &h in &hits {
            keep.insert(h);
            keep.extend(tree.ancestors(h));
        }
    } else {
        keep.extend(row_of.keys().filter(|id| !except.contains(id)));
    }
    let mut out = (Vec::new(), Vec::new());
    // One scratch stack for every walk below a folded parent.
    let mut scratch: Vec<u64> = Vec::new();
    let mut below = |id: u64| -> Option<AgentStatus> {
        scratch.clear();
        scratch.extend(tree.children(id).iter().filter(|k| keep.contains(k)));
        let mut worst = None;
        while let Some(n) = scratch.pop() {
            worst = more_urgent(worst, statuses.get(&n).copied());
            scratch.extend(tree.children(n).iter().filter(|k| keep.contains(k)));
        }
        worst
    };
    // Depth-first, each root's turn in `rows` order.
    let mut stack: Vec<Step> = rows
        .iter()
        .map(|r| r.info.id)
        .filter(|id| tree.parent(*id).is_none() && keep.contains(id))
        .map(|id| Step {
            id,
            depth: 0,
            guides: 0,
            last: false,
        })
        .rev()
        .collect();
    while let Some(step) = stack.pop() {
        let Step {
            id,
            depth,
            guides,
            last,
        } = step;
        let kids = tree.children(id).iter().filter(|k| keep.contains(k));
        let n = kids.clone().count();
        let open = filtering || is_open(id, n, depth, chosen);
        // Only a folded parent shows what is below it.
        let worst = if n == 0 || open { None } else { below(id) };
        out.0.push(row_of[&id].clone());
        out.1.push(RowLayout {
            depth,
            disclosure: match (n == 0, open) {
                (true, _) => Disclosure::Leaf,
                (false, true) => Disclosure::Open,
                (false, false) => Disclosure::Closed,
            },
            children: n,
            context: filtering && !hits.contains(&id),
            last,
            guides,
            folded: worst,
        });
        if open {
            // This row's own line goes on past its children when it has
            // later siblings.
            let passing = match depth {
                0 => guides,
                d if d <= 64 && !last => guides | (1 << (d - 1)),
                _ => guides,
            };
            let at = stack.len();
            stack.extend(kids.enumerate().map(|(i, &k)| Step {
                id: k,
                depth: depth + 1,
                guides: passing,
                last: i + 1 == n,
            }));
            stack[at..].reverse();
        }
    }
    out
}

/// What Clear exited removes: every ended agent with no running agent
/// below it. An ended parent stays while a descendant still runs.
pub fn removable_ended(rows: &[AgentRow]) -> Vec<u64> {
    let tree = Tree::of(rows.iter().map(|r| &r.info));
    let row_of: HashMap<u64, &AgentRow> = rows.iter().map(|r| (r.info.id, r)).collect();
    rows.iter()
        .filter(|r| ended(r))
        .filter(|r| tree.descendants(r.info.id).iter().all(|d| ended(row_of[d])))
        .map(|r| r.info.id)
        .collect()
}

/// The parent a row's label names, whether or not it is listed.
pub fn parent(row: &AgentRow) -> Option<u64> {
    parent_of(&row.info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_proto::AgentState;

    fn row(id: u64, parent: Option<u64>, state: AgentState) -> AgentRow {
        let mut info = fleet_proto::AgentInfo {
            id,
            ..Default::default()
        };
        info.set_state(state);
        if let Some(p) = parent {
            info.labels.insert("fleet.parent".into(), p.to_string());
        }
        AgentRow {
            info,
            last_line: String::new(),
            last_output_unix_ms: None,
        }
    }

    fn run(id: u64, parent: Option<u64>) -> AgentRow {
        row(id, parent, AgentState::Running)
    }

    fn ids(rows: &[AgentRow]) -> Vec<u64> {
        rows.iter().map(|r| r.info.id).collect()
    }

    fn all(_: &AgentRow) -> bool {
        true
    }

    #[test]
    fn children_follow_their_parent_by_id_and_roots_keep_the_order_given() {
        let rows = [run(9, None), run(3, Some(1)), run(1, None), run(2, Some(1))];
        let (out, layout) = arrange(&rows, &all, false, &HashMap::new(), &HashMap::new());
        assert_eq!(ids(&out), [9, 1, 2, 3]);
        let depth: Vec<usize> = layout.iter().map(|l| l.depth).collect();
        assert_eq!(depth, [0, 0, 1, 1]);
        assert_eq!(layout[1].disclosure, Disclosure::Open);
        assert_eq!(layout[1].children, 2);
        assert_eq!(layout[0].disclosure, Disclosure::Leaf);
    }

    #[test]
    fn a_parent_missing_from_the_group_makes_a_root() {
        let rows = [run(5, Some(99)), run(6, Some(5))];
        let (out, layout) = arrange(&rows, &all, false, &HashMap::new(), &HashMap::new());
        assert_eq!(ids(&out), [5, 6]);
        assert_eq!(layout[0].depth, 0);
        assert_eq!(layout[1].depth, 1);
    }

    #[test]
    fn more_than_three_children_start_collapsed_until_toggled() {
        let mut rows = vec![run(1, None)];
        rows.extend((2..=4).map(|i| run(i, Some(1))));
        let (out, _) = arrange(&rows, &all, false, &HashMap::new(), &HashMap::new());
        assert_eq!(out.len(), 4, "three children are shown");
        rows.push(run(5, Some(1)));
        let mut chosen = HashMap::new();
        let (out, layout) = arrange(&rows, &all, false, &chosen, &HashMap::new());
        assert_eq!(ids(&out), [1]);
        assert_eq!(layout[0].disclosure, Disclosure::Closed);
        assert_eq!(layout[0].children, 4);
        toggle_disclosure(&mut chosen, 1, false);
        let (out, _) = arrange(&rows, &all, false, &chosen, &HashMap::new());
        assert_eq!(out.len(), 5);
        toggle_disclosure(&mut chosen, 1, true);
        assert_eq!(
            arrange(&rows, &all, false, &chosen, &HashMap::new())
                .0
                .len(),
            1
        );
        // A small family can be collapsed by hand too.
        let mut chosen = HashMap::new();
        toggle_disclosure(&mut chosen, 1, true);
        assert!(!is_open(1, 2, 0, &chosen));
    }

    #[test]
    fn a_filter_keeps_ancestors_of_a_match_and_opens_every_branch() {
        let mut rows = vec![row(1, None, AgentState::Exited), run(2, Some(1))];
        rows.extend((3..=7).map(|i| run(i, Some(1))));
        rows.push(run(8, Some(2)));
        let hit = |r: &AgentRow| r.info.id == 8;
        let (out, layout) = arrange(&rows, &hit, true, &HashMap::new(), &HashMap::new());
        assert_eq!(ids(&out), [1, 2, 8]);
        let ctx: Vec<bool> = layout.iter().map(|l| l.context).collect();
        assert_eq!(ctx, [true, true, false]);
        let depth: Vec<usize> = layout.iter().map(|l| l.depth).collect();
        assert_eq!(depth, [0, 1, 2]);
        // No match: nothing.
        assert!(
            arrange(&rows, &|_| false, true, &HashMap::new(), &HashMap::new())
                .0
                .is_empty()
        );
    }

    fn layout_of(rows: &[AgentRow], chosen: &HashMap<u64, bool>) -> Vec<(u64, RowLayout)> {
        let (out, layout) = arrange(rows, &all, false, chosen, &HashMap::new());
        ids(&out).into_iter().zip(layout).collect()
    }

    /// The issue's tree: a supervisor, three task agents, two helpers each.
    fn macro_tree() -> Vec<AgentRow> {
        let mut rows = vec![run(1, None)];
        for t in [10, 20, 30] {
            rows.push(run(t, Some(1)));
            rows.push(run(t + 1, Some(t)));
            rows.push(run(t + 2, Some(t)));
        }
        rows
    }

    #[test]
    fn helpers_start_folded_under_their_task_agent_and_open_when_chosen() {
        let rows = macro_tree();
        let got = layout_of(&rows, &HashMap::new());
        let shown: Vec<u64> = got.iter().map(|(id, _)| *id).collect();
        assert_eq!(shown, [1, 10, 20, 30], "the helpers are folded");
        assert!(
            got[1..]
                .iter()
                .all(|(_, l)| l.disclosure == Disclosure::Closed && l.children == 2)
        );
        let mut chosen = HashMap::new();
        toggle_disclosure(&mut chosen, 20, false);
        let got = layout_of(&rows, &chosen);
        let shown: Vec<u64> = got.iter().map(|(id, _)| *id).collect();
        assert_eq!(shown, [1, 10, 20, 21, 22, 30]);
        assert!(got[3].1.compact() && got[4].1.compact());
        assert!(!got[1].1.compact(), "task agents keep the full row");
    }

    #[test]
    fn guides_pass_by_until_the_last_sibling_and_elbows_mark_it() {
        let rows = macro_tree();
        let chosen: HashMap<u64, bool> = [(10, true), (30, true)].into();
        let got = layout_of(&rows, &chosen);
        let shown: Vec<u64> = got.iter().map(|(id, _)| *id).collect();
        assert_eq!(shown, [1, 10, 11, 12, 20, 30, 31, 32]);
        let at = |id: u64| got.iter().find(|(i, _)| *i == id).unwrap().1;
        assert!(!at(1).last && at(1).guides == 0, "a root has no elbow");
        assert!(!at(10).last && !at(20).last && at(30).last);
        // Under task 10 (not last), the supervisor's line passes by.
        assert!(at(11).guide_at(0) && !at(11).last);
        assert!(at(12).guide_at(0) && at(12).last);
        // Under task 30 (the last), nothing passes at level 0.
        assert!(!at(31).guide_at(0) && !at(32).guide_at(0));
        assert!(at(32).last);
        // The task agents' own elbows are not passing guides.
        assert_eq!(at(10).guides, 0);
    }

    #[test]
    fn a_folded_parent_shows_the_most_urgent_status_below_it() {
        use AgentStatus::*;
        let rows = macro_tree();
        let statuses: HashMap<u64, AgentStatus> = [
            (11, Working),
            (12, Failed),
            (21, Done),
            (22, Idle),
            (31, Working),
            (32, Idle),
        ]
        .into();
        let (out, layout) = arrange(&rows, &all, false, &HashMap::new(), &statuses);
        let folded: Vec<(u64, Option<AgentStatus>)> = ids(&out)
            .into_iter()
            .zip(layout.iter().map(|l| l.folded))
            .collect();
        assert_eq!(
            folded,
            [
                (1, None),
                (10, Some(Failed)),
                (20, Some(Idle)),
                (30, Some(Working))
            ]
        );
        // A fold the user opened bubbles nothing.
        let chosen: HashMap<u64, bool> = [(10, true)].into();
        let (_, layout) = arrange(&rows, &all, false, &chosen, &statuses);
        assert_eq!(layout[1].folded, None);
        // Collapsing the supervisor bubbles from every depth.
        let chosen: HashMap<u64, bool> = [(1, false)].into();
        let (out, layout) = arrange(&rows, &all, false, &chosen, &statuses);
        assert_eq!(ids(&out), [1]);
        assert_eq!(layout[0].folded, Some(Failed));
    }

    #[test]
    fn a_helper_that_needs_you_bubbles_but_does_not_open_its_fold() {
        let rows = macro_tree();
        let statuses: HashMap<u64, AgentStatus> = [(22, AgentStatus::NeedsYou)].into();
        let (out, layout) = arrange(&rows, &all, false, &HashMap::new(), &statuses);
        assert_eq!(ids(&out), [1, 10, 20, 30]);
        assert_eq!(layout[2].folded, Some(AgentStatus::NeedsYou));
    }

    #[test]
    fn deep_guides_pass_at_every_level_and_follow_the_filter() {
        // 1 ─ 2 ─ 3 ─ 4, with 5 after 2 and 6 after 3.
        let rows = [
            run(1, None),
            run(2, Some(1)),
            run(3, Some(2)),
            run(4, Some(3)),
            run(6, Some(2)),
            run(5, Some(1)),
        ];
        let chosen: HashMap<u64, bool> = [(2, true), (3, true)].into();
        let got = layout_of(&rows, &chosen);
        let at = |id: u64| got.iter().find(|(i, _)| *i == id).unwrap().1;
        assert_eq!(at(4).depth, 3);
        // Level 0 (under 1) goes on to 5; level 1 (under 2) to 6.
        assert!(at(4).guide_at(0) && at(4).guide_at(1) && at(4).last);
        assert!(at(6).guide_at(0) && at(6).last);
        assert!(at(5).last && at(5).guides == 0);
        // A filter that drops 5 and 6 makes 2 and 3 the last ones drawn.
        let hit = |r: &AgentRow| r.info.id == 4;
        let (out, layout) = arrange(&rows, &hit, true, &HashMap::new(), &HashMap::new());
        assert_eq!(ids(&out), [1, 2, 3, 4]);
        assert!(layout[1..].iter().all(|l| l.last && l.guides == 0));
    }

    #[test]
    fn a_loop_does_not_hang_and_is_shown() {
        let rows = [run(1, Some(2)), run(2, Some(1))];
        let (out, _) = arrange(&rows, &all, false, &HashMap::new(), &HashMap::new());
        assert_eq!(ids(&out), [1, 2]);
    }

    #[test]
    fn clear_exited_takes_ended_branches_but_not_ended_parents_of_running_agents() {
        use AgentState::*;
        let rows = [
            // Ended with a running grandchild: stays, with its ended child.
            row(1, None, Exited),
            row(2, Some(1), Exited),
            run(3, Some(2)),
            // An ended branch: all of it goes.
            row(4, None, Exited),
            row(5, Some(4), Lost),
            // A lone ended agent, and a running one.
            row(6, None, Lost),
            run(7, None),
        ];
        let mut got = removable_ended(&rows);
        got.sort_unstable();
        assert_eq!(got, [4, 5, 6]);
    }
}
