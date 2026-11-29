//! Role snapshots (schema v14, ADR 0133): the role an agent was spawned
//! with, stored in the same transaction as its row, so no agent of a role
//! exists without its snapshot.

use rusqlite::OptionalExtension;

use super::Store;

/// `agent_roles`: one row per agent spawned from a role.
pub(super) const AGENT_ROLES_DDL: &str = "CREATE TABLE agent_roles (
                 agent_id INTEGER PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
                 role TEXT NOT NULL,
                 source INTEGER NOT NULL,
                 manages INTEGER NOT NULL,
                 snapshot BLOB NOT NULL
             );";

/// An agent's role row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleRow {
    /// The role's name: the `fleet.role` label.
    pub role: String,
    /// `fleet_proto::RoleSource`.
    pub source: i32,
    /// `fleet_proto::RoleManages`.
    pub manages: i32,
    /// The `fleet_proto::RoleSnapshot`, prost-encoded.
    pub snapshot: Vec<u8>,
}

impl Store {
    /// Stores `row` for `id`, replacing any it had.
    pub(super) fn put_role(&self, id: u64, row: &RoleRow) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO agent_roles (agent_id, role, source, manages, snapshot)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (id as i64, &row.role, row.source, row.manages, &row.snapshot),
        )?;
        Ok(())
    }

    /// The role row of agent `id`, if it was spawned from a role.
    pub fn role(&self, id: u64) -> rusqlite::Result<Option<RoleRow>> {
        self.conn
            .query_row(
                "SELECT role, source, manages, snapshot FROM agent_roles WHERE agent_id = ?1",
                (id as i64,),
                |r| {
                    Ok(RoleRow {
                        role: r.get(0)?,
                        source: r.get(1)?,
                        manages: r.get(2)?,
                        snapshot: r.get(3)?,
                    })
                },
            )
            .optional()
    }

    /// Agent `id`'s role and `manages`, without the snapshot: what the
    /// scope checks read.
    pub fn role_head(&self, id: u64) -> rusqlite::Result<Option<(String, i32, i32)>> {
        self.conn
            .query_row(
                "SELECT role, source, manages FROM agent_roles WHERE agent_id = ?1",
                (id as i64,),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
    }

    /// The agents whose role row manages more than their descendants
    /// (`fleet` or `project`): what [`crate::scope::Tree::mark_wide`] takes.
    pub fn wide_agents(&self) -> rusqlite::Result<Vec<u64>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT agent_id FROM agent_roles WHERE manages != 0")?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        rows.map(|r| r.map(|id| id as u64)).collect()
    }

    /// Gives `new` the role row of `old` unless it has one (a restart).
    pub(super) fn copy_role(&self, old: u64, new: u64) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO agent_roles (agent_id, role, source, manages, snapshot)
             SELECT ?2, role, source, manages, snapshot FROM agent_roles WHERE agent_id = ?1",
            (old as i64, new as i64),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{new_agent, open_tmp};
    use super::*;

    fn row(name: &str) -> RoleRow {
        RoleRow {
            role: name.into(),
            source: 1,
            manages: 1,
            snapshot: vec![1, 2, 3],
        }
    }

    #[test]
    fn the_row_is_stored_with_the_agent_in_one_transaction() {
        let (_d, _p, s) = open_tmp();
        let (id, _) = s
            .insert_agent_with_role(&new_agent(1), |id| format!("/sb/{id}"), Some(&row("coder")))
            .unwrap();
        assert_eq!(s.role(id).unwrap(), Some(row("coder")));
        assert_eq!(s.role_head(id).unwrap(), Some(("coder".into(), 1, 1)));
        // Without a role: no row.
        let (plain, _) = s
            .insert_agent_with_scrollback(&new_agent(2), |id| format!("/sb/{id}"))
            .unwrap();
        assert_eq!(s.role(plain).unwrap(), None);
    }

    #[test]
    fn a_failed_insert_leaves_no_agent_and_no_row() {
        let (_d, _p, s) = open_tmp();
        // A role row that cannot be stored (NOT NULL broken through a
        // trigger) rolls the agent back with it.
        s.conn
            .execute_batch(
                "CREATE TRIGGER no_roles BEFORE INSERT ON agent_roles
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .unwrap();
        let r = s.insert_agent_with_role(&new_agent(1), |id| format!("/sb/{id}"), Some(&row("x")));
        assert!(r.is_err());
        assert!(s.list_agents().unwrap().is_empty());
    }

    #[test]
    fn deleting_the_agent_deletes_the_row_and_a_restart_moves_it() {
        let (_d, _p, s) = open_tmp();
        let (a, _) = s
            .insert_agent_with_role(&new_agent(1), |id| format!("/sb/{id}"), Some(&row("coder")))
            .unwrap();
        let b = s.insert_agent(&new_agent(2)).unwrap();
        s.set_exited(a, 0).unwrap();
        s.replace_agent(a, b).unwrap();
        assert_eq!(s.role(a).unwrap(), None);
        assert_eq!(s.role(b).unwrap(), Some(row("coder")));
        // A successor with its own row keeps it.
        let (c, _) = s
            .insert_agent_with_role(&new_agent(3), |id| format!("/sb/{id}"), Some(&row("new")))
            .unwrap();
        s.set_exited(b, 0).unwrap();
        s.replace_agent(b, c).unwrap();
        assert_eq!(s.role(c).unwrap().unwrap().role, "new");
        s.set_exited(c, 0).unwrap();
        assert!(s.forget_agent(c).unwrap());
        let n: i64 = s
            .conn
            .query_row("SELECT count(*) FROM agent_roles", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
}
