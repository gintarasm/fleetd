//! The sheets over the panes: connect, New agent, Rename, Answer, Edit
//! Labels, Send to Agents, the kill question, and the ⌘/ cheat sheet's
//! toggle.

use fleet_client::names::name_of;
use gpui::{App, AppContext, Context, Entity, Window};

use super::{Modal, Workspace};
use crate::app::answer_sheet::{ALREADY_SENT, AnswerEvent, AnswerSheet};
use crate::app::connect::{ConnectEvent, ConnectSheet, StartupAttempt, new_sheet, switch_target};
use crate::app::keymap;
use crate::app::keymap::{AnswerChoice, Kill, NewAgent, NewTerminal, SendToAgents};
use crate::app::kill_sheet::{self, KillEvent, KillSheet};
use crate::app::labels_sheet::{LabelsEvent, LabelsSheet};
use crate::app::new_agent::{NewAgentSheet, SheetEvent, SheetSetup};
use crate::app::rename::{RenameEvent, RenameSheet};
use crate::app::save_role_sheet::{SaveRoleEvent, SaveRoleSheet};
use crate::app::send_sheet::{SendEvent, SendSheet};
use crate::app::sidebar_view::SidebarRing;
use crate::core::broadcast::sendable;
use crate::core::config::{save_confirm_kill, save_connection};
use crate::core::kill::{KillFlow, kill_flow};
use crate::core::question::open_question;
use crate::core::roles::{Prefill, SaveDraft, role_of};
use crate::core::sidebar::program_and_id;
use crate::core::status::Subject;
use crate::core::target::Target;

impl Workspace {
    pub fn sheet(&self) -> Option<&Entity<NewAgentSheet>> {
        match &self.modal {
            Some(Modal::NewAgent(s, _)) => Some(s),
            _ => None,
        }
    }

    /// The Save as role sheet, while it is open.
    pub fn save_role_sheet(&self) -> Option<&Entity<SaveRoleSheet>> {
        match &self.modal {
            Some(Modal::SaveRole(s, _)) => Some(s),
            _ => None,
        }
    }

    pub fn rename_sheet(&self) -> Option<&Entity<RenameSheet>> {
        match &self.modal {
            Some(Modal::Rename(s, _)) => Some(s),
            _ => None,
        }
    }

    pub fn labels_sheet(&self) -> Option<&Entity<LabelsSheet>> {
        match &self.modal {
            Some(Modal::Labels(s, _)) => Some(s),
            _ => None,
        }
    }

    pub fn connect_sheet(&self) -> Option<&Entity<ConnectSheet>> {
        match &self.modal {
            Some(Modal::Connect(s, _)) => Some(s),
            _ => None,
        }
    }

    /// The connect sheet is drawn (not a quiet startup attempt).
    pub fn connect_sheet_shown(&self, cx: &App) -> bool {
        self.connect_sheet()
            .is_some_and(|sheet| !sheet.read(cx).quiet)
    }

    pub fn kill_sheet(&self) -> Option<&Entity<KillSheet>> {
        match &self.modal {
            Some(Modal::Kill(s, _)) => Some(s),
            _ => None,
        }
    }

    /// The Send to Agents sheet, while it is open.
    pub fn send_sheet(&self) -> Option<&Entity<SendSheet>> {
        match &self.modal {
            Some(Modal::Send(s, _)) => Some(s),
            _ => None,
        }
    }

