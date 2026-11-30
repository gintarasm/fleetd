//! Roles (ADR 0135): listing, chips and spawning one.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::Context;

use crate::core::roles::{Preset, Roles, detect_presets, usable};
use crate::core::session::RolesReply;

use super::{AgentRoleJob, AppState, ListedRoles, MAX_ROLE_LISTS, SaveRoleJob};

impl AppState {
    /// The GUI's own command presets (ADR 0084): `[gui] presets`, else
    /// the agents found on `PATH`, looked for once per target on first use
    /// (a few `stat`s, never per frame). Only the fallback for a daemon
    /// from before roles (ADR 0135).
    fn local_presets(&mut self) -> Vec<Preset> {
        if let Some(presets) = &self.config.presets {
            return usable(presets);
        }
        match &self.detected_presets {
            Some((target, presets)) if *target == self.target => presets.clone(),
            _ => {
                let path = std::env::var_os("PATH").unwrap_or_default();
                let found = detect_presets(&self.target, &path, &self.home);
                self.detected_presets = Some((self.target.clone(), found.clone()));
                found
            }
        }
    }

    /// The roles as last listed from `dir` (its project roles are its
    /// checkout's), if they were.
    pub fn roles_for(&self, dir: &str) -> Option<&ListedRoles> {
        self.roles.get(dir.trim())
    }

    /// Each agent's role chip text (its `fleet.role`, ADR 0135), made when
    /// the list changes, not per frame.
    pub fn role_chips(&self) -> &HashMap<u64, gpui::SharedString> {
        &self.role_chips
    }

    pub(super) fn refresh_role_chips(&mut self) {
        self.role_chips = self
            .agents
            .iter()
            .filter_map(|r| {
                crate::core::roles::role_of(&r.info)
                    .map(|role| (r.info.id, gpui::SharedString::from(role.to_owned())))
            })
            .collect();
    }

    /// The roles as last listed from `dir`, or none yet (empty), and the
    /// list's [`ListedRoles::seq`] (0: none).
    pub fn roles_in(&self, dir: &str) -> (Arc<Roles>, u64) {
        match self.roles_for(dir) {
            Some(l) => (Arc::clone(&l.roles), l.seq),
            None => {
                static NONE: std::sync::OnceLock<Arc<Roles>> = std::sync::OnceLock::new();
                (Arc::clone(NONE.get_or_init(Arc::default)), 0)
            }
        }
    }

    /// How many role lists arrived this session: a list whose
    /// [`ListedRoles::seq`] is above a view's count arrived after it opened.
    pub fn roles_seq(&self) -> u64 {
        self.roles_seq
    }

    /// Bumped each time a list changes: views showing roles follow.
    pub fn roles_generation(&self) -> u64 {
        self.roles_generation
    }

    /// Lists the roles again from `dir` (where project roles are looked
    /// up; `""` for none), each folder's list kept apart. Cheap, so every
    /// opening of a view that shows roles asks (a hand edit shows at the
    /// next open); never at launch. A daemon from before roles gives the
    /// GUI's own presets; a failure too, with a note.
    pub fn fetch_roles(&mut self, dir: &str, cx: &mut Context<Self>) {
        let key = dir.trim().to_owned();
        let job = self.session.list_roles(self.expand(&key));
        let epoch = self.session_epoch;
        self.roles_asks += 1;
        let asked = self.roles_asks;
        self.roles_asked.insert(key.clone(), asked);
        cx.spawn(async move |this, cx| {
            let listed = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |s, cx| {
                if s.session_epoch != epoch || s.roles_asked.get(&key) != Some(&asked) {
                    return;
                }
                let roles = match listed {
                    Ok(RolesReply::Listed(list)) => Roles::from_list(list),
                    Ok(RolesReply::Unsupported) => Roles::fallback(&s.local_presets()),
                    Err(e) => {
                        eprintln!("fleet-gui: cannot list roles: {e}");
                        Roles::unlisted(&s.local_presets(), &e)
                    }
                };
                s.set_roles_for(&key, roles, cx);
            });
        })
        .detach();
    }

    /// Sets the roles as listed from `dir`.
    pub fn set_roles_for(&mut self, dir: &str, roles: Roles, cx: &mut Context<Self>) {
        // A handful of folders per session; a runaway list starts over.
        if self.roles.len() >= MAX_ROLE_LISTS {
            self.roles.clear();
        }
        self.roles_seq += 1;
        let seq = self.roles_seq;
        let key = dir.trim().to_owned();
        let same = self.roles.get(&key).is_some_and(|l| *l.roles == roles);
        match self.roles.get_mut(&key) {
            // The same list: only its arrival is newer.
            Some(l) if same => l.seq = seq,
            _ => {
                self.roles.insert(
                    key,
                    ListedRoles {
                        roles: Arc::new(roles),
                        seq,
                    },
                );
            }
        }
        // A view waiting for a fresh list follows even an unchanged one.
        self.roles_generation += 1;
        cx.notify();
    }

    /// Spawns a role into the focused pane at its size (ADR 0135), as
    /// [`AppState::spawn`].
    pub fn spawn_role(
        &mut self,
        req: fleet_proto::SpawnRole,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let pane = self.tabs.focused();
        self.terminal_in(pane, cx);
        let (cols, rows) = self
            .panes
            .get(&pane)
            .and_then(|v| v.read(cx).grid())
            .unwrap_or((80, 24));
        let cwd = self.expand(&req.cwd);
        let from_dir = self.expand(&req.from_dir);
        let recent = if cwd.is_empty() {
            from_dir.clone()
        } else {
            cwd.clone()
        };
        let req = fleet_proto::SpawnRole {
            cwd: self.spawn_dir(&cwd),
            from_dir,
            ..req
        };
        self.session.spawn_role(req, cols, rows, pane)?;
        self.pane_sync.spawn_started(pane, recent);
        self.refresh_chrome(cx);
        cx.notify();
        Ok(())
    }

    /// A job reading `agent_id`'s role snapshot (Duplicate, Save as role).
    pub fn agent_role_job(&self, agent_id: u64) -> AgentRoleJob {
        self.session.agent_role(agent_id)
    }

    /// A job writing a user role (Save as role).
    pub fn save_role_job(&self, req: fleet_proto::SaveRole) -> SaveRoleJob {
        self.session.save_role(req)
    }
}
