//! Questions agents ask the user (ADR 0078, spec §5): which agents have
//! one open, what an answer may be, and how the row and pane show one
//! (ADR 0190). gpui-free.

use std::collections::HashMap;
use std::sync::Arc;

use fleet_proto::{AgentInfo, ReportedState, status::live_report};

/// The longest answer, in bytes (fleetd refuses more).
pub const ANSWER_MAX: usize = 4096;

/// An open question, as the views show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenQuestion {
    /// Names the question to fleetd, so an answer to one that was closed
    /// meanwhile is refused instead of landing on the next.
    pub id: u64,
    pub text: String,
    pub choices: Vec<String>,
}

/// The question `info` has open: a live `waiting` report that asked one.
/// An ended agent has none.
pub fn open_question(info: &AgentInfo) -> Option<OpenQuestion> {
    let report = live_report(info)?;
    if report.state() != ReportedState::ReportedWaiting {
        return None;
    }
    let q = report.question.as_ref()?;
    Some(OpenQuestion {
        id: q.id,
        text: q.text.clone(),
        choices: q.choices.clone(),
    })
}

/// The answer typed in the free-text field: trimmed, not empty, within
/// [`ANSWER_MAX`].
pub fn check_answer(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Type an answer, or pick one of the choices.".into());
    }
    if text.len() > ANSWER_MAX {
        return Err(format!("An answer is at most {ANSWER_MAX} bytes."));
    }
    Ok(text.to_owned())
}

/// Where a question is shown: the sidebar row or the pane header strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Row,
    Pane,
}

impl Surface {
    /// Lines of question text shown before More.
    pub const fn lines(self) -> usize {
        3
    }

    /// About how many characters fit on one line of question text: the
    /// row's text column at the default sidebar width (11 pt), and the
    /// pane strip's at its longest line (13 pt, [`PANE_TEXT_MAX_WIDTH`]).
    pub const fn columns(self) -> usize {
        match self {
            Surface::Row => 30,
            Surface::Pane => 90,
        }
    }

    /// The longest choice label (in characters) still laid out inline,
    /// side by side; a longer one stacks every choice, one per line.
    pub const fn inline_max(self) -> usize {
        match self {
            Surface::Row => 14,
            Surface::Pane => 32,
        }
    }
}

/// The pane strip's longest line of question text, in points: a readable
/// measure however wide the pane.
pub const PANE_TEXT_MAX_WIDTH: f32 = 640.0;

/// How long a sent answer holds the choices back while its question is
/// still open (fleetd closes it on the answer, so this is only reached
/// when the answer was lost): then they come back, to answer again.
pub const ANSWER_GRACE_MS: i64 = 15_000;

/// The marker an agent puts on the choice it recommends.
const RECOMMENDED: &str = "(recommended)";

/// The choice is marked `(Recommended)`, in any case: it is highlighted.
pub fn is_recommended(choice: &str) -> bool {
    choice.to_lowercase().contains(RECOMMENDED)
}

/// About how many lines `text` takes at `columns` characters a line:
/// each line of its own wraps by length (no word measuring).
pub fn wrapped_lines(text: &str, columns: usize) -> usize {
    let columns = columns.max(1);
    text.lines()
        .map(|l| l.chars().count().div_ceil(columns).max(1))
        .sum::<usize>()
        .max(1)
}

/// The question is longer than `surface` shows at first: its text is
/// clamped, with More to show the rest.
pub fn is_long(text: &str, surface: Surface) -> bool {
    wrapped_lines(text, surface.columns()) > surface.lines()
}

/// How a surface lays out the choice buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceLayout {
    /// Side by side, wrapping: every label is short.
    Inline,
    /// One per line at full width, a label wrapping to two lines: a long
    /// label neither overflows nor squashes the others.
    Stacked,
}