    /// ⌘/: shows the cheat sheet of every key binding, or hides it.
    pub fn toggle_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.modal, Some(Modal::Shortcuts(..))) {
            self.close_modal(window, cx);
        } else if !self.has_modal() {
            let handle = cx.focus_handle();
            window.focus(&handle);
            self.modal = Some(Modal::Shortcuts(keymap::cheat_sheet(cx), handle));
        }
        cx.notify();
    }

    /// Opens the connect sheet (or brings it up), showing `reason`.
    pub fn open_connect_sheet(
        &mut self,
        reason: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Modal::Connect(sheet, _)) = &self.modal {
            let sheet = sheet.clone();
            sheet.update(cx, |s, cx| {
                if reason.is_some() {
                    s.reason = reason;
                }
                s.quiet = false;
                cx.notify();
            });
            sheet.read(cx).focus(window, cx);
            cx.notify();
            return;
        }
        // Over everything else: whatever was open closes.
        self.close_modal(window, cx);
        let Some(sheet) = self.install_connect_sheet(reason, window, cx) else {
            return;
        };
        sheet.read(cx).focus(window, cx);
    }

    /// The launch: connects to `saved` (or a local fleetd that answers),
    /// showing the connect sheet if that takes a while or fails.
    pub fn start_up(&mut self, saved: Option<Target>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sheet) = self.install_connect_sheet(None, window, cx) {
            sheet.update(cx, |s, cx| s.startup(saved, cx));
        }
    }

    /// [`Workspace::start_up`] for a connect that started before the
    /// window opened.
    pub fn start_up_from(
        &mut self,
        attempt: StartupAttempt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sheet) = self.install_connect_sheet(None, window, cx) {
            sheet.update(cx, |s, cx| s.startup_from(attempt, cx));
        }
    }

    fn install_connect_sheet(
        &mut self,
        reason: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ConnectSheet>> {
        let sheet = new_sheet(reason, cx)?;
        let events = cx.subscribe_in(&sheet, window, Self::connect_event);
        // A quiet startup sheet appearing takes the keyboard.
        let shown = cx.observe_in(&sheet, window, |_, sheet, window, cx| {
            let visible = !sheet.read(cx).quiet;
            let field = sheet.read(cx).remote.read(cx).focus_handle().clone();
            if visible && !field.contains_focused(window, cx) {
                window.focus(&field);
            }
            cx.notify();
        });
        self.modal = Some(Modal::Connect(sheet.clone(), [events, shown]));
        cx.notify();
        Some(sheet)
    }

    fn connect_event(
        &mut self,
        _sheet: &Entity<ConnectSheet>,
        event: &ConnectEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ConnectEvent::Connected { target, save } => {
                if *save {
                    let dir = self.app.read(cx).state_dir().to_owned();
                    if let Err(e) = save_connection(&dir, target) {
                        eprintln!("fleet-gui: cannot save the connection: {e}");
                    }
                }
                switch_target(target.clone(), cx);
            }
            ConnectEvent::Dismiss => {}
        }
        self.close_modal(window, cx);
    }

    pub fn open_new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_agent_with(Prefill::default(), window, cx);
    }

    /// The New agent sheet, its fields prefilled from a role or an agent
    /// being duplicated (ADR 0084, 0135). An open sheet is only focused.
    /// The roles are listed again from its folder; the list that comes
    /// back reaches the sheet through [`Workspace::follow_roles`].
    pub fn open_new_agent_with(
        &mut self,
        mut prefill: Prefill,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.modal {
            Some(Modal::Connect(..)) => return,
            Some(Modal::NewAgent(sheet, _)) => {
                sheet.read(cx).focus(window, cx);
                return;
            }
            // It opens over any other (which closes).
            _ => self.drop_modal(cx),
        }
        let app = self.app.read(cx);
        // In a project its default folder comes first (projects spec §4);
        // else Settings › Agents' default folder beats the recent one (a
        // default: a role's own folder still replaces either).
        let project_dir = app
            .current_project()
            .and_then(|p| p.start_folder())
            .map(str::to_owned);
        if prefill.dir.is_none() && prefill.lookup_dir.is_none() {
            if let Some(dir) = project_dir {
                prefill.lookup_dir = Some(dir);
            } else if !app.config.default_dir.is_empty() {
                prefill.lookup_dir = Some(app.config.default_dir.clone());
            }
        }
        let dirs = app.dir_choices();
        let folder = prefill
            .dir
            .clone()
            .or_else(|| prefill.lookup_dir.clone())
            .unwrap_or_else(|| dirs.first().cloned().unwrap_or_default());
        let setup = SheetSetup {
            default_command: app.config.default_command.clone(),
            dirs,
            recent_commands: app.recent_commands(),
            roles_seq: app.roles_seq(),
            prefill,
            worktree: self.worktree_setup(cx),
        };
        let target = app.target.clone();
        let taken = app.live_names();
        let sheet = cx.new(|cx| NewAgentSheet::new(setup, &target, taken, cx));
        let sub = cx.subscribe_in(&sheet, window, Self::sheet_event);
        // The folder's roles as last listed show at once (a waiting role
        // is picked from them only if they have it); the fresh list
        // follows through `follow_roles`.
        let (roles, seq) = self.app.read(cx).roles_in(&folder);
        if seq > 0 {
            sheet.update(cx, |s, cx| s.set_roles(roles, seq, window, cx));
        }
        sheet.read(cx).focus(window, cx);
        self.modal = Some(Modal::NewAgent(sheet, sub));
        self.app.update(cx, |a, cx| a.fetch_roles(&folder, cx));
        cx.notify();
    }

    /// Save as Role… for an agent (row and pane menus, palette): its
    /// command, folder and labels, or, for an agent with a role, its
    /// snapshot under `<role>-copy`.
    pub fn save_as_role(&mut self, agent_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        let Some(info) = self
            .app
            .read(cx)
            .agents
            .iter()
            .find(|r| r.info.id == agent_id)
            .map(|r| r.info.clone())
        else {
            return;
        };
        if role_of(&info).is_none() {
            self.open_save_role(SaveDraft::from_agent(&info), window, cx);
            return;
        }
        let job = self.app.read(cx).agent_role_job(agent_id);
        let epoch = self.epoch;
        cx.spawn_in(window, async move |this, cx| {
            let snap = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.epoch != epoch || this.has_modal() {
                    return;
                }
                let draft = match snap {
                    Ok(Some(snap)) => SaveDraft::from_snapshot(&snap, &info.cwd),
                    // No snapshot (an old daemon, or none stored): its argv.
                    Ok(None) | Err(_) => SaveDraft::from_agent(&info),
                };
                this.open_save_role(draft, window, cx);
            });
        })
        .detach();
    }

    /// Save as Role… (palette): the focused pane's agent.
    pub(super) fn save_as_role_pane(
        &mut self,
        _: &crate::app::keymap::SaveAsRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let app = self.app.read(cx);
        if let Some(agent_id) = app.layout().agent(app.focused()) {
            self.save_as_role(agent_id, window, cx);
        }
    }

    /// Opens the Save as role sheet with `draft`.
    pub(super) fn open_save_role(
        &mut self,
        draft: SaveDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal() {
            return;
        }
        let sheet = cx.new(|cx| SaveRoleSheet::new(draft, cx));
        let sub = cx.subscribe_in(&sheet, window, Self::save_role_event);
        sheet.read(cx).focus(window, cx);
        self.modal = Some(Modal::SaveRole(sheet, sub));
        cx.notify();
    }

    fn save_role_event(
        &mut self,
        sheet: &Entity<SaveRoleSheet>,
        event: &SaveRoleEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SaveRoleEvent::Save(req) = event else {
            self.close_modal(window, cx);
            return;
        };
        let name = req
            .spec
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_default();
        let job = self.app.read(cx).save_role_job((**req).clone());
        let sheet = sheet.clone();
        cx.spawn_in(window, async move |this, cx| {
            let saved = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let open = this.save_role_sheet() == Some(&sheet);
                match saved {
                    Ok(()) => {
                        if open {
                            this.close_modal(window, cx);
                        }
                        this.app.update(cx, |a, cx| {
                            a.show_roles_notice(format!("Saved role {name:?}"), cx);
                        });
                    }
                    Err(e) if open => sheet.update(cx, |s, cx| s.failed(e, cx)),
                    Err(e) => this.app.update(cx, |a, cx| a.show_error(e, cx)),
                }
            });
        })
        .detach();
    }

    /// A newer list of roles reached [`AppState`]: the open New agent
    /// sheet, the split choosers and the palette show it.
    pub(super) fn follow_roles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.app.read(cx).roles_generation();
        if generation == self.roles_seen {
            return;
        }
        self.roles_seen = generation;
        // Each view gets the list of its own folder.
        if let Some(sheet) = self.sheet().cloned() {
            let dir = sheet.read(cx).roles_dir().to_owned();
            let (roles, seq) = self.app.read(cx).roles_in(&dir);
            if seq > 0 {
                sheet.update(cx, |s, cx| s.set_roles(roles, seq, window, cx));
            }
        }
        self.refresh_choosers(cx);
        self.refresh_palette_roles(window, cx);
    }

    /// Opens the Rename sheet for an agent (a double-click on its name, or
    /// Rename… in a menu).
    pub fn open_rename(&mut self, agent_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        let Some(info) = self
            .app
            .read(cx)
            .agents
            .iter()
            .find(|r| r.info.id == agent_id)
            .map(|r| r.info.clone())
        else {
            return;
        };
        let name = name_of(&info).unwrap_or_default().to_owned();
        let what = program_and_id(&info);
        let subject = Subject::of(&info);
        let sheet = cx.new(|cx| RenameSheet::new(agent_id, name, what, subject, cx));
        let sub = cx.subscribe_in(&sheet, window, Self::rename_event);
        sheet.read(cx).focus(window, cx);
        self.modal = Some(Modal::Rename(sheet, sub));
        cx.notify();
    }

    fn rename_event(
        &mut self,
        sheet: &Entity<RenameSheet>,
        event: &RenameEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let RenameEvent::Rename { agent_id, name } = event else {
            self.close_modal(window, cx);
            return;
        };
        let job = self.app.read(cx).rename_job(*agent_id, name.clone());
        let sheet = sheet.clone();
        cx.spawn_in(window, async move |this, cx| {
            let done = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let open = this.rename_sheet() == Some(&sheet);
                match done {
                    Ok(()) if open => this.close_modal(window, cx),
                    Ok(()) => {}
                    Err(e) if open => sheet.update(cx, |s, cx| s.failed(e, cx)),
                    Err(e) => this.show_refusal("rename", e, cx),
                }
            });
        })
        .detach();
    }

    /// A sheet's request failed after the sheet closed: a toast.
    fn show_refusal(&mut self, verb: &str, e: String, cx: &mut Context<Self>) {
        self.app
            .update(cx, |a, cx| a.show_error(format!("{verb} failed: {e}"), cx));
    }

    /// Opens the Answer sheet for an agent's open question (Reply… on its
    /// row, header or graph card, ADR 0078).
    pub fn open_answer(&mut self, agent_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        let Some(info) = self
            .app
            .read(cx)
            .agents
            .iter()
            .find(|r| r.info.id == agent_id)
            .map(|r| r.info.clone())
        else {
            return;
        };
        let Some(question) = open_question(&info) else {
            return;
        };
        let what = format!(
            "{} · {}",
            name_of(&info).unwrap_or(&info.program),
            program_and_id(&info)
        );
        let sheet = cx.new(|cx| AnswerSheet::new(agent_id, what, question, cx));
        let sub = cx.subscribe_in(&sheet, window, Self::answer_event);
        sheet.read(cx).focus(window, cx);
        self.modal = Some(Modal::Answer(sheet, sub));
        cx.notify();
    }

    pub fn answer_sheet(&self) -> Option<&Entity<AnswerSheet>> {
        match &self.modal {
            Some(Modal::Answer(s, _)) => Some(s),
            _ => None,
        }
    }

    fn answer_event(
        &mut self,
        sheet: &Entity<AnswerSheet>,
        event: &AnswerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let AnswerEvent::Send {
            agent_id,
            question,
            text,
        } = event
        else {
            self.close_modal(window, cx);
            return;
        };
        let (agent_id, question) = (*agent_id, *question);
        // On its way: the row and pane show it, and take no other answer.
        let Some(sent_at) = self
            .app
            .update(cx, |a, cx| a.mark_answered(agent_id, question, text, cx))
        else {
            sheet.update(cx, |s, cx| s.failed(ALREADY_SENT.to_owned(), cx));
            return;
        };
        let job = self
            .app
            .read(cx)
            .answer_job(agent_id, question, text.clone());
        let sheet = sheet.clone();
        cx.spawn_in(window, async move |this, cx| {
            let done = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let open = this.answer_sheet() == Some(&sheet);
                if done.is_err() {
                    this.app
                        .update(cx, |a, cx| a.answer_failed(agent_id, question, sent_at, cx));
                }
                match done {
                    Ok(()) if open => this.close_modal(window, cx),
                    Ok(()) => {}
                    Err(e) if open => {
                        sheet.update(cx, |s, cx| s.failed(e, cx));
                        this.follow_answer_question(cx);
                    }
                    Err(e) => this.show_refusal("answer", e, cx),
                }
            });
        })
        .detach();
    }

    /// The open Answer sheet's question closed (answered elsewhere, or
    /// its agent went): the sheet stays with the typed answer, saying it
    /// was not sent (#235). Not while its own answer is on the way: that
    /// closes the question too.
    pub(super) fn follow_answer_question(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.answer_sheet().cloned() else {
            return;
        };
        let s = sheet.read(cx);
        if s.saving || s.closed {
            return;
        }
        let open = self
            .app
            .read(cx)
            .agents
            .iter()
            .find(|r| r.info.id == s.agent_id)
            .and_then(|r| open_question(&r.info))
            .is_some_and(|q| q.id == s.question.id);
        if !open {
            sheet.update(cx, |s, cx| s.question_closed(cx));
        }
    }

    /// A click on a choice button: answers question `question` of
    /// `agent_id` with it (ADR 0078).
    pub fn answer_with(
        &mut self,
        agent_id: u64,
        question: u64,
        text: String,
        cx: &mut Context<Self>,
    ) -> bool {
        self.app
            .update(cx, |a, cx| a.answer(agent_id, question, text, cx))
    }

    /// The agent whose question ⌃⌥1…⌃⌥6 and ⌃⌥↩ answer (ADR 0190): the
    /// keyboard row while the sidebar list has the keyboard, else the
    /// focused pane's.
    ///
    /// The row only while it is drawn with the ring, which is where its
    /// hints show: a row hidden in a collapsed group takes no answer. The
    /// pane shows its hints only while it has the keyboard.
    fn question_target(&self, window: &Window, cx: &App) -> Option<u64> {
        if self.sidebar_focus.is_focused(window) {
            let groups = self.sidebar_groups(cx);
            return match self.sidebar_ring(&groups, cx) {
                Some(SidebarRing::Row(row)) => Some(row),
                _ => None,
            };
        }
        let app = self.app.read(cx);
        app.layout().agent(app.focused())
    }

    /// More or Less on a row's question (ADR 0190); only questions still
    /// open are remembered.
    pub fn toggle_question_more(&mut self, agent: u64, question: u64, cx: &mut Context<Self>) {
        if !self.expanded_questions.remove(&(agent, question)) {
            self.expanded_questions.insert((agent, question));
        }
        let app = self.app.read(cx);
        self.expanded_questions
            .retain(|&(a, q)| app.question_of(a).is_some_and(|s| s.id == q));
        cx.notify();
    }

    /// ⌃⌥1…⌃⌥6: answers with that choice (ADR 0190).
    pub fn answer_choice(&mut self, a: &AnswerChoice, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        let picked = self.question_target(window, cx).and_then(|agent| {
            let q = self.app.read(cx).question_of(agent)?;
            let choice = q.choices.get(a.number.checked_sub(1)?)?;
            Some((agent, q.id, choice.label.to_string()))
        });
        let notice = match picked {
            Some((agent, question, text)) => {
                if self.answer_with(agent, question, text, cx) {
                    return;
                }
                "Already answered; waiting for the agent"
            }
            None => "No choice to answer with",
        };
        self.app
            .update(cx, |a, cx| a.show_notice(notice.to_owned(), cx));
    }

    /// ⌃⌥↩: Reply… (ADR 0190).
    pub fn reply_to_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        let asked = self
            .question_target(window, cx)
            .filter(|&agent| self.app.read(cx).question_of(agent).is_some());
        match asked {
            Some(agent) => self.open_answer(agent, window, cx),
            None => self.app.update(cx, |a, cx| {
                a.show_notice("No question to answer".to_owned(), cx)
            }),
        }
    }

    /// Opens the Edit Labels sheet for an agent (Edit Labels… in the row
    /// and pane menus).
    pub fn open_labels(&mut self, agent_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        let Some(info) = self
            .app
            .read(cx)
            .agents
            .iter()
            .find(|r| r.info.id == agent_id)
            .map(|r| r.info.clone())
        else {
            return;
        };
        let what = match name_of(&info) {
            Some(name) => format!("{name} · {}", program_and_id(&info)),
            None => program_and_id(&info),
        };
        let sheet = cx.new(|cx| LabelsSheet::new(agent_id, info.labels.clone(), what, cx));
        let sub = cx.subscribe_in(&sheet, window, Self::labels_event);
        sheet.read(cx).focus(window, cx);
        self.modal = Some(Modal::Labels(sheet, sub));
        cx.notify();
    }

    fn labels_event(
        &mut self,
        sheet: &Entity<LabelsSheet>,
        event: &LabelsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let LabelsEvent::Save { agent_id, edit } = event else {
            self.close_modal(window, cx);
            return;
        };
        if edit.is_empty() {
            self.close_modal(window, cx);
            return;
        }
        let job = self
            .app
            .read(cx)
            .labels_job(*agent_id, edit.set.clone(), edit.remove.clone());
        let sheet = sheet.clone();
        cx.spawn_in(window, async move |this, cx| {
            let done = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let open = this.labels_sheet() == Some(&sheet);
                match done {
                    Ok(()) if open => this.close_modal(window, cx),
                    Ok(()) => {}
                    Err(e) if open => sheet.update(cx, |s, cx| s.failed(e, cx)),
                    Err(e) => this.show_refusal("edit labels", e, cx),
                }
            });
        })
        .detach();
    }

    /// Opens Send to Agents… with `preselect` checked (those running).
    /// Not over a sheet, and not without a running agent.
    pub fn open_send(&mut self, preselect: &[u64], window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        if !self.app.read(cx).agents.iter().any(sendable) {
            self.app.update(cx, |a, cx| {
                a.show_error("No running agent to send to.".to_owned(), cx);
            });
            return;
        }
        let app = self.app.clone();
        let sheet = cx.new(|cx| SendSheet::new(app, preselect, cx));
        let sub = cx.subscribe_in(&sheet, window, Self::send_event);
        sheet.read(cx).focus(window, cx);
        self.modal = Some(Modal::Send(sheet, sub));
        cx.notify();
    }

    /// ⇧⌘M: Send to Agents…, the sidebar's selection checked.
    pub(super) fn send_to_agents(
        &mut self,
        _: &SendToAgents,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preselect = self.row_selection.ids().to_vec();
        self.open_send(&preselect, window, cx);
    }

    fn send_event(
        &mut self,
        _sheet: &Entity<SendSheet>,
        event: &SendEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let SendEvent::Send(plan) = event {
            self.app.update(cx, |a, cx| a.send_text(plan, cx));
        }
        self.close_modal(window, cx);
    }

    pub(super) fn new_agent(&mut self, _: &NewAgent, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_agent(window, cx);
    }

    /// ⌘T: a plain login shell, focused (see [`AppState::new_terminal`]).
    pub fn open_new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        if let Err(e) = self.app.update(cx, |a, cx| a.new_terminal(cx)) {
            self.app.update(cx, |a, cx| a.show_error(e, cx));
        }
        self.focus_current(window, cx);
        cx.notify();
    }

    pub(super) fn new_terminal(
        &mut self,
        _: &NewTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_new_terminal(window, cx);
    }

    fn sheet_event(
        &mut self,
        sheet: &Entity<NewAgentSheet>,
        event: &SheetEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SheetEvent::FolderChanged(dir) => {
                let dir = dir.clone();
                self.app.update(cx, |a, cx| a.fetch_roles(&dir, cx));
                return;
            }
            SheetEvent::ShowRoleSettings => {
                self.close_modal(window, cx);
                crate::app::settings_window::open_settings_at(
                    crate::core::settings::Section::Roles,
                    cx,
                );
                return;
            }
            SheetEvent::SaveAsRole(draft) => {
                let draft = SaveDraft::clone(draft);
                self.close_modal(window, cx);
                self.open_save_role(draft, window, cx);
                return;
            }
            _ => {}
        }
        self.remember_worktree(sheet, cx);
        match event {
            SheetEvent::Cancel => {}
            SheetEvent::FolderChanged(_)
            | SheetEvent::ShowRoleSettings
            | SheetEvent::SaveAsRole(_) => return,
            SheetEvent::SpawnRole(req) => {
                let result = self.app.update(cx, |a, cx| a.spawn_role(req.clone(), cx));
                if let Err(e) = result {
                    sheet.update(cx, |s, cx| s.set_error(e, cx));
                    return;
                }
            }
            SheetEvent::SpawnInWorktree {
                req,
                command,
                worktree,
            } => self.spawn_in_worktree(req, command, worktree, window, cx),
            SheetEvent::Spawn { req, command } => {
                let result = self.app.update(cx, |a, cx| {
                    a.spawn_from_sheet(req.clone(), command.clone(), cx)
                });
                if let Err(e) = result {
                    sheet.update(cx, |s, cx| s.set_error(e, cx));
                    return;
                }
            }
        }
        self.close_modal(window, cx);
    }

    /// Asks before killing (only the question's Kill kills), unless
    /// `[gui] confirm_kill` is off.
    pub(super) fn kill(&mut self, action: &Kill, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_modal() {
            return;
        }
        let agent_id = action.agent_id;
        let app = self.app.read(cx);
        match kill_flow(app.config.confirm_kill) {
            KillFlow::Kill => app.kill(agent_id),
            KillFlow::Ask => {
                let question = kill_sheet::question(app, agent_id);
                let sheet = cx.new(|cx| KillSheet::new(agent_id, question, cx));
                let sub = cx.subscribe_in(&sheet, window, Self::kill_event);
                sheet.read(cx).focus(window);
                self.modal = Some(Modal::Kill(sheet, sub));
            }
        }
        cx.notify();
    }

    pub(super) fn kill_event(
        &mut self,
        sheet: &Entity<KillSheet>,
        event: &KillEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let KillEvent::Kill { dont_ask } = *event {
            let agent_ids = sheet.read(cx).agent_ids.clone();
            self.app.update(cx, |a, _| {
                if dont_ask {
                    a.config.confirm_kill = false;
                    if let Err(e) = save_confirm_kill(a.state_dir(), false) {
                        eprintln!("fleet-gui: cannot save confirm_kill: {e}");
                    }
                }
                for id in agent_ids {
                    a.kill(id);
                }
            });
        }
        self.close_modal(window, cx);
    }
}
