//! Role agents in the node (ADR 0133, the M4b spec §3): spawning with a
//! [`RoleStamp`] (`fleet.role` and the snapshot row, stored with the agent
//! row), the caller's role for `spawnable_by`, and a role agent's restart
//! from its role's current definition or its snapshot.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use fleet_proto::{AgentInfo, AttachOk, PendingSpawn, RoleSnapshot, SpawnAgent};
use prost::Message;

use super::{ConnId, Node, Subscription, check_labels, invalid, lock, store_err, unix_ms_now};
use crate::roles::{
    self, Context, ModuleRoles, RealFs, RoleStamp, Source, SpawnableBy, may_spawn, rebuild,
};
use crate::scope::{self, Caller};
use crate::store::{Labels, RoleRow};

/// The label the core sets on a role agent (0130 §3).
pub const ROLE_LABEL: &str = "fleet.role";

/// The store row of `stamp`.
pub(super) fn row(stamp: &RoleStamp) -> RoleRow {
    RoleRow {
        role: stamp.role.clone(),
        source: stamp.source.to_proto() as i32,
        manages: stamp.manages.to_proto() as i32,
        snapshot: stamp.snapshot.encode_to_vec(),
    }
}

/// A role that manages the fleet is started by the user only (its
/// `spawnable_by` is exactly `["user"]`); this holds it even if a check
/// before it was wrong (ADR 0133).
fn refuse_fleet_child(caller: Caller, stamp: &RoleStamp) -> io::Result<()> {
    if matches!(caller, Caller::Agent(_)) && stamp.manages == roles::Manages::Fleet {
        return Err(scope::forbidden(format!(
            "role {} manages the fleet: only the user starts it",
            stamp.role
        )));
    }
    Ok(())
}

fn env_map(env: BTreeMap<String, String>) -> std::collections::HashMap<String, String> {
    env.into_iter().collect()
}

impl Node {
    /// The state folder: where user roles and `config.toml` are read.
    pub fn state_dir(&self) -> &std::path::Path {
        &self.state_dir
    }