pub fn choice_layout<S: AsRef<str>>(choices: &[S], surface: Surface) -> ChoiceLayout {
    if choices
        .iter()
        .all(|c| c.as_ref().chars().count() <= surface.inline_max())
    {
        ChoiceLayout::Inline
    } else {
        ChoiceLayout::Stacked
    }
}

/// A choice as the views show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownChoice {
    pub label: Arc<str>,
    pub recommended: bool,
}

/// An open question with its layout worked out once, when the agent list
/// changes, so drawing it each frame allocates nothing (#227): the views
/// share its strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownQuestion {
    pub id: u64,
    pub text: Arc<str>,
    pub choices: Vec<ShownChoice>,
    /// Clamped with More, in the row and in the pane.
    pub long_in_row: bool,
    pub long_in_pane: bool,
    pub row_layout: ChoiceLayout,
    pub pane_layout: ChoiceLayout,
}

impl ShownQuestion {
    pub fn new(q: &OpenQuestion) -> Self {
        ShownQuestion {
            id: q.id,
            text: Arc::from(q.text.as_str()),
            choices: q
                .choices
                .iter()
                .map(|c| ShownChoice {
                    label: Arc::from(c.as_str()),
                    recommended: is_recommended(c),
                })
                .collect(),
            long_in_row: is_long(&q.text, Surface::Row),
            long_in_pane: is_long(&q.text, Surface::Pane),
            row_layout: choice_layout(&q.choices, Surface::Row),
            pane_layout: choice_layout(&q.choices, Surface::Pane),
        }
    }

    pub fn is_long(&self, surface: Surface) -> bool {
        match surface {
            Surface::Row => self.long_in_row,
            Surface::Pane => self.long_in_pane,
        }
    }

    pub fn layout(&self, surface: Surface) -> ChoiceLayout {
        match surface {
            Surface::Row => self.row_layout,
            Surface::Pane => self.pane_layout,
        }
    }
}

/// Every agent's open question, shown; rebuilt when the list changes.
pub fn shown_questions<'a>(
    infos: impl IntoIterator<Item = &'a AgentInfo>,
) -> HashMap<u64, Arc<ShownQuestion>> {
    infos
        .into_iter()
        .filter_map(|i| open_question(i).map(|q| (i.id, Arc::new(ShownQuestion::new(&q)))))
        .collect()
}

/// An answer the GUI sent and fleetd has not yet closed the question for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub question: u64,
    /// What was sent: the choice, or the typed reply.
    pub text: Arc<str>,
    pub at_ms: i64,
}

/// The answers on their way, by agent: while one is, its question shows
/// what was sent instead of the choices, and another answer to it is not
/// sent (agents received the same answer twice).
#[derive(Clone, Debug, Default)]
pub struct Answered {
    sent: HashMap<u64, Sent>,
}

impl Answered {
    /// Records an answer to `question` of `agent`, unless one is already
    /// on its way: false then, and nothing is to be sent.
    pub fn mark(&mut self, agent: u64, question: u64, text: &str, now_ms: i64) -> bool {
        if self.pending(agent, question, now_ms).is_some() {
            return false;
        }
        self.sent.insert(
            agent,
            Sent {
                question,
                text: Arc::from(text),
                at_ms: now_ms,
            },
        );
        true
    }

    /// The answer on its way to `question` of `agent`, within
    /// [`ANSWER_GRACE_MS`] of sending it.
    pub fn pending(&self, agent: u64, question: u64, now_ms: i64) -> Option<&Sent> {
        self.sent
            .get(&agent)
            .filter(|s| s.question == question && now_ms - s.at_ms < ANSWER_GRACE_MS)
    }

    /// The answer sent at `at_ms` failed: its question takes answers
    /// again. A later answer's record stays (a slow refusal after the
    /// grace must not let a third answer through).
    pub fn forget(&mut self, agent: u64, question: u64, at_ms: i64) {
        if self
            .sent
            .get(&agent)
            .is_some_and(|s| s.question == question && s.at_ms == at_ms)
        {
            self.sent.remove(&agent);
        }
    }

