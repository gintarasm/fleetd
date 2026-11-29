//! The projects workflow through the registry (params validated, host
//! capability-checked, as in the daemon), on a fake host.

use std::sync::Arc;

use fleet_proto::param_value::Value;
use fleet_proto::{ParamValue, RunAction, StringList};

use super::*;
use crate::checked::CancelFlag;
use crate::fake::FakeHost;
use crate::host::Caller;
use crate::registry::Registry;

const HOME: &str = "/home/u";

fn flow() -> Arc<dyn Workflow> {
    Arc::new(Projects::new(Arc::new(|| HOME.to_owned())))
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
    let registry = Registry::new(vec![flow()]).unwrap();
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
fn the_manifest_is_storage_only() {
    let m = flow().manifest().unwrap();
    assert!(m.allows_storage());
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
