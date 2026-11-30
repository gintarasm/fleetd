//! The window's message toasts (issue #237, ADR 0171): a neutral
//! notice that closes on its own, and a small queue of errors that stay
//! until dismissed. Toolkit-free (ADR 0029): the shell draws what this
//! says and runs one timer for the notice.
//!
//! The two are independent: an error never hides or clears a notice,
//! and dismissing an error leaves the notice alone.

use std::time::{Duration, Instant};

/// How long a notice shows before it closes on its own.
pub const NOTICE_TTL: Duration = Duration::from_secs(5);
/// At most this many errors are kept (the oldest go first).
pub const MAX_ERRORS: usize = 5;

/// A neutral message ("Saved role …", a successful restart).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    /// It offers "Show in Settings" (a role was saved, ADR 0135).
    pub shows_roles: bool,
    shown_at: Instant,
}

/// Where an error came from: what clears it besides its ✕.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Anything that failed; only the user clears it.
    Plain,
    /// The connection failed: there is at most one, and connecting
    /// clears it.
    Connection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ErrorItem {
    text: String,
    kind: ErrorKind,
}

/// Which toast Escape (or "the top one") means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Top {
    Error,
    Notice,
}

/// The notice and the error queue (most recent last inside; shown most
/// recent first).
#[derive(Clone, Debug, Default)]
pub struct Toasts {
    errors: Vec<ErrorItem>,
    notice: Option<Notice>,
}

impl Toasts {
    /// Shows `text` as the notice (replacing any), from `now`.
    pub fn show_notice(&mut self, text: String, shows_roles: bool, now: Instant) {
        self.notice = Some(Notice {
            text,
            shows_roles,
            shown_at: now,
        });
    }

    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// When the notice is due to close, if one shows.
    pub fn notice_expiry(&self) -> Option<Instant> {
        self.notice.as_ref().map(|n| n.shown_at + NOTICE_TTL)
    }

    /// Closes the notice if its time is up as of `now`; true if it went.
    pub fn prune(&mut self, now: Instant) -> bool {
        if self.notice_expiry().is_some_and(|at| now >= at) {
            self.notice = None;
            return true;
        }
        false
    }

    /// Closes the notice; true if one showed.
    pub fn dismiss_notice(&mut self) -> bool {
        self.notice.take().is_some()
    }

    /// Adds an error at the top. The same text again moves to the top
    /// instead of showing twice; a connection error replaces the last
    /// one. At most [`MAX_ERRORS`] are kept.
    pub fn push_error(&mut self, text: String, kind: ErrorKind) {
        self.errors
            .retain(|e| e.text != text && !(kind == ErrorKind::Connection && e.kind == kind));
        self.errors.push(ErrorItem { text, kind });
        let extra = self.errors.len().saturating_sub(MAX_ERRORS);
        self.errors.drain(..extra);
    }

    /// Connected again: the connection error goes. True if one showed.
    pub fn clear_connection_error(&mut self) -> bool {
        let n = self.errors.len();
        self.errors.retain(|e| e.kind != ErrorKind::Connection);
        self.errors.len() != n
    }

    /// The error shown: the most recent.
    pub fn top_error(&self) -> Option<&str> {
        self.errors.last().map(|e| e.text.as_str())
    }

    /// Errors behind the one shown ("+N more").
    pub fn more_errors(&self) -> usize {
        self.errors.len().saturating_sub(1)
    }

    /// Dismisses the error shown; the next one (and the notice) stay.
    /// True if one showed.
    pub fn dismiss_error(&mut self) -> bool {
        self.errors.pop().is_some()
    }

    /// Drops every error and the notice (another target).
    pub fn clear(&mut self) {
        self.errors.clear();
        self.notice = None;
    }

    /// The toast Escape closes: the error shown, else the notice.
    pub fn top(&self) -> Option<Top> {
        if !self.errors.is_empty() {
            Some(Top::Error)
        } else {
            self.notice.as_ref().map(|_| Top::Notice)
        }
    }

    /// Closes [`Toasts::top`]; true if something closed.
    pub fn dismiss_top(&mut self) -> bool {
        match self.top() {
            Some(Top::Error) => self.dismiss_error(),
            Some(Top::Notice) => self.dismiss_notice(),
            None => false,
        }
    }
}

