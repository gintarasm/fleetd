//! Turning notifications on says when macOS will not show them (#243).

use super::*;
use crate::core::status::NotifyAuth;
use std::rc::Rc;

/// An authorizer that answers `auth` at once, counting the asks.
fn answering(
    auth: NotifyAuth,
    asked: Rc<std::cell::Cell<usize>>,
) -> crate::app::attention::Authorizer {
    Rc::new(move |_| {
        asked.set(asked.get() + 1);
        let (tx, rx) = async_channel::bounded(1);
        tx.try_send(auth).unwrap();
        rx
    })
}

fn turn_on_with(
    auth: NotifyAuth,
    cx: &mut TestAppContext,
) -> (Option<String>, Option<&'static str>) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let s = setup(cx, &fake, dir.path());
    let asked = Rc::new(std::cell::Cell::new(0));
    s.app.update(s.cx, |a, _| {
        a.set_authorizer(answering(auth, asked.clone()))
    });
    s.app.update(s.cx, |a, cx| a.toggle_notifications(cx));
    s.cx.run_until_parked();
    assert_eq!(asked.get(), 1);
    s.app.read_with(s.cx, |a, _| {
        (a.notice().map(str::to_owned), a.notifications_notice())
    })
}

#[gpui::test]
fn denied_shows_a_notice_and_the_settings_line(cx: &mut TestAppContext) {
    let (notice, line) = turn_on_with(NotifyAuth::Denied, cx);
    let text = "Notifications are off for fleetd in System Settings › Notifications";
    assert_eq!(notice.as_deref(), Some(text));
    assert_eq!(line, Some(text));
}

#[gpui::test]
fn unbundled_shows_a_notice_and_the_settings_line(cx: &mut TestAppContext) {
    let (notice, line) = turn_on_with(NotifyAuth::Unbundled, cx);
    assert!(notice.as_deref().is_some_and(|n| n.contains("app bundle")));
    assert!(line.is_some_and(|l| l.contains("app bundle")));
}

#[gpui::test]
fn granted_shows_nothing(cx: &mut TestAppContext) {
    let (notice, line) = turn_on_with(NotifyAuth::Granted, cx);
    assert_eq!(notice, None);
    assert_eq!(line, None);
}

#[gpui::test]
fn the_settings_toggle_asks_too_and_turning_off_clears_the_line(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let s = setup(cx, &fake, dir.path());
    let asked = Rc::new(std::cell::Cell::new(0));
    s.app.update(s.cx, |a, _| {
        a.set_authorizer(answering(NotifyAuth::Denied, asked.clone()));
    });
    s.app
        .update(s.cx, |a, cx| {
            a.change_settings(vec![Change::Notifications(true)], cx)
        })
        .unwrap();
    s.cx.run_until_parked();
    assert_eq!(asked.get(), 1);
    assert!(
        s.app
            .read_with(s.cx, |a, _| a.notifications_notice())
            .is_some()
    );
    s.app
        .update(s.cx, |a, cx| {
            a.change_settings(vec![Change::Notifications(false)], cx)
        })
        .unwrap();
    s.cx.run_until_parked();
    assert_eq!(asked.get(), 1);
    assert_eq!(s.app.read_with(s.cx, |a, _| a.notifications_notice()), None);
}
