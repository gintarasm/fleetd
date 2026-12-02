//! Settings, theme, zoom, exit toasts and dismissing errors.

use std::time::Instant;

use gpui::{Context, px};

use crate::app::theme::Theme;
use crate::core::config::{GuiConfig, load_config, remove_gui_keys};
use crate::core::feedback::{self, ExitNote};
use crate::core::settings::{Change, default_change, save_changes};
use crate::core::toasts::{ErrorKind, Top};
use crate::core::zoom::Zoom;

use super::AppState;

impl AppState {
    pub fn config(&self) -> &GuiConfig {
        &self.config
    }

    /// The theme the windows draw with.
    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Settings changes: the changed keys are written to `config.toml`,
    /// then take effect at once (the panes' font and Option as Meta here;
    /// the window's look and motion follow through its observer). Nothing
    /// changes if the file cannot be written.
    pub fn change_settings(
        &mut self,
        changes: Vec<Change>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mut next = self.config.clone();
        let keys: Vec<&str> = changes
            .into_iter()
            .filter_map(|c| c.apply(&mut next))
            .collect();
        if keys.is_empty() {
            return Ok(());
        }
        save_changes(&self.state_dir, &next, &keys)
            .map_err(|e| format!("cannot save the settings: {e}"))?;
        if keys.contains(&"theme") {
            crate::app::native::set_app_appearance(next.theme);
        }
        self.set_config(next, cx);
        Ok(())
    }

    /// Settings' Reset to default (#259): these keys go back to their
    /// defaults and are removed from `[gui]` (comments stay), then take
    /// effect at once. Nothing changes if the file cannot be written.
    pub fn reset_settings(&mut self, keys: &[&str], cx: &mut Context<Self>) -> Result<(), String> {
        let mut next = self.config.clone();
        for key in keys {
            if let Some(change) = default_change(key) {
                change.apply(&mut next);
            }
        }
        remove_gui_keys(&self.state_dir, keys)
            .map_err(|e| format!("cannot save the settings: {e}"))?;
        if next == self.config {
            return Ok(());
        }
        if next.theme != self.config.theme {
            crate::app::native::set_app_appearance(next.theme);
        }
        self.set_config(next, cx);
        Ok(())
    }

    /// Reads `config.toml` again (the Settings window opening): edits made
    /// to the file meanwhile take effect. A malformed file is left for the
    /// next launch to report; the settings in use stay.
    pub fn reload_config(&mut self, cx: &mut Context<Self>) {
        if let Ok(c) = load_config(&self.state_dir)
            && c != self.config
        {
            if c.theme != self.config.theme {
                crate::app::native::set_app_appearance(c.theme);
            }
            self.set_config(c, cx);
        }
    }

    fn set_config(&mut self, config: GuiConfig, cx: &mut Context<Self>) {
        let turned =
            (config.notifications != self.config.notifications).then_some(config.notifications);
        self.config = config;
        if let Some(on) = turned {
            self.notifications_turned(on, cx);
        }
        self.apply_pane_config(cx);
        // Focus mode dims the panes without focus.
        self.refresh_chrome(cx);
        cx.notify();
    }

    /// The exit toasts shown, oldest first.
    pub fn exit_toasts(&self) -> impl Iterator<Item = &ExitNote> {
        self.exit_toasts.items()
    }

    /// Agents that exited just now: a toast each (with Restart), and the
    /// celebration for a success when it is turned on. A clean finish (a
    /// done report, ADR 0193) is quiet: no toast. Toasts whose agent was
    /// restarted or removed meanwhile go.
    pub(super) fn show_exits(&mut self, exited: Vec<ExitNote>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut changed = false;
        for note in exited {
            if feedback::celebrates(self.config.celebrate, &note) {
                crate::app::native::play_sound(crate::app::native::CELEBRATION_SOUND);
                self.celebrating = Some((note.agent_id, now));
                changed = true;
            }
            if self.finish(note.agent_id) == Some(crate::core::finished::Finish::Clean) {
                continue;
            }
            self.exit_toasts.push(note, now);
            changed = true;
        }
        changed |= self.exit_toasts.prune(&self.agents, now);
        if changed {
            self.schedule_exit_expiry(cx);
            cx.notify();
        }
    }

