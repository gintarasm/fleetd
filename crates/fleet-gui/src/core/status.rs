//! Agent status at a glance (issue #32, ADR 0042): working, needs you,
//! idle, done or failed, derived from what the GUI already has: the
//! agent's state and exit code, its last line and last-output time
//! (`AgentActivity`), and whether a pane showing it rang the bell.
//!
//! A heuristic, kept in [`agent_status`] alone; agent hooks replace it in
//! M5 (ADR 0008). Plain shells (`kind=shell`) get no status.

use std::collections::{HashMap, HashSet};

use fleet_proto::AgentInfo;

use super::session::AgentRow;

pub use fleet_proto::status::{AgentStatus, QUIET_MS, is_shell, live_report, looks_like_prompt};
use fleet_proto::{Reported, ReportedState};

/// How a status dot is drawn (ADR 0033, 0075): solid for a status the agent
/// reported (`fleet report`) or that is a fact (it exited), hollow for one
/// inferred from a running agent's output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DotFill {
    Solid,
    #[default]
    Hollow,
}

/// The fill of the dot for `status` of `info`.
pub fn dot_fill(info: &AgentInfo, status: AgentStatus) -> DotFill {
    if live_report(info).is_some() || status.ended() {
        DotFill::Solid
    } else {
        DotFill::Hollow
    }
}

/// A status dot's tooltip: the status, and whether the agent reported it
/// or it was guessed from the output (an exit is a fact).
pub fn status_tip(status: AgentStatus, fill: DotFill) -> String {
    match fill {
        _ if status.ended() => status.label().to_owned(),
        DotFill::Solid => format!("{} (reported)", status.label()),
        DotFill::Hollow => format!("{} (from its output)", status.label()),
    }
}

/// The status an agent's report says (ADR 0075): `waiting` needs you only
/// with an open question; without one the agent waits on something that is
/// not you (CI, a child, a locked screen) and shows calmly (ADR 0195).
fn reported_status(report: &Reported) -> Option<AgentStatus> {
    match report.state() {
        ReportedState::ReportedWorking => Some(AgentStatus::Working),
        ReportedState::ReportedWaiting if report.question.is_some() => Some(AgentStatus::NeedsYou),
        ReportedState::ReportedWaiting => Some(AgentStatus::Waiting),
        ReportedState::ReportedDone => Some(AgentStatus::Done),
        ReportedState::ReportedError => Some(AgentStatus::Failed),
        ReportedState::Unspecified => None,
    }
}

/// What a row or pane shows, as the GUI names it to the user: a shell
/// from New terminal is never called an agent (ADR 0071), though the node
/// runs it as one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Subject {
    #[default]
    Agent,
    Shell,
}

impl Subject {
    pub fn of(info: &AgentInfo) -> Self {
        if is_shell(info) {
            Subject::Shell
        } else {
            Subject::Agent
        }
    }

    /// "agent" or "shell", for mid-sentence use.
    pub fn noun(self) -> &'static str {
        match self {
            Subject::Agent => "agent",
            Subject::Shell => "shell",
        }
    }

    /// "Agent" or "Shell", for menu titles.
    pub fn title(self) -> &'static str {
        match self {
            Subject::Agent => "Agent",
            Subject::Shell => "Shell",
        }
    }
}

/// The status of `row` at `now_ms`: the agent's own report while it runs,
/// else inferred (the exit for an ended agent); `rang` is an unseen bell from a pane
/// showing it. `None` for a shell, or a state the GUI does not know.
pub fn agent_status(row: &AgentRow, rang: bool, now_ms: i64) -> Option<AgentStatus> {
    // What the agent said about itself beats a guess, a bell included
    // (ADR 0075): an agent CLI rings at the end of every turn, so a bell
    // would undo a calm `waiting` (ADR 0195).
    if let Some(status) = live_report(&row.info).and_then(reported_status) {
        return Some(status);
    }
    fleet_proto::status::inferred_status(
        &row.info,
        &row.last_line,
        row.last_output_unix_ms,
        rang,
        now_ms,
        QUIET_MS,
    )
}

/// Every non-shell agent's status; `bells` are agents with an unseen bell.
pub fn statuses(rows: &[AgentRow], bells: &HashSet<u64>, now_ms: i64) -> HashMap<u64, AgentStatus> {
    rows.iter()
        .filter_map(|r| agent_status(r, bells.contains(&r.info.id), now_ms).map(|s| (r.info.id, s)))
        .collect()
}

