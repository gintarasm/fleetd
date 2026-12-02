//! Installed modules (ADR 0182): one row per module the user installed in
//! `~/.fleet/modules/<name>/`. The row, not the package folder, is what
//! the user approved: its content hash and capabilities. Schema v16.

use rusqlite::OptionalExtension;

use super::{Store, unix_ms_now};

/// `modules`: what `fleet module add` pinned and the user approved.
/// `capabilities` is the approved list as a JSON array of strings.
pub(super) const MODULES_DDL: &str = "CREATE TABLE modules (
                 name TEXT PRIMARY KEY,
                 version TEXT NOT NULL,
                 source TEXT NOT NULL,
                 git_commit TEXT,
                 hash TEXT NOT NULL,
                 capabilities TEXT NOT NULL,
                 enabled INTEGER NOT NULL,
                 installed_ms INTEGER NOT NULL,
                 updated_ms INTEGER NOT NULL
             );";

/// An installed module's record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleRecord {
    pub name: String,
    /// The manifest's `version` when it was installed or last updated.
    pub version: String,
    /// The folder or git URL it was added from; `update` reads it again.
    pub source: String,
    /// The commit a git source was pinned at.
    pub commit: Option<String>,
    /// The package's content hash (`sha256:…`, ADR 0182).
    pub hash: String,
    /// The capabilities the user approved.
    pub capabilities: Vec<String>,
    pub enabled: bool,
    /// Set by the store.
    pub installed_ms: i64,
    pub updated_ms: i64,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ModuleRecord> {
    let caps: String = r.get(5)?;
    let capabilities = serde_json::from_str(&caps).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(ModuleRecord {
        name: r.get(0)?,
        version: r.get(1)?,
        source: r.get(2)?,
        commit: r.get(3)?,
        hash: r.get(4)?,
        capabilities,
        enabled: r.get(6)?,
        installed_ms: r.get(7)?,
        updated_ms: r.get(8)?,
    })
}

const COLUMNS: &str =
    "name, version, source, git_commit, hash, capabilities, enabled, installed_ms, updated_ms";