    /// The config the panes follow: the settings, with the zoomed size.
    pub(super) fn pane_config(&self) -> GuiConfig {
        GuiConfig {
            font_size: self.zoom.size(self.config.font_size),
            ..self.config.clone()
        }
    }

    fn apply_pane_config(&mut self, cx: &mut Context<Self>) {
        let config = self.pane_config();
        for view in self.panes.values() {
            view.update(cx, |v, cx| v.apply_config(&config, cx));
        }
        let font = crate::app::fonts::terminal_font(&config.font_family, cx);
        for view in self.diff_panes.values() {
            view.update(cx, |v, cx| {
                v.set_font(font.clone(), px(config.font_size), cx)
            });
        }
    }

    /// ⌘+ / ⌘− / ⌘0: every pane's font follows at once (the next layout
    /// reflows the grid and resizes the agents). Not saved.
    pub fn zoom(&mut self, zoom: Zoom, cx: &mut Context<Self>) {
        if self.zoom.apply(zoom, self.config.font_size) {
            self.apply_pane_config(cx);
            cx.notify();
        }
    }

    /// Wakes once, when the oldest exit toast is due to go.
    fn schedule_exit_expiry(&mut self, cx: &mut Context<Self>) {
        self.exit_expiry = self.exit_toasts.next_expiry().map(|at| {
            cx.spawn(async move |this, cx| {
                let wait = at.saturating_duration_since(Instant::now());
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |s, cx| {
                    // The timer waited until `at`: prune as of then at least.
                    if s.exit_toasts.prune(&s.agents, Instant::now().max(at)) {
                        cx.notify();
                    }
                    s.schedule_exit_expiry(cx);
                });
            })
        });
    }

    /// The exit toast's ✕.
    pub fn dismiss_exit(&mut self, agent_id: u64, cx: &mut Context<Self>) {
        if self.exit_toasts.dismiss(agent_id) {
            self.schedule_exit_expiry(cx);
            cx.notify();
        }
    }

    /// The exit toast's Restart: the agent again (panes showing it
    /// follow), and the toast goes.
    pub fn restart_from_toast(&mut self, agent_id: u64, cx: &mut Context<Self>) {
        self.restart(agent_id);
        self.dismiss_exit(agent_id, cx);
    }

    /// The terminal font size the panes show (the configured one, zoomed).
    pub fn shown_font_size(&self) -> f32 {
        self.zoom.size(self.config.font_size)
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        self.session.set_palette(theme.palette);
        cx.set_global(theme);
        cx.notify();
    }

    /// Shows a config error from launch (also after the first connect).
    pub fn set_config_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.config_error = Some(message.clone());
        self.toasts.push_error(message, ErrorKind::Plain);
        cx.notify();
    }

    /// The error toast's ✕: the error shown goes, the next one (and any
    /// notice) stays.
    pub(in crate::app) fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        if self.toasts.dismiss_error() {
            cx.notify();
        }
    }

    /// The notice's ✕ (or its "Show in Settings").
    pub(in crate::app) fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        if self.toasts.dismiss_notice() {
            self.notice_expiry = None;
            cx.notify();
        }
    }

    /// Escape: closes the top toast (the error shown, else the notice).
    /// False if none showed, so the key goes on.
    pub(in crate::app) fn dismiss_top_toast(&mut self, cx: &mut Context<Self>) -> bool {
        match self.toasts.top() {
            Some(Top::Error) => self.dismiss_error(cx),
            Some(Top::Notice) => self.dismiss_notice(cx),
            None => return false,
        }
        true
    }
}