/// Whether a sidebar row that rang is tinted: not when the agent reported a
/// calm `waiting`, since agent CLIs ring at the end of every turn
/// (ADR 0195).
pub fn bell_tint(rang: bool, status: Option<AgentStatus>) -> bool {
    rang && status != Some(AgentStatus::Waiting)
}

/// How many agents need you.
pub fn needs_you_count(statuses: &HashMap<u64, AgentStatus>) -> usize {
    statuses
        .values()
        .filter(|s| **s == AgentStatus::NeedsYou)
        .count()
}

/// The Dock badge and menu-bar text for `count` agents needing you: none
/// for 0, else the number.
pub fn badge_label(count: usize) -> Option<String> {
    (count > 0).then(|| count.to_string())
}

/// Picks the status changes worth a notification: an agent starting to
/// need you, or ending. The first update only learns the statuses (agents
/// already waiting or ended at launch are not news), and an agent seen for
/// the first time is news only if it already ended.
#[derive(Debug, Default)]
pub struct Alerts {
    last: HashMap<u64, AgentStatus>,
    primed: bool,
}

impl Alerts {
    /// The agents whose status became [`AgentStatus::NeedsYou`],
    /// [`AgentStatus::Done`] or [`AgentStatus::Failed`] since the last
    /// update, by id.
    pub fn update(&mut self, now: &HashMap<u64, AgentStatus>) -> Vec<(u64, AgentStatus)> {
        let mut out: Vec<(u64, AgentStatus)> = if self.primed {
            now.iter()
                .filter(|(id, s)| {
                    let prev = self.last.get(id).copied();
                    match **s {
                        AgentStatus::NeedsYou => {
                            prev.is_some_and(|p| p != AgentStatus::NeedsYou && !p.ended())
                        }
                        AgentStatus::Done | AgentStatus::Failed => prev.is_none_or(|p| !p.ended()),
                        AgentStatus::Working | AgentStatus::Waiting | AgentStatus::Idle => false,
                    }
                })
                .map(|(id, s)| (*id, *s))
                .collect()
        } else {
            Vec::new()
        };
        out.sort_by_key(|(id, _)| *id);
        self.last = now.clone();
        self.primed = true;
        out
    }
}

/// A notification's title and body for agent `name` entering `status`;
/// `detail` is its last line (needs you) or folder.
pub fn alert_text(
    name: &str,
    status: AgentStatus,
    exit_code: Option<i32>,
    detail: &str,
) -> (String, String) {
    let title = match status {
        AgentStatus::NeedsYou => format!("{name} needs you"),
        AgentStatus::Done => format!("{name} finished"),
        AgentStatus::Failed => format!("{name} failed"),
        AgentStatus::Working | AgentStatus::Waiting | AgentStatus::Idle => name.to_owned(),
    };
    let body = match (status, exit_code) {
        (AgentStatus::Failed, Some(code)) => format!("Exited with code {code} · {detail}"),
        (AgentStatus::Failed, None) => format!("Lost · {detail}"),
        _ => detail.to_owned(),
    };
    (title, body)
}

/// Whether a status dot draws dimmed at `now_ms`: a working agent's dot
/// breathes, dimming every other second (driven by the sidebar's
/// one-second tick, so it costs no animation frames); steady under Reduce
/// Motion, and for every other status.
pub fn dot_dimmed(status: AgentStatus, now_ms: i64, reduce_motion: bool) -> bool {
    status == AgentStatus::Working && !reduce_motion && now_ms.div_euclid(1000) % 2 == 1
}

/// A number drawn once per launch, in every notification id: a
/// notification left from an earlier run (whose agent ids may be another
/// daemon's) is never taken for one of this run's (#242).
pub fn run_nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    static NONCE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *NONCE.get_or_init(|| {
        // `RandomState` is seeded from the OS's randomness.
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        h.write_u32(std::process::id());
        h.finish()
    })
}

