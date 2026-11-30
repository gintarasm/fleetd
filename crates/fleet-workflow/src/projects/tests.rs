//! The projects workflow through the registry (params validated, host
//! capability-checked, as in the daemon), on a fake host.

use std::sync::Arc;

use fleet_proto::param_value::Value;
use fleet_proto::{ParamValue, RunAction, StringList};

use super::*;
use crate::checked::CancelFlag;
use crate::fake::FakeHost;
use crate::host::{Caller, Labels};
use crate::registry::Registry;
use std::sync::atomic::Ordering;

const HOME: &str = "/home/u";

/// A fake filesystem: `/link` is a symlink to `/real`; `/Mixed` exists
/// with that case; nothing else exists.
fn canon(p: &str) -> Option<String> {
    if p == "/link" || p.starts_with("/link/") {
        return Some(p.replacen("/link", "/real", 1));
    }
    if p.eq_ignore_ascii_case("/mixed") && cfg!(target_os = "macos") {
        return Some("/Mixed".into());
    }
    None
}

fn projects() -> Projects {
    Projects::new(Arc::new(|| HOME.to_owned()), Arc::new(canon))
}

fn flow() -> Arc<dyn Workflow> {
    Arc::new(projects())
}

fn s(v: &str) -> Value {
    Value::String(v.into())
}

fn list(items: &[&str]) -> Value {
    Value::List(StringList {
        items: items.iter().map(|s| (*s).to_string()).collect(),
    })
}

async fn run(
    host: &FakeHost,
    action: &str,
    params: Vec<(&str, Value)>,
) -> Result<ActionOutcome, ActionError> {
    run_on(flow(), host, action, params).await
}

async fn run_on(
    flow: Arc<dyn Workflow>,
    host: &FakeHost,
    action: &str,
    params: Vec<(&str, Value)>,
) -> Result<ActionOutcome, ActionError> {
    let registry = Registry::new(vec![flow]).unwrap();
    let req = RunAction {
        name: format!("{ID}.{action}"),
        params: params
            .into_iter()
            .map(|(k, v)| (k.to_string(), ParamValue { value: Some(v) }))
            .collect(),
        cwd: "/somewhere".into(),
    };
    registry.run(req, CancelFlag::default(), |_| host).await
}

async fn new(host: &FakeHost, name: &str, folders: &[&str]) -> Result<ActionOutcome, ActionError> {
    run(
        host,
        "new",
        vec![("name", s(name)), ("folders", list(folders))],
    )
    .await
}

/// `projects.ls`, parsed.
async fn ls(host: &FakeHost) -> Vec<Project> {
    let Ok(ActionOutcome::Data(d)) = run(host, "ls", vec![]).await else {
        panic!("ls answers Data");
    };
    let v: serde_json::Value = serde_json::from_str(&d.json).unwrap();
    serde_json::from_value(v["projects"].clone()).unwrap()
}

fn user() -> FakeHost {
    FakeHost::new(Caller::User)
}

fn invalid(r: Result<ActionOutcome, ActionError>) -> String {
    match r {
        Err(ActionError::Invalid(m)) => m,
        other => panic!("expected invalid, got {other:?}"),
    }
}

#[tokio::test]
async fn new_then_ls_roundtrips() {
    let h = user();
    let r = run(
        &h,
        "new",
        vec![
            ("name", s("rent-web")),
            ("folders", list(&["/dev/rent-web", "/dev/rent-web-api"])),
            ("default_folder", s("/dev/rent-web-api")),
        ],
    )
    .await
    .unwrap();
    assert!(matches!(r, ActionOutcome::Done(_)), "{r:?}");
    new(&h, "fleetd", &["/dev/fleetd"]).await.unwrap();
    let got = ls(&h).await;
    assert_eq!(
        got,
        vec![
            Project {
                name: "fleetd".into(),
                folders: vec!["/dev/fleetd".into()],
                default_folder: None,
                aliases: vec![],
            },
            Project {
                name: "rent-web".into(),
                folders: vec!["/dev/rent-web".into(), "/dev/rent-web-api".into()],
                default_folder: Some("/dev/rent-web-api".into()),
                aliases: vec![],
            },
        ]
    );
    // The documented shape (ADR 0141): every field present.
    let Ok(ActionOutcome::Data(d)) = run(&h, "ls", vec![]).await else {
        panic!()
    };
    let v: serde_json::Value = serde_json::from_str(&d.json).unwrap();
    let first = &v["projects"][0];
    assert_eq!(first["name"], "fleetd");
    assert!(first["default_folder"].is_null());
    assert_eq!(first["aliases"], serde_json::json!([]));
    assert!(h.store.0.lock().unwrap().contains_key("project/fleetd"));
}