    /// A variable of the agents' base environment (the login shell's,
    /// ADR 0024), else the daemon's own.
    fn base_var(&self, key: &str) -> Option<OsString> {
        let login = self.base_env.wait();
        login
            .as_ref()
            .and_then(|vars| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
            .or_else(|| std::env::var_os(key))
    }

    /// Where built-in role programs are looked for: the agents' `PATH`
    /// and the usual install folders ([`roles::program_dirs`]).
    pub fn role_program_dirs(&self) -> Vec<PathBuf> {
        let path = self.base_var("PATH").unwrap_or_default();
        roles::program_dirs(&path, &self.role_home())
    }

    /// The roles of the enabled modules (ADR 0186), reading and hashing
    /// their folders: call it off the async threads. `Err` when the
    /// installed modules cannot be listed.
    pub fn module_roles(&self) -> Result<Vec<ModuleRoles>, String> {
        let records = self
            .modules()
            .map_err(|e| format!("cannot read the installed modules: {e}"))?;
        Ok(roles::installed_modules(&self.state_dir, &records))
    }

    /// The home folder `~` in a role's `cwd` stands for: the agents'.
    pub fn role_home(&self) -> PathBuf {
        self.base_var("HOME").map(PathBuf::from).unwrap_or_default()
    }

    /// Agent `a`'s role from its snapshot row (name and source), for
    /// `spawnable_by`; `None` for an agent without a role.
    pub fn role_of(&self, a: u64) -> io::Result<Option<(String, Source)>> {
        let head = lock(&self.store).role_head(a).map_err(store_err)?;
        Ok(head.and_then(|(name, source, _)| {
            let source = fleet_proto::RoleSource::try_from(source).ok()?;
            Some((name, Source::from_proto(source)?))
        }))
    }

    /// The snapshot agent `id` was spawned with, if it has a role.
    pub fn role_snapshot(&self, id: u64) -> io::Result<Option<RoleSnapshot>> {
        let row = lock(&self.store).role(id).map_err(store_err)?;
        row.map(|r| {
            RoleSnapshot::decode(r.snapshot.as_slice())
                .map_err(|e| invalid(format!("agent {id}'s role snapshot is unreadable: {e}")))
        })
        .transpose()
    }

    /// Whether `caller` may start role `name` (from `source`) with its
    /// `spawnable_by`: `forbidden:` if not. An agent counts with the role
    /// of its own snapshot.
    pub fn may_spawn_role(
        &self,
        caller: Caller,
        name: &str,
        source: Source,
        spawnable_by: &SpawnableBy,
    ) -> io::Result<()> {
        let own = match caller {
            Caller::User => None,
            Caller::Agent(a) => self.role_of(a)?,
        };
        let who = match (caller, &own) {
            (Caller::User, _) => roles::Caller::User,
            (Caller::Agent(_), own) => {
                roles::Caller::Agent(own.as_ref().map(|(n, s)| (n.as_str(), *s)))
            }
        };
        may_spawn(name, source, spawnable_by, who).map_err(scope::forbidden)
    }

    /// [`Node::precheck_spawn`] of a role spawn: the pending spawn names
    /// the role and carries its `fleet.role`.
    pub fn precheck_role_spawn(
        &self,
        caller: Caller,
        req: &SpawnAgent,
        stamp: &RoleStamp,
    ) -> io::Result<PendingSpawn> {
        let mut pending = self.precheck_spawn(caller, req)?;
        pending.labels.insert(ROLE_LABEL.into(), stamp.role.clone());
        pending.role = stamp.role.clone();
        pending.model = stamp.snapshot.model.clone();
        pending.ends_on_done = roles::ends_on_done(&stamp.snapshot);
        Ok(pending)
    }

    /// [`Node::spawn_by`] of a role: the labels narrowed as for any spawn,
    /// then `fleet.role`, and the snapshot row stored with the agent row
    /// (the M4b spec §3).
    pub fn spawn_role_by(
        &self,
        caller: Caller,
        mut req: SpawnAgent,
        stamp: &RoleStamp,
    ) -> io::Result<AgentInfo> {
        refuse_fleet_child(caller, stamp)?;
        check_labels(&req.labels)?;
        let _gate = self.admit_spawn(caller, Some(&mut req.labels), None)?;
        req.labels.insert(ROLE_LABEL.into(), stamp.role.clone());
        self.start(req, None, Some(stamp)).map(|(info, _)| info)
    }

    /// [`Node::spawn_role_by`], attached as for [`Node::spawn_attached_by`].
    pub fn spawn_role_attached_by(
        &self,
        caller: Caller,
        mut req: SpawnAgent,
        stamp: &RoleStamp,
        conn: ConnId,
        before_start: impl FnOnce(u64),
    ) -> io::Result<(AgentInfo, AttachOk, Subscription)> {
        refuse_fleet_child(caller, stamp)?;
        check_labels(&req.labels)?;
        let _gate = self.admit_spawn(caller, Some(&mut req.labels), None)?;
        req.labels.insert(ROLE_LABEL.into(), stamp.role.clone());
        let (info, attached) =
            self.start(req, Some((conn, Box::new(before_start))), Some(stamp))?;
        let (ok, sub) = attached.expect("an attached start returns its attachment");
        Ok((info, ok, sub))
    }

    /// [`Node::spawn_for_module`] of a role (a `worktree = true` role
    /// through git-worktree).
    pub fn spawn_role_for_module(
        &self,
        caller: Caller,
        mut req: SpawnAgent,
        owned: &str,
        stamp: &RoleStamp,
    ) -> io::Result<AgentInfo> {
        scope::check_owned_prefix(owned)?;
        refuse_fleet_child(caller, stamp)?;
        check_labels(&req.labels)?;
        let _gate = self.admit_spawn_owned(caller, Some(&mut req.labels), None, Some(owned))?;
        req.labels.insert(ROLE_LABEL.into(), stamp.role.clone());
        self.start(req, None, Some(stamp)).map(|(info, _)| info)
    }

    /// The role side of restarting agent `id` (`req` is its old spawn):
    /// `None` for an agent without a role. Otherwise its role is resolved
    /// again by name, from its cwd: found and loading, `req` takes the
    /// current program, args and env with the snapshot's vars and prompt,
    /// and the role's current labels for keys the agent lacks (and its
    /// default model if it no longer lists the agent's, with a note). Deleted,
    /// broken, or needing a var the snapshot lacks: the agent restarts as
    /// it was, with its snapshot's env, and the note says why.
    /// `spawnable_by` is checked against `caller` with the definition used.
    pub(super) fn restart_role(
        &self,
        caller: Caller,
        id: u64,
        req: &mut SpawnAgent,
    ) -> io::Result<Option<(RoleStamp, Option<String>)>> {
        let out = self.restart_role_as_is(caller, id, req)?;
        // Only the user's restart keeps a reach past the descendants: an
        // agent's would otherwise start a root overseer (ADR 0142).
        Ok(out.map(|(mut stamp, note)| {
            if !matches!(caller, Caller::Agent(_)) || stamp.manages == roles::Manages::Descendants {
                return (stamp, note);
            }
            let dropped = roles::narrow_to_descendants(&mut stamp);
            let n = format!(
                "without manages = \"{}\": an agent restarted it",
                dropped.as_str()
            );
            let note = Some(match note {
                Some(old) => format!("{old}; {n}"),
                None => n,
            });
            (stamp, note)
        }))
    }

    fn restart_role_as_is(
        &self,
        caller: Caller,
        id: u64,
        req: &mut SpawnAgent,
    ) -> io::Result<Option<(RoleStamp, Option<String>)>> {
        let Some(snapshot) = self.role_snapshot(id)? else {
            return Ok(None);
        };
        let old = RoleStamp::from_snapshot(snapshot.clone())
            .ok_or_else(|| invalid(format!("agent {id}'s role snapshot names no role")))?;
        let dirs = self.role_program_dirs();
        let lookup = PathBuf::from(&req.cwd);
        let modules = self.module_roles();
        let ctx = Context {
            state_dir: &self.state_dir,
            lookup_dir: Some(&lookup),
            program_dirs: &dirs,
            modules: modules.as_deref().map_err(String::as_str),
        };
        let current = roles::resolve(&RealFs, &ctx, &old.role);
        let rebuilt = match &current {
            None => Err(format!("role {:?} not found", old.role)),
            Some(role) => rebuild(role, &snapshot, unix_ms_now()),
        };
        match rebuilt {
            Ok(rb) => {
                let role = current.as_ref().expect("rebuilt from a role");
                self.may_spawn_role(
                    caller,
                    &rb.stamp.role,
                    rb.stamp.source,
                    &role.spec.spawnable_by,
                )?;
                req.program = rb.program;
                req.args = rb.args;
                req.env = env_map(rb.env);
                let labels: &mut Labels = &mut req.labels;
                for (k, v) in rb.role_labels {
                    labels.entry(k).or_insert(v);
                }
                labels.insert(ROLE_LABEL.into(), rb.stamp.role.clone());
                Ok(Some((rb.stamp, rb.note)))
            }
            Err(why) => {
                self.may_spawn_role(caller, &old.role, old.source, &old.spawnable_by())?;
                // The role as it is now must allow the caller too: an edit
                // that takes a caller off `spawnable_by` holds even when the
                // restart falls back to the snapshot.
                if let Some(role) = &current {
                    self.may_spawn_role(caller, &role.name, role.source, &role.spec.spawnable_by)?;
                }
                req.env = env_map(old.env());
                req.labels.insert(ROLE_LABEL.into(), old.role.clone());
                let (stamp, narrowed) = roles::fallback_stamp(old, current.as_ref());
                let mut note = format!("{why}; restarted from its snapshot");
                if let Some(n) = narrowed {
                    note = format!("{note} {n}");
                }
                Ok(Some((stamp, Some(note))))
            }
        }
    }
}