/// FNV-1a: stable across runs and Rust versions, unlike `DefaultHasher`.
fn target_hash(target: &str) -> u64 {
    target.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The notification identifier for agent `agent_id` of `target` (its
/// `Display`), in the run with `nonce` ([`run_nonce`]): a newer
/// notification for the same agent replaces the older one.
pub fn alert_id(nonce: u64, target: &str, agent_id: u64) -> String {
    format!(
        "fleet-agent-{nonce:016x}-{:016x}-{agent_id}",
        target_hash(target)
    )
}

/// The agent of an [`alert_id`], if it was made by this run (`nonce`) for
/// `target`; `None` for another run's, another target's or a foreign id.
pub fn alert_agent(identifier: &str, nonce: u64, target: &str) -> Option<u64> {
    let mut parts = identifier.strip_prefix("fleet-agent-")?.splitn(3, '-');
    let (n, t, id) = (parts.next()?, parts.next()?, parts.next()?);
    let ours = u64::from_str_radix(n, 16).ok()? == nonce
        && u64::from_str_radix(t, 16).ok()? == target_hash(target);
    ours.then(|| id.parse().ok()).flatten()
}

/// The agents whose delivered notification goes, from statuses `prev` to
/// `now` (#242): those that stopped needing you, and those removed.
/// Sorted by id.
pub fn withdrawals(prev: &HashMap<u64, AgentStatus>, now: &HashMap<u64, AgentStatus>) -> Vec<u64> {
    let mut out: Vec<u64> = prev
        .iter()
        .filter(|(id, s)| match now.get(id) {
            None => true,
            Some(n) => **s == AgentStatus::NeedsYou && *n != AgentStatus::NeedsYou,
        })
        .map(|(id, _)| *id)
        .collect();
    out.sort_unstable();
    out
}

/// What macOS answered when asked to let fleetd notify (#243).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyAuth {
    Granted,
    /// Turned off for fleetd in System Settings, or refused at the prompt.
    Denied,
    /// A run outside the app bundle (`cargo run`): UserNotifications
    /// refuses it.
    Unbundled,
}

/// The line shown (a notice, and next to the Settings toggle) when
/// notifications are on but cannot be shown; `None` when they can.
pub fn notify_auth_notice(auth: NotifyAuth) -> Option<&'static str> {
    match auth {
        NotifyAuth::Granted => None,
        NotifyAuth::Denied => {
            Some("Notifications are off for fleetd in System Settings › Notifications")
        }
        NotifyAuth::Unbundled => {
            Some("Notifications need the app bundle (fleetd.app); this run has none")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_proto::AgentState;

    #[test]
    fn a_status_dot_says_its_status_and_where_it_came_from() {
        use AgentStatus::*;
        assert_eq!(
            status_tip(Working, DotFill::Hollow),
            "Working (from its output)"
        );
        assert_eq!(status_tip(NeedsYou, DotFill::Solid), "Needs you (reported)");
        assert_eq!(status_tip(Idle, DotFill::Hollow), "Idle (from its output)");
        // An exit is a fact.
        assert_eq!(status_tip(Done, DotFill::Solid), "Done");
        assert_eq!(status_tip(Failed, DotFill::Solid), "Failed");
    }

    fn row(state: AgentState, code: Option<i32>, line: &str, at: Option<i64>) -> AgentRow {
        let mut info = AgentInfo {
            id: 1,
            exit_code: code,
            ..Default::default()
        };
        info.set_state(state);
        AgentRow {
            info,
            last_line: line.into(),
            last_output_unix_ms: at,
        }
    }

    const NOW: i64 = 100_000;

    #[test]
    fn recent_output_is_working() {
        let r = row(AgentState::Running, None, "> ", Some(NOW - 500));
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::Working));
        let r = row(AgentState::Running, None, "x", Some(NOW - QUIET_MS + 1));
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::Working));
    }

    #[test]
    fn quiet_with_a_prompt_needs_you_else_idle() {
        let r = row(
            AgentState::Running,
            None,
            "Continue? ",
            Some(NOW - QUIET_MS),
        );
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::NeedsYou));
        let r = row(
            AgentState::Running,
            None,
            "compiling foo",
            Some(NOW - 60_000),
        );
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::Idle));
        // No output seen yet.
        let r = row(AgentState::Running, None, "", None);
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::Idle));
    }

    fn reported(mut r: AgentRow, state: fleet_proto::ReportedState) -> AgentRow {
        r.info.reported = Some(fleet_proto::Reported {
            state: state.into(),
            message: "m".into(),
            at_unix_ms: 1,
            question: None,
        });
        r
    }

    #[test]
    fn a_reported_status_wins_over_the_inferred_one_and_is_solid() {
        use fleet_proto::ReportedState as R;
        // Quiet with no prompt would be idle; a bell would need you.
        let quiet = row(AgentState::Running, None, "compiling", Some(NOW - 60_000));
        assert_eq!(agent_status(&quiet, false, NOW), Some(AgentStatus::Idle));
        assert_eq!(dot_fill(&quiet.info, AgentStatus::Idle), DotFill::Hollow);
        for (state, want) in [
            (R::ReportedWorking, AgentStatus::Working),
            (R::ReportedWaiting, AgentStatus::Waiting),
            (R::ReportedDone, AgentStatus::Done),
            (R::ReportedError, AgentStatus::Failed),
        ] {
            let r = reported(quiet.clone(), state);
            assert_eq!(agent_status(&r, false, NOW), Some(want), "{state:?}");
            assert_eq!(agent_status(&r, true, NOW), Some(want), "bell, {state:?}");
            assert_eq!(dot_fill(&r.info, want), DotFill::Solid);
        }
        // Waiting on something else is not on you (#326, ADR 0195).
        let waiting = reported(quiet, R::ReportedWaiting);
        assert_eq!(
            needs_you_count(&statuses(&[waiting], &HashSet::new(), NOW)),
            0
        );
    }

    fn asking(mut r: AgentRow) -> AgentRow {
        r = reported(r, fleet_proto::ReportedState::ReportedWaiting);
        r.info.reported.as_mut().unwrap().question = Some(fleet_proto::Question {
            id: 9,
            text: "Ship it?".into(),
            choices: vec![],
        });
        r
    }

    #[test]
    fn only_a_waiting_report_with_a_question_needs_you() {
        let quiet = row(AgentState::Running, None, "compiling", Some(NOW - 60_000));
        let plain = reported(quiet.clone(), fleet_proto::ReportedState::ReportedWaiting);
        // Blocked on CI, a child, a locked screen: calm, solid, not counted.
        assert_eq!(agent_status(&plain, false, NOW), Some(AgentStatus::Waiting));
        assert_eq!(dot_fill(&plain.info, AgentStatus::Waiting), DotFill::Solid);
        assert_eq!(
            status_tip(AgentStatus::Waiting, DotFill::Solid),
            "Waiting (reported)"
        );
        // A question (with or without choices) is the user's to act on.
        let q = asking(quiet.clone());
        assert_eq!(agent_status(&q, false, NOW), Some(AgentStatus::NeedsYou));
        let mut q2 = q;
        q2.info.id = 2;
        let s = statuses(&[plain.clone(), q2], &HashSet::new(), NOW);
        assert_eq!(needs_you_count(&s), 1);
        // The end-of-turn bell does not undo it.
        assert_eq!(agent_status(&plain, true, NOW), Some(AgentStatus::Waiting));
        // A later report closes the question: no stale needs-you.
        let back = reported(quiet, fleet_proto::ReportedState::ReportedWorking);
        assert_eq!(agent_status(&back, false, NOW), Some(AgentStatus::Working));
    }

    #[test]
    fn a_calm_wait_row_gets_no_bell_tint() {
        assert!(bell_tint(true, Some(AgentStatus::NeedsYou)));
        assert!(bell_tint(true, None));
        assert!(!bell_tint(true, Some(AgentStatus::Waiting)));
        assert!(!bell_tint(false, Some(AgentStatus::NeedsYou)));
    }

    #[test]
    fn waiting_alerts_nobody_and_withdraws_a_needs_you() {
        use AgentStatus::*;
        let mut a = Alerts::default();
        a.update(&HashMap::from([(1, Working), (2, NeedsYou)]));
        // Plain waiting is not news; a question after it is.
        assert!(
            a.update(&HashMap::from([(1, Waiting), (2, NeedsYou)]))
                .is_empty()
        );
        assert_eq!(
            a.update(&HashMap::from([(1, NeedsYou), (2, Waiting)])),
            vec![(1, NeedsYou)]
        );
        // A needs-you that became plain waiting loses its notification.
        assert_eq!(
            withdrawals(
                &HashMap::from([(2, NeedsYou)]),
                &HashMap::from([(2, Waiting)])
            ),
            vec![2]
        );
    }

    #[test]
    fn an_ended_agent_ignores_its_last_report_and_is_solid() {
        let r = reported(
            row(AgentState::Exited, Some(2), "", None),
            fleet_proto::ReportedState::ReportedWorking,
        );
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::Failed));
        // The exit is a fact, not an inference.
        assert_eq!(dot_fill(&r.info, AgentStatus::Failed), DotFill::Solid);
        let shell = {
            let mut s = reported(
                row(AgentState::Running, None, "$", Some(0)),
                fleet_proto::ReportedState::ReportedWorking,
            );
            s.info.labels.insert("kind".into(), "shell".into());
            s
        };
        assert_eq!(agent_status(&shell, false, NOW), None);
    }

    #[test]
    fn a_bell_needs_you_even_while_working() {
        let r = row(AgentState::Running, None, "x", Some(NOW));
        assert_eq!(agent_status(&r, true, NOW), Some(AgentStatus::NeedsYou));
    }

    #[test]
    fn exit_zero_is_done_anything_else_failed() {
        let r = row(AgentState::Exited, Some(0), "", None);
        assert_eq!(agent_status(&r, true, NOW), Some(AgentStatus::Done));
        let r = row(AgentState::Exited, Some(2), "", None);
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::Failed));
        let r = row(AgentState::Exited, None, "", None);
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::Failed));
        let r = row(AgentState::Lost, None, "", None);
        assert_eq!(agent_status(&r, false, NOW), Some(AgentStatus::Failed));
    }

    #[test]
    fn shells_and_unknown_states_have_no_status() {
        let mut r = row(AgentState::Running, None, "$", Some(0));
        r.info.labels.insert("kind".into(), "shell".into());
        assert_eq!(agent_status(&r, true, NOW), None);
        let r = row(AgentState::Unspecified, None, "", None);
        assert_eq!(agent_status(&r, false, NOW), None);
    }

    #[test]
    fn prompt_lines() {
        for yes in [
            "Do you want to proceed?",
            "> ",
            "❯",
            "Password:",
            "user@host:~$",
            "Overwrite file? (y/N) [y/n]",
            "  ? for shortcuts",
            "⏵⏵ accept edits on (shift+tab to cycle)",
            "Esc to cancel · Tab to amend",
            "╰──────────────╯",
            "────────────",
        ] {
            assert!(looks_like_prompt(yes), "{yes:?}");
        }
        for no in [
            "",
            "   ",
            "Compiling fleet-gui v0.1.0",
            "✻ Thinking… (esc to interrupt)",
            "done.",
            "100%|████| 3/3",
        ] {
            assert!(!looks_like_prompt(no), "{no:?}");
        }
    }

    #[test]
    fn counts_and_badges() {
        let mut rows = vec![
            row(AgentState::Running, None, "?", Some(0)),
            row(AgentState::Running, None, "x", Some(NOW)),
            row(AgentState::Exited, Some(0), "", None),
        ];
        rows[1].info.id = 2;
        rows[2].info.id = 3;
        let mut bells = HashSet::new();
        let s = statuses(&rows, &bells, NOW);
        assert_eq!(needs_you_count(&s), 1);
        bells.insert(2);
        let s = statuses(&rows, &bells, NOW);
        assert_eq!(needs_you_count(&s), 2);
        assert_eq!(s[&3], AgentStatus::Done);
        assert_eq!(badge_label(0), None);
        assert_eq!(badge_label(2).as_deref(), Some("2"));
    }

    #[test]
    fn alerts_on_entering_needs_you_or_ending_after_the_first_update() {
        use AgentStatus::*;
        let mut a = Alerts::default();
        // At launch: nothing is news.
        assert!(
            a.update(&HashMap::from([(1, NeedsYou), (2, Done)]))
                .is_empty()
        );
        // Still waiting, still done: no repeat.
        assert!(
            a.update(&HashMap::from([(1, NeedsYou), (2, Done)]))
                .is_empty()
        );
        let s = HashMap::from([(1, Working), (2, Done), (3, Idle)]);
        assert!(a.update(&s).is_empty());
        let s = HashMap::from([(1, NeedsYou), (2, Done), (3, Failed)]);
        assert_eq!(a.update(&s), vec![(1, NeedsYou), (3, Failed)]);
        // A new agent: needs-you is not news until seen otherwise; an
        // agent that ended before it was ever seen is.
        let s = HashMap::from([(1, NeedsYou), (4, NeedsYou), (5, Done)]);
        assert_eq!(a.update(&s), vec![(5, Done)]);
        // Idle to needs-you (a bell) is news.
        let s = HashMap::from([(4, Idle)]);
        assert!(a.update(&s).is_empty());
        assert_eq!(
            a.update(&HashMap::from([(4, NeedsYou)])),
            vec![(4, NeedsYou)]
        );
    }

    #[test]
    fn alert_texts() {
        let t = alert_text("claude", AgentStatus::NeedsYou, None, "Proceed?");
        assert_eq!(t, ("claude needs you".into(), "Proceed?".into()));
        let t = alert_text("claude", AgentStatus::Done, Some(0), "~/w");
        assert_eq!(t, ("claude finished".into(), "~/w".into()));
        let t = alert_text("claude", AgentStatus::Failed, Some(3), "~/w");
        assert_eq!(
            t,
            ("claude failed".into(), "Exited with code 3 · ~/w".into())
        );
        let t = alert_text("claude", AgentStatus::Failed, None, "~/w");
        assert_eq!(t.1, "Lost · ~/w");
    }

    #[test]
    fn alert_ids_round_trip_with_the_nonce() {
        let id = alert_id(0xabc, "ssh://h", 42);
        assert!(id.starts_with("fleet-agent-0000000000000abc-"));
        assert_eq!(alert_agent(&id, 0xabc, "ssh://h"), Some(42));
        assert_eq!(alert_id(0xabc, "ssh://h", 42), id);
        // Another target's agent 42 is another agent.
        assert_eq!(alert_agent(&id, 0xabc, "local"), None);
        assert_ne!(alert_id(0xabc, "local", 42), id);
        assert_eq!(alert_agent("fleet-agent-3", 3, "local"), None);
        assert_eq!(alert_agent("other-3-42", 3, "local"), None);
        assert_eq!(
            alert_agent(&alert_id(1, "local", 42).replace("-42", "-x"), 1, "local"),
            None
        );
    }

    #[test]
    fn ids_from_another_run_are_rejected() {
        // Every run's first target used to be epoch 1: yesterday's
        // notification opened today's agent with the same id.
        let old = alert_id(1, "local", 7);
        assert_eq!(alert_agent(&old, 2, "local"), None);
        assert_eq!(alert_agent("fleet-agent-1-7", 1, "local"), None);
        assert_eq!(run_nonce(), run_nonce());
        let id = alert_id(run_nonce(), "local", 7);
        assert_eq!(alert_agent(&id, run_nonce(), "local"), Some(7));
    }

    #[test]
    fn the_withdraw_list_follows_status_changes() {
        use AgentStatus::*;
        let prev = HashMap::from([
            (1, NeedsYou),
            (2, NeedsYou),
            (3, Done),
            (4, Working),
            (5, NeedsYou),
        ]);
        // 1 answered, 2 still waits, 3 removed, 4 removed, 5 ended.
        let now = HashMap::from([(1, Working), (2, NeedsYou), (5, Failed), (6, NeedsYou)]);
        assert_eq!(withdrawals(&prev, &now), vec![1, 3, 4, 5]);
        assert!(withdrawals(&now, &now).is_empty());
        assert!(withdrawals(&HashMap::new(), &now).is_empty());
        // Idle after a bell is seen.
        assert_eq!(
            withdrawals(&HashMap::from([(9, NeedsYou)]), &HashMap::from([(9, Idle)])),
            vec![9]
        );
    }

    #[test]
    fn denied_and_unbundled_have_a_notice() {
        assert_eq!(notify_auth_notice(NotifyAuth::Granted), None);
        assert!(
            notify_auth_notice(NotifyAuth::Denied)
                .unwrap()
                .contains("System Settings › Notifications")
        );
        assert!(
            notify_auth_notice(NotifyAuth::Unbundled)
                .unwrap()
                .contains("app bundle")
        );
    }

    #[test]
    fn only_a_working_dot_breathes_and_not_under_reduce_motion() {
        assert!(!dot_dimmed(AgentStatus::Working, 0, false));
        assert!(dot_dimmed(AgentStatus::Working, 1_500, false));
        assert!(!dot_dimmed(AgentStatus::Working, 2_000, false));
        assert!(!dot_dimmed(AgentStatus::Working, 1_500, true));
        assert!(!dot_dimmed(AgentStatus::NeedsYou, 1_500, false));
    }
}