#[tokio::test]
async fn ls_with_no_projects_is_an_empty_list() {
    assert!(ls(&user()).await.is_empty());
}

#[tokio::test]
async fn new_refuses_an_existing_name() {
    let h = user();
    new(&h, "a", &["/a"]).await.unwrap();
    assert!(invalid(new(&h, "a", &["/b"]).await).contains("exists"));
}

#[tokio::test]
async fn name_rules() {
    let h = user();
    for bad in ["Rent", "all", &"x".repeat(41), "a_b", "", "a b", "é"] {
        let m = invalid(new(&h, bad, &["/x"]).await);
        assert!(m.contains("name"), "{bad:?}: {m}");
    }
    new(&h, &"x".repeat(40), &["/x40"]).await.unwrap();
    new(&h, "a-1", &["/a1"]).await.unwrap();
}

#[tokio::test]
async fn folders_stored_absolute() {
    let h = user();
    new(&h, "a", &["~/x", "/srv/y/", "/srv//z/./w"])
        .await
        .unwrap();
    assert_eq!(
        ls(&h).await[0].folders,
        vec!["/home/u/x", "/srv/y", "/srv/z/w"]
    );
    for bad in ["/a/../b", "rel/dir", "~other/x", "/", ""] {
        let m = invalid(new(&h, "b", &[bad]).await);
        assert!(m.contains("folder"), "{bad:?}: {m}");
    }
    // An empty list is refused by the param check (`argv` is never empty).
    assert!(invalid(new(&h, "c", &[]).await).contains("folders"));
    let many: Vec<String> = (0..21).map(|i| format!("/m/{i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert!(invalid(new(&h, "c", &many).await).contains("1–20"));
    assert!(invalid(new(&h, "c", &["/q", "/q/"]).await).contains("twice"));
}

#[tokio::test]
async fn home_itself_is_a_folder() {
    let h = user();
    new(&h, "home", &["~"]).await.unwrap();
    assert_eq!(ls(&h).await[0].folders, vec!["/home/u"]);
}

#[tokio::test]
async fn overlap_refused_names_other_project() {
    let h = user();
    new(&h, "r", &["/r"]).await.unwrap();
    let inner = invalid(new(&h, "sub", &["/r/sub"]).await);
    assert!(inner.contains("\"r\""), "{inner}");
    let same = invalid(new(&h, "same", &["/other", "/r"]).await);
    assert!(same.contains("\"r\""), "{same}");
    let outer = invalid(new(&h, "outer", &["/"]).await);
    assert!(outer.contains("folder"), "{outer}");
    new(&h, "holder", &["/x"]).await.unwrap();
    let holds = invalid(
        run(
            &h,
            "edit",
            vec![("name", s("holder")), ("folders", list(&["/x", "/"]))],
        )
        .await,
    );
    assert!(holds.contains("folder"), "{holds}");
    // Component-wise: /rent is not inside /r.
    new(&h, "rent", &["/rent"]).await.unwrap();
    // Editing a project against itself is no overlap.
    run(
        &h,
        "edit",
        vec![("name", s("r")), ("folders", list(&["/r", "/r2"]))],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn edit_changes_folders_and_default() {
    let h = user();
    new(&h, "a", &["/a"]).await.unwrap();
    run(
        &h,
        "edit",
        vec![
            ("name", s("a")),
            ("folders", list(&["/a", "/b"])),
            ("default_folder", s("/b")),
        ],
    )
    .await
    .unwrap();
    let p = &ls(&h).await[0];
    assert_eq!(p.folders, vec!["/a", "/b"]);
    assert_eq!(p.default_folder.as_deref(), Some("/b"));
    // Dropping the default folder needs a new default (or an empty one).
    let m = invalid(
        run(
            &h,
            "edit",
            vec![("name", s("a")), ("folders", list(&["/a"]))],
        )
        .await,
    );
    assert!(m.contains("default_folder"), "{m}");
    run(
        &h,
        "edit",
        vec![
            ("name", s("a")),
            ("folders", list(&["/a"])),
            ("default_folder", s("")),
        ],
    )
    .await
    .unwrap();
    assert_eq!(ls(&h).await[0].default_folder, None);
    assert!(invalid(run(&h, "edit", vec![("name", s("nope"))]).await).contains("no project"));
}

#[tokio::test]
async fn rename_keeps_alias() {
    let h = user();
    new(&h, "old", &["/o"]).await.unwrap();
    run(
        &h,
        "edit",
        vec![("name", s("old")), ("rename_to", s("mid"))],
    )
    .await
    .unwrap();
    run(
        &h,
        "edit",
        vec![("name", s("mid")), ("rename_to", s("new"))],
    )
    .await
    .unwrap();
    let got = ls(&h).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].name, "new");
    assert_eq!(got[0].aliases, vec!["old", "mid"]);
    assert_eq!(got[0].folders, vec!["/o"]);
    let keys: Vec<String> = h.store.0.lock().unwrap().keys().cloned().collect();
    assert_eq!(keys, vec!["project/new"]);
    // Back to a former name: it leaves the aliases.
    run(
        &h,
        "edit",
        vec![("name", s("new")), ("rename_to", s("old"))],
    )
    .await
    .unwrap();
    let got = ls(&h).await;
    assert_eq!(got[0].name, "old");
    assert_eq!(got[0].aliases, vec!["mid", "new"]);
}

#[tokio::test]
async fn rename_refuses_taken_names_and_aliases() {
    let h = user();
    new(&h, "a", &["/a"]).await.unwrap();
    new(&h, "b", &["/b"]).await.unwrap();
    run(&h, "edit", vec![("name", s("b")), ("rename_to", s("c"))])
        .await
        .unwrap();
    for taken in ["c", "b"] {
        let m = invalid(run(&h, "edit", vec![("name", s("a")), ("rename_to", s(taken))]).await);
        assert!(m.contains("\"c\""), "{taken}: {m}");
    }
    // A new project may not take another's alias either.
    assert!(invalid(new(&h, "b", &["/bb"]).await).contains("\"c\""));
    assert!(
        invalid(run(&h, "edit", vec![("name", s("a")), ("rename_to", s("all"))]).await)
            .contains("reserved")
    );
}

#[tokio::test]
async fn delete_removes_the_record_only() {
    let h = user();
    new(&h, "a", &["/a"]).await.unwrap();
    let r = run(&h, "delete", vec![("name", s("a"))]).await.unwrap();
    assert!(matches!(r, ActionOutcome::Done(_)));
    assert!(ls(&h).await.is_empty());
    assert!(invalid(run(&h, "delete", vec![("name", s("a"))]).await).contains("no project"));
    // Nothing but storage: no agents touched, no files read.
    assert!(h.calls().iter().all(|c| c == "list"), "{:?}", h.calls());
}

#[tokio::test]
async fn agent_cannot_new_edit_delete() {
    let h = FakeHost::new(Caller::Agent(7));
    for (action, params) in [
        ("new", vec![("name", s("a")), ("folders", list(&["/a"]))]),
        ("edit", vec![("name", s("a"))]),
        ("delete", vec![("name", s("a"))]),
    ] {
        match run(&h, action, params).await {
            Err(ActionError::Forbidden(_)) => {}
            other => panic!("{action}: {other:?}"),
        }
    }
    assert!(h.store.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn agent_can_ls() {
    let h = user();
    new(&h, "a", &["/a"]).await.unwrap();
    let agent = FakeHost::new(Caller::Agent(7));
    *agent.store.0.lock().unwrap() = h.store.0.lock().unwrap().clone();
    assert_eq!(ls(&agent).await[0].name, "a");
}

#[tokio::test]
async fn default_folder_must_be_one_of_folders() {
    let h = user();
    let m = invalid(
        run(
            &h,
            "new",
            vec![
                ("name", s("a")),
                ("folders", list(&["/a"])),
                ("default_folder", s("/elsewhere")),
            ],
        )
        .await,
    );
    assert!(m.contains("default_folder"), "{m}");
    // Given as ~/…, compared after expanding.
    run(
        &h,
        "new",
        vec![
            ("name", s("a")),
            ("folders", list(&["~/a"])),
            ("default_folder", s("~/a/")),
        ],
    )
    .await
    .unwrap();
    assert_eq!(ls(&h).await[0].default_folder.as_deref(), Some("/home/u/a"));
}

#[test]
fn the_manifest_is_storage_and_the_project_stamp_only() {
    let m = flow().manifest().unwrap();
    assert!(m.allows_storage());
    assert!(m.allows_stamp("project"));
    assert_eq!(m.stamp_keys().collect::<Vec<_>>(), ["project"]);
    assert!(!m.allows_spawn());
    assert_eq!(m.owned_prefix(), None);
    assert!(!m.allows_exec("git"));
    assert!(!m.allows_read("/"));
}

#[test]
fn only_ls_is_open_to_agents() {
    let r = Registry::new(vec![flow()]).unwrap();
    let names: Vec<String> = r
        .list(Caller::Agent(1))
        .into_iter()
        .map(|a| a.name)
        .collect();
    assert_eq!(names, vec!["projects.ls"]);
    assert_eq!(r.list(Caller::User).len(), 4);
}

#[tokio::test]
async fn symlinked_folders_are_stored_real_and_overlap_by_their_real_path() {
    let h = user();
    new(&h, "a", &["/link/x"]).await.unwrap();
    assert_eq!(ls(&h).await[0].folders, vec!["/real/x"]);
    // The same folder by its real path, and a folder inside it via the link.
    assert!(invalid(new(&h, "b", &["/real/x/sub"]).await).contains("\"a\""));
    assert!(invalid(new(&h, "c", &["/link"]).await).contains("\"a\""));
    // Given by the link and by the real path: one folder, twice.
    assert!(invalid(new(&h, "d", &["/link/y", "/real/y"]).await).contains("twice"));
    // default_folder by the link matches the stored real folder.
    run(
        &h,
        "new",
        vec![
            ("name", s("e")),
            ("folders", list(&["/real/z"])),
            ("default_folder", s("/link/z")),
        ],
    )
    .await
    .unwrap();
    let e = ls(&h).await.into_iter().find(|p| p.name == "e").unwrap();
    assert_eq!(e.default_folder.as_deref(), Some("/real/z"));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn case_only_differences_are_one_folder_on_macos() {
    let h = user();
    new(&h, "a", &["/dev/Rent"]).await.unwrap();
    assert!(invalid(new(&h, "b", &["/dev/rent"]).await).contains("\"a\""));
    assert!(invalid(new(&h, "c", &["/DEV/rent/sub"]).await).contains("\"a\""));
    assert!(invalid(new(&h, "d", &["/q/x", "/Q/X"]).await).contains("twice"));
    // An existing folder is stored with its case on disk.
    new(&h, "m", &["/mixed"]).await.unwrap();
    let m = ls(&h).await.into_iter().find(|p| p.name == "m").unwrap();
    assert_eq!(m.folders, vec!["/Mixed"]);
}

#[tokio::test]
async fn real_symlinks_on_this_host() {
    let dir = tempfile::tempdir().unwrap();
    // Not canonicalised: on macOS the temp dir is itself behind /var.
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let h = user();
    let flow: Arc<dyn Workflow> = Arc::new(Projects::on_this_host());
    let link_s = link.to_str().unwrap();
    run_on(
        flow.clone(),
        &h,
        "new",
        vec![("name", s("a")), ("folders", list(&[link_s]))],
    )
    .await
    .unwrap();
    let want = std::fs::canonicalize(&real).unwrap();
    assert_eq!(ls(&h).await[0].folders, vec![want.to_str().unwrap()]);
    let m = invalid(
        run_on(
            flow,
            &h,
            "new",
            vec![
                ("name", s("b")),
                ("folders", list(&[real.to_str().unwrap()])),
            ],
        )
        .await,
    );
    assert!(m.contains("\"a\""), "{m}");
}

#[tokio::test]
async fn limits_keep_ls_small() {
    let h = user();
    let long = format!("/{}", "x".repeat(store::MAX_PATH));
    assert!(invalid(new(&h, "a", &[&long]).await).contains("too long"));
    for i in 0..store::MAX_PROJECTS {
        new(&h, &format!("p{i}"), &[&format!("/p/{i}")])
            .await
            .unwrap();
    }
    assert!(invalid(new(&h, "one-more", &["/q"]).await).contains("200"));
}

#[tokio::test]
async fn aliases_keep_the_newest_twenty() {
    let h = user();
    new(&h, "n0", &["/n"]).await.unwrap();
    for i in 1..=25 {
        run(
            &h,
            "edit",
            vec![
                ("name", s(&format!("n{}", i - 1))),
                ("rename_to", s(&format!("n{i}"))),
            ],
        )
        .await
        .unwrap();
    }
    let p = &ls(&h).await[0];
    assert_eq!(p.name, "n25");
    assert_eq!(p.aliases.len(), store::MAX_ALIASES);
    assert_eq!(p.aliases.first().map(String::as_str), Some("n5"));
    assert_eq!(p.aliases.last().map(String::as_str), Some("n24"));
}

#[tokio::test]
async fn changes_run_one_at_a_time() {
    let h = user();
    let concrete = Arc::new(projects());
    let guard = concrete.lock().unwrap();
    let r = run_on(
        concrete.clone() as Arc<dyn Workflow>,
        &h,
        "new",
        vec![("name", s("a")), ("folders", list(&["/a"]))],
    )
    .await;
    assert!(
        matches!(&r, Err(ActionError::Failed(m)) if m.contains("try again")),
        "{r:?}"
    );
    assert!(
        matches!(
            run_on(concrete.clone() as Arc<dyn Workflow>, &h, "ls", vec![]).await,
            Ok(ActionOutcome::Data(_))
        ),
        "ls needs no lock"
    );
    drop(guard);
    run_on(
        concrete as Arc<dyn Workflow>,
        &h,
        "new",
        vec![("name", s("a")), ("folders", list(&["/a"]))],
    )
    .await
    .unwrap();
}

/// The labels the projects workflow stamps on a user's spawn in `cwd`
/// (main checkout `main`) with `labels`, through the registry.
async fn stamp(host: &FakeHost, cwd: &str, main: &str, labels: &[(&str, &str)]) -> Labels {
    let registry = Registry::new(vec![flow()]).unwrap();
    let labels = labels
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let ctx = crate::registry::SpawnContext::known(cwd, main, labels);
    registry
        .spawn_labels(&ctx, |_| &host.store, |id, e| panic!("{id}: {e}"))
        .await
}

fn project_label(name: &str) -> Labels {
    [("project".to_string(), name.to_string())].into()
}

#[tokio::test]
async fn a_spawn_is_stamped_with_the_project_holding_its_cwd() {
    let host = user();
    new(&host, "rent", &["/dev/rent"]).await.unwrap();
    new(&host, "rent-web", &["/dev/rent-web", "/dev/rent-api"])
        .await
        .unwrap();
    assert_eq!(
        stamp(&host, "/dev/rent", "", &[]).await,
        project_label("rent")
    );
    assert_eq!(
        stamp(&host, "/dev/rent-api/src", "", &[]).await,
        project_label("rent-web")
    );
    // Component-wise: `/dev/rentals` is in neither.
    assert!(stamp(&host, "/dev/rentals", "", &[]).await.is_empty());
    // A path a client would not resolve is inside nothing.
    assert!(stamp(&host, "/dev/rent/../rent", "", &[]).await.is_empty());
    assert!(stamp(&host, "", "", &[]).await.is_empty());
}

#[tokio::test]
async fn a_worktree_is_stamped_by_its_main_checkout() {
    let host = user();
    new(&host, "fleetd", &["/dev/fleetd"]).await.unwrap();
    assert_eq!(
        stamp(&host, "/wt/fleetd/x", "/dev/fleetd", &[]).await,
        project_label("fleetd")
    );
    // The cwd's own project comes first.
    new(&host, "wt", &["/wt"]).await.unwrap();
    assert_eq!(
        stamp(&host, "/wt/fleetd/x", "/dev/fleetd", &[]).await,
        project_label("wt")
    );
    assert!(stamp(&host, "/else", "/also-else", &[]).await.is_empty());
}

#[tokio::test]
async fn a_given_project_label_wins_and_no_projects_stamp_nothing() {
    let host = user();
    assert!(stamp(&host, "/dev/rent", "", &[]).await.is_empty());
    new(&host, "rent", &["/dev/rent"]).await.unwrap();
    assert!(
        stamp(&host, "/dev/rent", "", &[("project", "other")])
            .await
            .is_empty()
    );
}

/// Counts what a spawn hook asks for: storage reads and the place.
#[derive(Default)]
struct Counts {
    reads: std::sync::atomic::AtomicUsize,
    cwd: std::sync::atomic::AtomicUsize,
    main: std::sync::atomic::AtomicUsize,
}

impl Counts {
    fn take(&self) -> (usize, usize, usize) {
        use std::sync::atomic::Ordering::SeqCst;
        (
            self.reads.swap(0, SeqCst),
            self.cwd.swap(0, SeqCst),
            self.main.swap(0, SeqCst),
        )
    }
}

struct CountingStorage<'a>(&'a dyn Storage, &'a Counts);

impl Storage for CountingStorage<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<Option<Vec<u8>>>> {
        self.1.reads.fetch_add(1, Ordering::SeqCst);
        self.0.get(key)
    }
    fn put<'a>(&'a self, key: &'a str, value: Vec<u8>) -> BoxFuture<'a, HostResult<()>> {
        self.0.put(key, value)
    }
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, HostResult<bool>> {
        self.0.delete(key)
    }
    fn keys<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, HostResult<Vec<String>>> {
        self.1.reads.fetch_add(1, Ordering::SeqCst);
        self.0.keys(prefix)
    }
}

struct CountingPlace {
    cwd: &'static str,
    main: &'static str,
    counts: Arc<Counts>,
}

impl crate::registry::SpawnPlace for CountingPlace {
    fn cwd(&self) -> String {
        self.counts.cwd.fetch_add(1, Ordering::SeqCst);
        self.cwd.to_owned()
    }
    fn main_checkout(&self, _cwd: &str) -> String {
        self.counts.main.fetch_add(1, Ordering::SeqCst);
        self.main.to_owned()
    }
}

#[tokio::test]
async fn a_spawn_reads_storage_only_after_a_change_and_the_place_only_when_needed() {
    let host = user();
    let flow = flow();
    let registry = Registry::new(vec![Arc::clone(&flow)]).unwrap();
    let counts = Arc::new(Counts::default());
    let hook = |cwd: &'static str, main: &'static str| {
        let ctx = crate::registry::SpawnContext::new(
            Labels::new(),
            Box::new(CountingPlace {
                cwd,
                main,
                counts: Arc::clone(&counts),
            }),
        );
        let counts = Arc::clone(&counts);
        let registry = &registry;
        let host = &host;
        async move {
            registry
                .spawn_labels(
                    &ctx,
                    |_| CountingStorage(&host.store, &counts),
                    |id, e| panic!("{id}: {e}"),
                )
                .await
        }
    };
    // No projects: one read of the (empty) key list; the cwd never
    // resolved. Then nothing at all.
    assert!(hook("/dev/rent", "").await.is_empty());
    assert_eq!(counts.take(), (1, 0, 0));
    assert!(hook("/dev/rent", "").await.is_empty());
    assert_eq!(counts.take(), (0, 0, 0));
    // A change drops the cached list: read again once (keys, one record).
    run_on(
        Arc::clone(&flow),
        &host,
        "new",
        vec![("name", s("rent")), ("folders", list(&["/dev/rent"]))],
    )
    .await
    .unwrap();
    assert_eq!(hook("/dev/rent/x", "/m").await, project_label("rent"));
    assert_eq!(counts.take(), (2, 1, 0), "the cwd placed it: no git read");
    assert_eq!(hook("/wt/x", "/dev/rent").await, project_label("rent"));
    assert_eq!(counts.take(), (0, 1, 1));
    // A refused change drops it too.
    assert!(
        run_on(
            Arc::clone(&flow),
            &host,
            "delete",
            vec![("name", s("nope"))]
        )
        .await
        .is_err()
    );
    assert!(hook("/else", "").await.is_empty());
    assert_eq!(counts.take(), (2, 1, 1));
}

#[tokio::test]
async fn ls_says_this_daemon_stamps_at_spawn() {
    let Ok(ActionOutcome::Data(d)) = run(&user(), "ls", vec![]).await else {
        panic!("ls answers Data");
    };
    let v: serde_json::Value = serde_json::from_str(&d.json).unwrap();
    assert_eq!(v["stamps_at_spawn"], serde_json::Value::Bool(true));
}
