use super::*;
use crate::tasks::tests::setup;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::fs;

// Synthetic Git objects, independent of the user's working tree and Git configuration.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let git = dir.path().join(".git");
    fs::create_dir_all(git.join("refs/heads")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        git.join("refs/heads/main"),
        "edbffa9d752c72580ee81fa7733f1f251cb2fa70\n",
    )
    .unwrap();
    for (oid, data) in [
        (
            "b29c159765dba0ef0c0395507827e69b0294c6e8",
            "eJxLyslPUjAzZNDXV0jLrCgpLUrlSstTSM5ITc72yU/PzNPQVKhW0NdSSMlXyMsvUShKBSrJUyjJyCxWyMnMS1XQ0leo5QIA/gIV6g==",
        ),
        (
            "278f9021202ab342ce98791b7abd2307106997a7",
            "eJwrKUpNVTA0NGQwNDAwMzFRyMlPz8zTKypm2DRHdHrq7QXveZinBlSoP5vNNOXYC6ia4tTkotQSnIqMDIBAobgyNyczLxuXKgB0KC+H",
        ),
        (
            "edbffa9d752c72580ee81fa7733f1f251cb2fa70",
            "eJyNzVEKwjAMgGGfe4q8C5JmxSwgsqukXYqF1UnpZMefiAfwf/7gT2utpYMP4dSbGRCPWZA8IWkcAiWTkcVH1jjTgOzxKsLKTrf+WBvksvetGdzyZLvW12KX8nzrUuY7eDjjJ5e+j27/afdD7gBOHTA8",
        ),
    ] {
        let path = git.join("objects").join(&oid[..2]);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(&oid[2..]), STANDARD.decode(data).unwrap()).unwrap();
    }
    dir
}

fn args() -> Value {
    json!({"repo":"demo","kind":"fix","problem":"排查checkLogin失败","agent":"claude"})
}

#[tokio::test]
#[cfg(unix)]
async fn local_inspection_only_discovers_committed_source_locations() {
    let dir = fixture();
    let path = fs::canonicalize(dir.path()).unwrap();
    let repos = parse(&format!("demo={}#touch PWNED", path.display()))
        .ok()
        .unwrap();
    fs::write(path.join("login.rs"), "local changes").unwrap();
    fs::write(path.join(".git/config"), "[malformed configuration").unwrap();
    let db = setup();
    let job = start(&db, 1, &args(), &repos, "codex").ok().unwrap();
    let id = string(&job["id"]);
    assert_eq!(id.len(), 12);
    let query = json!({"id":id});
    let status = || tool(&db, "investigation_status", &query, 1).ok().unwrap();
    assert_eq!(status()["status"], "queued");
    assert!(tool(&db, "investigation_status", &query, 2).is_err());
    init(&db).unwrap();
    let (run, prompt) = claim(&db).unwrap().unwrap();
    assert!(prompt.is_empty());
    assert_eq!(status()["status"], "running");
    let item = load(&db, 1, "background", id).ok().unwrap();
    assert!(
        inspect(&item, &parse("demo=/elsewhere").ok().unwrap())
            .await
            .is_err()
    );
    let report = inspect(&item, &repos).await.unwrap();
    assert!(report.contains("login.rs:2"), "{report}");
    for text in [
        "secret.rs",
        "symlink.rs",
        "do not return",
        path.to_str().unwrap(),
    ] {
        assert!(!report.contains(text));
    }
    finish(&db, &run, Ok(report)).unwrap();
    assert_eq!(status()["status"], "done");
    assert!(tool(&db, "merge_investigation", &query, 1).is_err());
    assert!(!path.join("PWNED").exists());
    assert_eq!(
        fs::read_to_string(path.join("login.rs")).unwrap(),
        "local changes"
    );
    assert!(!path.join(".git/index").exists());
    let m = views::management(&db, 1).unwrap();
    assert_eq!(m["executions"][0]["kind"], "background");
    assert!(m["background"][0].get("investigation").is_none());
    assert_eq!(m["runs"][0]["review"]["status"], "pending");
    fs::create_dir(path.join(".git/objects/info")).unwrap();
    fs::write(path.join(".git/objects/info/alternates"), "../other").unwrap();
    assert!(inspect(&item, &repos).await.is_err());
}

#[tokio::test]
async fn untrusted_arguments_capacity_restart_and_late_callback() {
    let db = setup();
    for bad in [
        "demo=relative",
        "demo=/a,demo=/b",
        "../other=/abc",
        "demo=/abc/../x",
        "constructor=/bad",
    ] {
        assert!(parse(bad).is_err());
    }
    let repos = parse("demo=/missing").ok().unwrap();
    for (k, v) in [
        ("problem", json!(" ")),
        ("problem", json!("😀".repeat(2001))),
        ("kind", json!("shell")),
        ("repo", json!("/private")),
        ("agent", json!("bash")),
        ("test", json!("echo")),
    ] {
        let mut value = args();
        value[k] = v;
        assert!(start(&db, 1, &value, &repos, "codex").is_err());
    }
    assert!(tool(&db, "investigation_status", &json!({"id":"../file"}), 1).is_err());
    let first = start(&db, 1, &args(), &repos, "codex").ok().unwrap();
    assert!(start(&db, 2, &args(), &repos, "codex").is_ok());
    assert!(start(&db, 1, &args(), &repos, "codex").is_err());
    let (run, prompt) = claim(&db).unwrap().unwrap();
    let db = std::sync::Mutex::new(db);
    let (changed, _) = tokio::sync::watch::channel(0);
    let result = execute(&db, &changed, &run, &prompt, None, async {
        panic!("no model fallback")
    })
    .await;
    assert!(result.is_err());
    let db = db.into_inner().unwrap();
    init(&db).unwrap();
    finish(&db, &run, Ok("late".into())).unwrap();
    let query = json!({"id":first["id"]});
    let status = tool(&db, "investigation_status", &query, 1).ok().unwrap();
    assert_eq!(status["status"], "failed");
    assert!(string(&status["error"]).contains("重启"));
    assert!(claim(&db).unwrap().is_some());
    assert!(claim(&db).unwrap().is_none());
}
