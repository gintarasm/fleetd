# 0159 — GUI notifications: per-run ids, withdrawal, and a visible permission state

**Status:** accepted · 2026-11-30 (UI Improvements 3, issues #242 and #243)

Amends [0042](0042-gui-agent-status.md) (its **Alerts** bullet and the "the toggle says so on stderr" consequence).

## Context

ADR 0042's notifications had two gaps found in the 2026-11-30 GUI review:

- Ids were `fleet-agent-{epoch}-{id}`. `session_epoch` restarts at 0 each launch, so the first target is epoch 1 in every run: a notification left from yesterday (on another daemon) opened today's agent with the same id. Nothing withdrew a notification, so "X needs you" stayed in Notification Center after X was answered or removed.
- Asking macOS for permission reported a refusal, and the unbundled run (`cargo run`), only on stderr, while the Settings window (ADR 0044) shows the toggle as on.

## Decision

- **Ids** are `fleet-agent-{nonce}-{target hash}-{agent id}`: `nonce` is drawn once per launch (`core::status::run_nonce`), the target hash is FNV-1a of the target's `Display`. A click is honoured only for this run's nonce and the target connected now (`alert_agent`); anything else is ignored.
- **Withdrawal:** an agent's delivered notification is removed when it stops needing you or is removed (`core::status::withdrawals`, from one status update to the next), when a pane showing it is focused in the active window, and every delivered notification goes when the session is replaced (none is about the new target).
- **Permission:** the authorization answer comes back to the main thread through a channel (as clicks do), from an injectable `attention::Authorizer`. It is asked when notifications are turned on (menu or Settings) and at launch while they are on. `Denied` and `Unbundled` show a notice ("Notifications are off for fleetd in System Settings › Notifications", or that the run has no app bundle) and the same line replaces the toggle's hint in Settings while notifications are on. The toggle stays on: the setting is the user's, and it works as soon as System Settings allows it.

## Consequences

- Notifications from earlier runs can no longer be clicked through; they go at the first connect (a session replace).
- Reconnecting withdraws the target's notifications too; anything still waiting is shown by the badge and the sidebar.
