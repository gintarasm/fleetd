//! Module state (`storage:own`, ADR 0092): a key-value table per module,
//! standing in for the controller store (0019 §4) until there is one.
//! Schema v13 made it as `workflow_kv`; v15 renamed it `module_kv` (ADR 0180).

use rusqlite::OptionalExtension;

use super::{Store, unix_ms_now};

/// `module_kv`: one row per (module, key).
pub(super) const MODULE_KV_DDL: &str = "CREATE TABLE module_kv (
                 module TEXT NOT NULL,
                 key TEXT NOT NULL,
                 value BLOB NOT NULL,
                 updated_ms INTEGER NOT NULL,
                 PRIMARY KEY (module, key)
             );";

/// The table as schema v13 made it, before ADR 0180 renamed workflows to
/// modules; v15 moves its rows to `module_kv`.
pub(super) const LEGACY_WORKFLOW_KV_DDL: &str = "CREATE TABLE workflow_kv (
                 workflow TEXT NOT NULL,
                 key TEXT NOT NULL,
                 value BLOB NOT NULL,
                 updated_ms INTEGER NOT NULL,
                 PRIMARY KEY (workflow, key)
             );";

/// v14 -> v15: `workflow_kv` becomes `module_kv`, rows kept. A new table
/// rather than `ALTER ... RENAME` so its DDL is exactly a new database's.
pub(super) const MOVE_TO_MODULE_KV: &str = "INSERT INTO module_kv (module, key, value, updated_ms)
                 SELECT workflow, key, value, updated_ms FROM workflow_kv;
             DROP TABLE workflow_kv;";

/// A value is at most this many bytes...
pub const KV_MAX_VALUE_BYTES: usize = 64 * 1024;
/// ...a module has at most this many keys...
pub const KV_MAX_KEYS: usize = 10_000;
/// ...and a key is 1 to this many bytes.
pub const KV_MAX_KEY_BYTES: usize = 1024;

impl Store {
    /// The value of `module`'s `key`.
    pub fn kv_get(&self, module: &str, key: &str) -> rusqlite::Result<Option<Vec<u8>>> {
        self.conn
            .query_row(
                "SELECT value FROM module_kv WHERE module = ?1 AND key = ?2",
                (module, key),
                |r| r.get(0),
            )
            .optional()
    }