impl Store {
    /// Every installed module, by name.
    pub fn modules(&self) -> rusqlite::Result<Vec<ModuleRecord>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {COLUMNS} FROM modules ORDER BY name"))?;
        stmt.query_map([], row)?.collect()
    }

    pub fn module(&self, name: &str) -> rusqlite::Result<Option<ModuleRecord>> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM modules WHERE name = ?1"),
                [name],
                row,
            )
            .optional()
    }

    /// Inserts or replaces `rec` (its times are the store's: an update
    /// keeps the first install time).
    pub fn put_module(&self, rec: &ModuleRecord) -> rusqlite::Result<()> {
        let now = unix_ms_now();
        self.conn.execute(
            "INSERT INTO modules (name, version, source, git_commit, hash, capabilities, enabled,
                                  installed_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT (name) DO UPDATE SET version = excluded.version,
                 source = excluded.source, git_commit = excluded.git_commit,
                 hash = excluded.hash, capabilities = excluded.capabilities,
                 enabled = excluded.enabled, updated_ms = excluded.updated_ms",
            (
                &rec.name,
                &rec.version,
                &rec.source,
                &rec.commit,
                &rec.hash,
                serde_json::to_string(&rec.capabilities).expect("strings serialize"),
                rec.enabled,
                now,
            ),
        )?;
        Ok(())
    }

    /// Enables or disables `name`; whether it is installed.
    pub fn set_module_enabled(&self, name: &str, enabled: bool) -> rusqlite::Result<bool> {
        let n = self.conn.execute(
            "UPDATE modules SET enabled = ?2, updated_ms = ?3 WHERE name = ?1",
            (name, enabled, unix_ms_now()),
        )?;
        Ok(n > 0)
    }

    /// Deletes `name`'s record, and with `purge` its `module_kv` rows
    /// (kept otherwise, so a reinstall finds its state); whether it was
    /// installed.
    pub fn delete_module(&self, name: &str, purge: bool) -> rusqlite::Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute("DELETE FROM modules WHERE name = ?1", [name])?;
        if purge {
            tx.execute("DELETE FROM module_kv WHERE module = ?1", [name])?;
        }
        tx.commit()?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_tmp;
    use super::*;

    fn rec(name: &str) -> ModuleRecord {
        ModuleRecord {
            name: name.into(),
            version: "0.1.0".into(),
            source: "/src/k8s".into(),
            commit: None,
            hash: "sha256:00".into(),
            capabilities: vec!["exec:kubectl".into(), "notify".into()],
            enabled: true,
            installed_ms: 0,
            updated_ms: 0,
        }
    }

    #[test]
    fn capabilities_are_stored_exactly() {
        let (_d, _p, s) = open_tmp();
        let mut r = rec("k8s");
        r.capabilities = vec!["fs:read:/tmp\nexec:*".into(), "notify".into()];
        s.put_module(&r).unwrap();
        assert_eq!(
            s.module("k8s").unwrap().unwrap().capabilities,
            r.capabilities,
            "a newline never splits one capability into two"
        );
    }

    #[test]
    fn records_round_trip_and_survive_reopening() {
        let (_d, p, s) = open_tmp();
        assert_eq!(s.modules().unwrap(), vec![]);
        s.put_module(&rec("k8s")).unwrap();
        let mut gh = rec("gh");
        gh.commit = Some("abc".into());
        gh.capabilities = vec![];
        s.put_module(&gh).unwrap();
        drop(s);
        let s = Store::open(&p).unwrap();
        let all = s.modules().unwrap();
        assert_eq!(
            all.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["gh", "k8s"]
        );
        let got = s.module("gh").unwrap().unwrap();
        assert_eq!(got.commit.as_deref(), Some("abc"));
        assert_eq!(got.capabilities, Vec::<String>::new());
        let k = s.module("k8s").unwrap().unwrap();
        assert_eq!(k.capabilities, ["exec:kubectl", "notify"]);
        assert!(k.installed_ms > 0 && k.updated_ms == k.installed_ms);
        assert_eq!(s.module("nope").unwrap(), None);
    }

    #[test]
    fn an_update_keeps_the_install_time() {
        let (_d, _p, s) = open_tmp();
        s.put_module(&rec("k8s")).unwrap();
        let first = s.module("k8s").unwrap().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let mut r = rec("k8s");
        r.hash = "sha256:11".into();
        r.enabled = false;
        s.put_module(&r).unwrap();
        let now = s.module("k8s").unwrap().unwrap();
        assert_eq!(now.installed_ms, first.installed_ms);
        assert!(now.updated_ms > first.updated_ms);
        assert_eq!(now.hash, "sha256:11");
        assert!(!now.enabled);
    }

    #[test]
    fn enable_and_delete_report_whether_installed() {
        let (_d, _p, s) = open_tmp();
        assert!(!s.set_module_enabled("k8s", false).unwrap());
        s.put_module(&rec("k8s")).unwrap();
        assert!(s.set_module_enabled("k8s", false).unwrap());
        assert!(!s.module("k8s").unwrap().unwrap().enabled);
        s.kv_put("k8s", "a", b"1").unwrap().unwrap();
        assert!(s.delete_module("k8s", false).unwrap());
        assert!(!s.delete_module("k8s", false).unwrap());
        assert_eq!(
            s.kv_get("k8s", "a").unwrap().as_deref(),
            Some(&b"1"[..]),
            "state is kept without purge"
        );
        s.put_module(&rec("k8s")).unwrap();
        assert!(s.delete_module("k8s", true).unwrap());
        assert_eq!(s.kv_get("k8s", "a").unwrap(), None, "purged");
    }

    #[test]
    fn a_v15_database_gains_the_modules_table() {
        let (_d, p, s) = open_tmp();
        s.kv_put("git-worktree", "wt/a", b"1").unwrap().unwrap();
        drop(s);
        let c = rusqlite::Connection::open(&p).unwrap();
        c.execute_batch("DROP TABLE modules; PRAGMA user_version = 15;")
            .unwrap();
        drop(c);
        let s = Store::open(&p).unwrap();
        assert_eq!(s.modules().unwrap(), vec![]);
        s.put_module(&rec("k8s")).unwrap();
        assert_eq!(
            s.kv_get("git-worktree", "wt/a").unwrap().as_deref(),
            Some(&b"1"[..])
        );
    }
}