/// The "+N more" label next to the error, if others wait behind it.
pub fn more_label(more: usize) -> Option<String> {
    (more > 0).then(|| format!("+{more} more"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(t: &mut Toasts, text: &str) {
        t.push_error(text.to_owned(), ErrorKind::Plain);
    }

    #[test]
    fn a_notice_clears_after_its_timeout() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        t.show_notice("Saved role".into(), false, t0);
        assert_eq!(t.notice_expiry(), Some(t0 + NOTICE_TTL));
        assert!(!t.prune(t0 + NOTICE_TTL - Duration::from_millis(1)));
        assert_eq!(t.notice().map(|n| n.text.as_str()), Some("Saved role"));
        assert!(t.prune(t0 + NOTICE_TTL));
        assert!(t.notice().is_none());
        assert_eq!(t.notice_expiry(), None);
    }

    #[test]
    fn a_new_notice_restarts_the_timer() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        t.show_notice("a".into(), true, t0);
        let t1 = t0 + Duration::from_secs(3);
        t.show_notice("b".into(), false, t1);
        assert!(!t.prune(t0 + NOTICE_TTL));
        let n = t.notice().unwrap();
        assert_eq!((n.text.as_str(), n.shows_roles), ("b", false));
        assert_eq!(t.notice_expiry(), Some(t1 + NOTICE_TTL));
    }

    #[test]
    fn two_errors_show_as_a_count_most_recent_first() {
        let mut t = Toasts::default();
        plain(&mut t, "first");
        plain(&mut t, "second");
        assert_eq!(t.top_error(), Some("second"));
        assert_eq!(t.more_errors(), 1);
        assert_eq!(more_label(t.more_errors()).as_deref(), Some("+1 more"));
        assert!(t.dismiss_error());
        assert_eq!(t.top_error(), Some("first"));
        assert_eq!(more_label(t.more_errors()), None);
        assert!(t.dismiss_error());
        assert_eq!(t.top_error(), None);
        assert!(!t.dismiss_error());
    }

    #[test]
    fn errors_stay_past_the_notice_timeout() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        plain(&mut t, "boom");
        t.prune(t0 + NOTICE_TTL * 100);
        assert_eq!(t.top_error(), Some("boom"));
    }

    #[test]
    fn dismissing_an_error_keeps_a_pending_notice() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        t.show_notice("Saved role".into(), true, t0);
        plain(&mut t, "boom");
        assert!(t.dismiss_error());
        let n = t.notice().unwrap();
        assert_eq!((n.text.as_str(), n.shows_roles), ("Saved role", true));
    }

    #[test]
    fn an_error_does_not_clear_the_notice_nor_a_notice_the_errors() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        plain(&mut t, "boom");
        t.show_notice("ok".into(), false, t0);
        assert_eq!(t.top_error(), Some("boom"));
        plain(&mut t, "bang");
        assert!(t.notice().is_some());
    }

    #[test]
    fn the_queue_is_small_and_drops_the_oldest() {
        let mut t = Toasts::default();
        for i in 0..MAX_ERRORS + 2 {
            plain(&mut t, &format!("e{i}"));
        }
        assert_eq!(t.more_errors(), MAX_ERRORS - 1);
        for _ in 0..MAX_ERRORS - 1 {
            t.dismiss_error();
        }
        assert_eq!(t.top_error(), Some("e2"), "e0 and e1 were dropped");
    }

    #[test]
    fn the_same_error_again_moves_to_the_top_once() {
        let mut t = Toasts::default();
        plain(&mut t, "a");
        plain(&mut t, "b");
        plain(&mut t, "a");
        assert_eq!(t.top_error(), Some("a"));
        assert_eq!(t.more_errors(), 1);
    }

    #[test]
    fn one_connection_error_cleared_by_connecting() {
        let mut t = Toasts::default();
        plain(&mut t, "spawn failed");
        t.push_error("not running".into(), ErrorKind::Connection);
        t.push_error("refused".into(), ErrorKind::Connection);
        assert_eq!(t.top_error(), Some("refused"));
        assert_eq!(t.more_errors(), 1, "the older connection error went");
        assert!(t.clear_connection_error());
        assert_eq!(t.top_error(), Some("spawn failed"));
        assert_eq!(t.more_errors(), 0);
        assert!(!t.clear_connection_error());
    }

    #[test]
    fn escape_closes_the_error_first_then_the_notice() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        assert_eq!(t.top(), None);
        assert!(!t.dismiss_top());
        t.show_notice("ok".into(), false, t0);
        plain(&mut t, "boom");
        assert_eq!(t.top(), Some(Top::Error));
        assert!(t.dismiss_top());
        assert_eq!(t.top(), Some(Top::Notice));
        assert!(t.dismiss_top());
        assert_eq!(t.top(), None);
    }

    #[test]
    fn clear_drops_both() {
        let mut t = Toasts::default();
        plain(&mut t, "boom");
        t.show_notice("ok".into(), false, Instant::now());
        t.clear();
        assert_eq!(t.top(), None);
    }
}