    /// Sets `module`'s `key`. `Ok(Err(reason))` when a limit refuses it
    /// (nothing is written).
    pub fn kv_put(
        &self,
        module: &str,
        key: &str,
        value: &[u8],
    ) -> rusqlite::Result<Result<(), String>> {
        if key.is_empty() || key.len() > KV_MAX_KEY_BYTES {
            return Ok(Err(format!(
                "a storage key is 1 to {KV_MAX_KEY_BYTES} bytes"
            )));
        }
        if value.len() > KV_MAX_VALUE_BYTES {
            return Ok(Err(format!(
                "a storage value is at most {KV_MAX_VALUE_BYTES} bytes"
            )));
        }
        let tx = self.conn.unchecked_transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM module_kv WHERE module = ?1 AND key = ?2)",
            (module, key),
            |r| r.get(0),
        )?;
        if !exists {
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM module_kv WHERE module = ?1",
                [module],
                |r| r.get(0),
            )?;
            if usize::try_from(count).unwrap_or(usize::MAX) >= KV_MAX_KEYS {
                return Ok(Err(format!(
                    "module {module:?} has {KV_MAX_KEYS} storage keys (the most it may have)"
                )));
            }
        }
        tx.execute(
            "INSERT INTO module_kv (module, key, value, updated_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (module, key) DO UPDATE SET value = excluded.value, updated_ms = excluded.updated_ms",
            (module, key, value, unix_ms_now()),
        )?;
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Deletes `module`'s `key`; whether it was there.
    pub fn kv_delete(&self, module: &str, key: &str) -> rusqlite::Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM module_kv WHERE module = ?1 AND key = ?2",
            (module, key),
        )?;
        Ok(n > 0)
    }

    /// `module`'s keys starting with `prefix`, sorted.
    pub fn kv_keys(&self, module: &str, prefix: &str) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT key FROM module_kv WHERE module = ?1 AND substr(key, 1, length(?2)) = ?2
             ORDER BY key",
        )?;
        stmt.query_map((module, prefix), |r| r.get(0))?.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_tmp;
    use super::*;

    #[test]
    fn values_are_per_module_and_survive_reopening() {
        let (_d, p, s) = open_tmp();
        assert_eq!(s.kv_get("w", "a").unwrap(), None);
        s.kv_put("w", "a", b"1").unwrap().unwrap();
        s.kv_put("w", "a", b"2").unwrap().unwrap();
        s.kv_put("other", "a", b"x").unwrap().unwrap();
        assert_eq!(s.kv_get("w", "a").unwrap().as_deref(), Some(&b"2"[..]));
        drop(s);
        let s = Store::open(&p).unwrap();
        assert_eq!(s.kv_get("w", "a").unwrap().as_deref(), Some(&b"2"[..]));
        assert_eq!(s.kv_get("other", "a").unwrap().as_deref(), Some(&b"x"[..]));
        assert!(s.kv_delete("w", "a").unwrap());
        assert!(!s.kv_delete("w", "a").unwrap());
        assert_eq!(s.kv_get("w", "a").unwrap(), None);
        assert_eq!(s.kv_get("other", "a").unwrap().as_deref(), Some(&b"x"[..]));
    }

    #[test]
    fn a_v14_database_moves_workflow_kv_to_module_kv() {
        // Before ADR 0180 the table was `workflow_kv (workflow, key, ...)`.
        let (_d, p, s) = open_tmp();
        drop(s);
        let c = rusqlite::Connection::open(&p).unwrap();
        c.execute_batch(&format!(
            "DROP TABLE module_kv;
             {LEGACY_WORKFLOW_KV_DDL}
             INSERT INTO workflow_kv VALUES ('git-worktree', 'wt/a', x'01', 5);
             INSERT INTO workflow_kv VALUES ('projects', 'p/x', x'02', 6);
             DROP TABLE modules;
             PRAGMA user_version = 14;"
        ))
        .unwrap();
        drop(c);
        let s = Store::open(&p).unwrap();
        assert_eq!(
            s.kv_get("git-worktree", "wt/a").unwrap().as_deref(),
            Some(&[1u8][..])
        );
        assert_eq!(
            s.kv_get("projects", "p/x").unwrap().as_deref(),
            Some(&[2u8][..])
        );
        let old: i64 = s
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'workflow_kv'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(old, 0, "the old table is gone");
        drop(s);
        // The migrated table is the one a new database gets.
        let fresh = tempfile::tempdir().unwrap();
        let fresh = fresh.path().join("state.db");
        drop(Store::open(&fresh).unwrap());
        let ddl = |path: &std::path::Path| -> String {
            rusqlite::Connection::open(path)
                .unwrap()
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE name = 'module_kv'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(ddl(&p), ddl(&fresh));
    }

    #[test]
    fn keys_list_by_prefix_in_order() {
        let (_d, _p, s) = open_tmp();
        for k in ["wt/b", "wt/a", "x", "wt%", "w"] {
            s.kv_put("w", k, b"").unwrap().unwrap();
        }
        s.kv_put("v", "wt/c", b"").unwrap().unwrap();
        assert_eq!(s.kv_keys("w", "wt/").unwrap(), vec!["wt/a", "wt/b"]);
        assert_eq!(s.kv_keys("w", "").unwrap().len(), 5);
        assert_eq!(s.kv_keys("w", "wt%").unwrap(), vec!["wt%"], "no LIKE");
    }

    #[test]
    fn limits_refuse_big_values_bad_keys_and_too_many_keys() {
        let (_d, _p, s) = open_tmp();
        let big = vec![0u8; KV_MAX_VALUE_BYTES + 1];
        assert!(s.kv_put("w", "a", &big).unwrap().is_err());
        assert!(
            s.kv_put("w", "a", &big[..KV_MAX_VALUE_BYTES])
                .unwrap()
                .is_ok()
        );
        assert!(s.kv_put("w", "", b"").unwrap().is_err());
        assert!(
            s.kv_put("w", &"k".repeat(KV_MAX_KEY_BYTES + 1), b"")
                .unwrap()
                .is_err()
        );
        for i in 1..KV_MAX_KEYS {
            s.kv_put("w", &format!("k{i}"), b"").unwrap().unwrap();
        }
        let e = s.kv_put("w", "one-more", b"").unwrap().unwrap_err();
        assert!(e.contains("10000"), "{e}");
        // Overwriting an existing key is still fine, and other modules
        // have their own count.
        s.kv_put("w", "k1", b"new").unwrap().unwrap();
        s.kv_put("v", "one-more", b"").unwrap().unwrap();
        assert_eq!(s.kv_get("w", "one-more").unwrap(), None);
    }
}