    /// Keeps only answers whose question is still open (`open(agent)` is
    /// the open question's id): an answered question closes.
    pub fn retain_open(&mut self, open: impl Fn(u64) -> Option<u64>) {
        self.sent
            .retain(|&agent, s| open(agent) == Some(s.question));
    }

    pub fn is_empty(&self) -> bool {
        self.sent.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_proto::{AgentState, Question, Reported};

    fn info(state: AgentState, rep: ReportedState, question: Option<Question>) -> AgentInfo {
        AgentInfo {
            id: 3,
            state: state.into(),
            reported: Some(Reported {
                state: rep.into(),
                message: String::new(),
                at_unix_ms: 1,
                question,
            }),
            ..Default::default()
        }
    }

    fn q() -> Question {
        Question {
            id: 9,
            text: "Which?".into(),
            choices: vec!["a".into(), "b".into()],
        }
    }

    #[test]
    fn a_waiting_report_with_a_question_is_open() {
        let got = open_question(&info(
            AgentState::Running,
            ReportedState::ReportedWaiting,
            Some(q()),
        ));
        assert_eq!(
            got,
            Some(OpenQuestion {
                id: 9,
                text: "Which?".into(),
                choices: vec!["a".into(), "b".into()],
            })
        );
    }

    #[test]
    fn no_question_when_none_was_asked_or_it_was_closed_by_the_agent_ending() {
        assert_eq!(
            open_question(&info(
                AgentState::Running,
                ReportedState::ReportedWaiting,
                None
            )),
            None
        );
        assert_eq!(
            open_question(&info(
                AgentState::Running,
                ReportedState::ReportedWorking,
                Some(q())
            )),
            None
        );
        for ended in [AgentState::Exited, AgentState::Lost] {
            assert_eq!(
                open_question(&info(ended, ReportedState::ReportedWaiting, Some(q()))),
                None
            );
        }
        assert_eq!(open_question(&AgentInfo::default()), None);
    }

    #[test]
    fn answers_are_trimmed_and_bounded() {
        assert_eq!(check_answer("  yes \n"), Ok("yes".into()));
        assert!(check_answer("   ").is_err());
        assert!(check_answer(&"x".repeat(ANSWER_MAX)).is_ok());
        assert!(check_answer(&"x".repeat(ANSWER_MAX + 1)).is_err());
    }

    #[test]
    fn a_choice_marked_recommended_is_highlighted_in_any_case() {
        assert!(is_recommended("Merge now (Recommended)"));
        assert!(is_recommended("(recommended) merge"));
        assert!(is_recommended("Ship (RECOMMENDED)"));
        assert!(!is_recommended("Recommend it"));
        assert!(!is_recommended("Merge now"));
        let q = ShownQuestion::new(&OpenQuestion {
            id: 1,
            text: "Which?".into(),
            choices: vec!["a".into(), "b (Recommended)".into()],
        });
        let marked: Vec<bool> = q.choices.iter().map(|c| c.recommended).collect();
        assert_eq!(marked, [false, true]);
    }

    #[test]
    fn long_questions_are_clamped_to_three_lines_with_more() {
        assert_eq!(wrapped_lines("", 30), 1);
        assert_eq!(wrapped_lines(&"x".repeat(30), 30), 1);
        assert_eq!(wrapped_lines(&"x".repeat(31), 30), 2);
        // Each line of its own wraps; a blank line counts.
        assert_eq!(wrapped_lines("a\n\nb", 30), 3);
        // The row: three lines of about 30 characters.
        assert!(!is_long(&"x".repeat(90), Surface::Row));
        assert!(is_long(&"x".repeat(91), Surface::Row));
        assert!(is_long("a\nb\nc\nd", Surface::Row));
        // The pane is wider: a question of 500 characters (the most) is
        // long in both, a short one in neither.
        assert!(!is_long(&"x".repeat(270), Surface::Pane));
        assert!(is_long(&"x".repeat(500), Surface::Pane));
        assert!(!is_long("Merge it?", Surface::Row));
        assert!(!is_long("Merge it?", Surface::Pane));
    }

    #[test]
    fn a_long_choice_stacks_the_choices() {
        let short = ["yes", "no"];
        assert_eq!(choice_layout(&short, Surface::Row), ChoiceLayout::Inline);
        assert_eq!(choice_layout(&short, Surface::Pane), ChoiceLayout::Inline);
        let none: [&str; 0] = [];
        assert_eq!(choice_layout(&none, Surface::Row), ChoiceLayout::Inline);
        // 15 characters: too long for the row, not for the pane.
        let medium = ["yes", "fifteen chars!!"];
        assert_eq!(choice_layout(&medium, Surface::Row), ChoiceLayout::Stacked);
        assert_eq!(choice_layout(&medium, Surface::Pane), ChoiceLayout::Inline);
        // The longest a choice may be (60): stacked everywhere.
        let long = ["yes".to_owned(), "x".repeat(60)];
        assert_eq!(choice_layout(&long, Surface::Row), ChoiceLayout::Stacked);
        assert_eq!(choice_layout(&long, Surface::Pane), ChoiceLayout::Stacked);
        // Characters, not bytes.
        let wide = ["ąčęėįšųūž ąčęėį"];
        assert_eq!(wide[0].chars().count(), 15);
        assert_eq!(choice_layout(&wide, Surface::Pane), ChoiceLayout::Inline);
    }

    #[test]
    fn shown_questions_share_their_strings() {
        let asking = info(
            AgentState::Running,
            ReportedState::ReportedWaiting,
            Some(q()),
        );
        let plain = AgentInfo {
            id: 4,
            ..Default::default()
        };
        let shown = shown_questions([&asking, &plain]);
        assert_eq!(shown.len(), 1);
        let s = &shown[&3];
        assert_eq!((s.id, &*s.text), (9, "Which?"));
        assert_eq!(s.layout(Surface::Row), ChoiceLayout::Inline);
        assert!(!s.is_long(Surface::Row));
        // A clone for a frame is a reference count, not a copy.
        let again = Arc::clone(&s.text);
        assert!(Arc::ptr_eq(&again, &s.text));
    }

    #[test]
    fn a_sent_answer_holds_back_a_second_until_the_question_closes() {
        let mut a = Answered::default();
        assert!(a.mark(3, 9, "dev", 1_000));
        // The same question again, from any surface: not sent.
        assert!(!a.mark(3, 9, "main", 1_500));
        assert_eq!(a.pending(3, 9, 1_500).map(|s| &*s.text), Some("dev"));
        // Another agent's, or a new question of the same agent: sent.
        assert!(a.mark(4, 10, "yes", 1_500));
        assert!(a.pending(3, 10, 1_500).is_none());
        // Answered: fleetd closed it, so it goes.
        a.retain_open(|agent| (agent == 4).then_some(10));
        assert!(a.pending(3, 9, 1_500).is_none());
        assert!(a.pending(4, 10, 1_500).is_some());
        // Still open after the grace (the answer was lost): again.
        assert!(a.pending(4, 10, 1_500 + ANSWER_GRACE_MS).is_none());
        assert!(a.mark(4, 10, "yes", 1_500 + ANSWER_GRACE_MS));
        // Refused: answers again at once; a refusal of the earlier send
        // leaves the later one alone.
        a.forget(4, 10, 1_500);
        assert!(a.pending(4, 10, 1_500 + ANSWER_GRACE_MS).is_some());
        a.forget(4, 10, 1_500 + ANSWER_GRACE_MS);
        assert!(a.is_empty());
        assert!(a.mark(4, 10, "no", 20_000));
    }
}
