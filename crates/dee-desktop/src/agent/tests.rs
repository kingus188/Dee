use super::*;
use std::os::unix::fs::PermissionsExt;

const THREAD: &str = "01234567-1234-4234-9234-0123456789ab";

#[test]
fn ipc_encodes_json_and_form_responses_as_data() {
    let input = "O'Connor\n\"\\任务\"";
    let DesktopEvent::Script(script) = reply(THREAD, Ok(input.into())) else {
        panic!("missing script")
    };
    let args = script
        .strip_prefix("window.__deeReply?.(...")
        .unwrap()
        .strip_suffix(')')
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(args).unwrap(),
        serde_json::json!([THREAD, true, input])
    );
}

#[test]
fn ipc_requires_local_root_and_private_main_frame_nonce() {
    let root = Url::parse("http://127.0.0.1:3465/").unwrap();
    let body = format!("token\n{THREAD}\nsnapshot\n");
    assert!(request(&root, "http://127.0.0.1:3465/#chat", "token", &body).is_some());
    assert!(request(&root, root.as_str(), "other", &body).is_none());
    for url in [
        "http://127.0.0.1:3465/api/data",
        "http://127.0.0.1:3465/?file=1",
        "http://127.0.0.1:3466/",
        "https://example.test/",
        "blob:http://127.0.0.1:3465/id",
        "about:blank",
    ] {
        assert!(request(&root, url, "token", &body).is_none());
    }
    let remote = Url::parse("https://example.test/").unwrap();
    assert!(!trusted(&remote, remote.as_str()));
    assert!(
        request(
            &root,
            root.as_str(),
            "token",
            "token\n');alert(1)//\nsnapshot\n"
        )
        .is_none()
    );
}

pub(super) fn fixture(dir: &Path) -> Shared {
    let binary = dir.join("fake");
    let node = std::process::Command::new("which")
        .arg("node")
        .output()
        .unwrap();
    assert!(node.status.success());
    std::os::unix::fs::symlink(
        String::from_utf8(node.stdout).unwrap().trim(),
        dir.join("node"),
    )
    .or_else(|err| {
        if err.kind() == io::ErrorKind::AlreadyExists {
            Ok(())
        } else {
            Err(err)
        }
    })
    .unwrap();
    fs::write(dir.join("provider.cjs"), include_str!("provider.cjs")).unwrap();
    fs::write(&binary, r#"#!/bin/sh
set -eu
case "$*" in
  exec*|--print*"--output-format json "*) ;;
  *) exec "$HOME/node" "$HOME/provider.cjs" "$@";;
esac
test -z "${DEE_MCP_SOCKET:-}"
text=$(cat)
case "$text" in
  hang) echo "$$" > pid; exec /bin/sleep 30;;
  fail) echo 'private diagnostics' >&2; exit 1;;
esac
thread=01234567-1234-4234-9234-0123456789ab
case "$1" in
  exec)
    case "$*" in *"--sandbox read-only"*"approval_policy=\"never\""*) ;; *) exit 2;; esac
    case "$text:$*" in
      *:*"resume -- $thread") ;;
      second:*|*:*resume*) exit 3;;
    esac
    if [ "$text" = wrong ]; then thread=11234567-1234-4234-9234-0123456789ab; fi
    echo "{\"type\":\"thread.started\",\"thread_id\":\"$thread\"}"
    echo '{"type":"item.completed","item":{"type":"error","severity":"warning"}}'
    echo '{"type":"turn.started"}'
    printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"答复\n第2行"}}'
    if [ "$text" = incomplete ]; then exit 0; fi
    echo '{"type":"turn.completed"}'
    ;;
  --print)
    case "$*" in *"--permission-mode dontAsk"*"--strict-mcp-config"*"--resume 21234567-1234-4234-9234-0123456789ab") ;; *) exit 4;; esac
    echo '{"type":"result","subtype":"success","is_error":false,"session_id":"21234567-1234-4234-9234-0123456789ab","result":"claude"}'
    ;;
  *) exit 5;;
esac
"#).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    Arc::new(Mutex::new(Agent {
        knowledge: knowledge::Selection::open(dir).unwrap(),
        home: dir.into(),
        codex: Some(binary.clone()),
        claude: Some(binary.clone()),
        omp: Some(binary.clone()),
        pi: Some(binary.clone()),
        acp: Some(binary),
        live: protocol::Live::default(),
        store: Store::open(dir).unwrap(),
        run: None,
        choosing: false,
        storage_failed: false,
    }))
}

async fn turn(agent: &Shared, input: &str, expected: &str) {
    dispatch(agent, &format!("send\n{input}")).await.unwrap();
    settled(agent, expected).await;
}

async fn settled(agent: &Shared, expected: &str) {
    timeout(Duration::from_secs(10), async {
        while agent.lock().unwrap().run.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(agent.lock().unwrap().store.active().status, expected);
}

#[path = "protocol_tests.rs"]
mod protocol_tests;

#[tokio::test]
async fn original_thread_survives_restart_switch_and_failures() {
    let dir = tempfile::tempdir().unwrap();
    let agent = fixture(dir.path());
    turn(&agent, "one\n中文\n');alert(1)//", "done").await;
    let snapshot = dispatch(&agent, "snapshot\n").await.unwrap();
    assert!(snapshot.contains(THREAD));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&snapshot).unwrap()["messages"][0]["text"],
        "中文\n');alert(1)//"
    );
    assert_eq!(
        agent.lock().unwrap().store.active().messages[1].1,
        "答复\n第2行"
    );
    drop(agent);
    let agent = fixture(dir.path());
    assert!(dispatch(&agent, "send\none\nagain").await.is_err());
    dispatch(&agent, "selectAgent\nclaude").await.unwrap();
    assert!(agent.lock().unwrap().store.active().messages.is_empty());
    turn(&agent, "c\nstart", "done").await;
    dispatch(&agent, "selectAgent\ncodex").await.unwrap();
    turn(&agent, "two\nsecond", "done").await;
    turn(&agent, "three\nwrong", "failed").await;
    turn(&agent, "four\nincomplete", "failed").await;
    turn(&agent, "five\nfail", "failed").await;
    let snapshot = dispatch(&agent, "snapshot\n").await.unwrap();
    assert!(snapshot.contains(THREAD));
    assert!(!snapshot.contains("diagnostics"));
    assert_eq!(agent.lock().unwrap().store.active().messages.len(), 7);
    dispatch(&agent, "newSession\n").await.unwrap();
    assert!(agent.lock().unwrap().store.active().thread.is_empty());
    assert!(dispatch(&agent, "send\ntwo\nsecond").await.is_err());
    turn(&agent, "six\nfresh", "done").await;
}

#[tokio::test]
async fn cancels_worker_and_rejects_workspace_or_permission_injection() {
    let dir = tempfile::tempdir().unwrap();
    let agent = fixture(dir.path());
    for bad in [
        "selectAgent\nacp",
        "selectAgent\ncodex\n--full-auto",
        "chooseWorkspace\n/tmp",
        "approve\n1",
        "send\na\n ",
    ] {
        assert!(dispatch(&agent, bad).await.is_err());
    }
    dispatch(&agent, "send\nrun\nhang").await.unwrap();
    let pid = dir.path().join("workspace/pid");
    timeout(Duration::from_secs(3), async {
        while !pid.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(dispatch(&agent, "newSession\n").await, Err(BUSY));
    assert_eq!(dispatch(&agent, "selectAgent\nclaude").await, Err(BUSY));
    dispatch(&agent, "abort\n").await.unwrap();
    let id = fs::read_to_string(pid).unwrap().trim().parse().unwrap();
    timeout(Duration::from_secs(3), async {
        while nix::sys::signal::kill(nix::unistd::Pid::from_raw(id), None).is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(agent.lock().unwrap().store.active().status, "cancelled");
}

#[test]
fn workspace_and_request_binding_survive_interruption() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    assert!(Store::open(dir.path()).is_err());
    let workspace = store.active().workspace.clone();
    store.begin("req", "first").unwrap();
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(store.active().status, "interrupted");
    store
        .select("codex".into(), "/other".into(), false)
        .unwrap();
    assert!(store.active().messages.is_empty());
    store.select("codex".into(), workspace, false).unwrap();
    assert!(store.seen("req"));
    assert_eq!(store.active().messages[0].1, "first");
    drop(store);
    let path = dir.path().join("sessions-v1");
    fs::write(&path, "broken").unwrap();
    assert!(Store::open(dir.path()).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "broken");
}

#[test]
fn bundle_and_explicit_dev_binary_paths() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("Dee Test.app/Contents/MacOS");
    fs::create_dir_all(&bin).unwrap();
    let desktop = bin.join("dee-desktop");
    let codex = bin.join("codex");
    assert_eq!(cli::resolve("codex", &desktop, dir.path(), None), None);
    fs::write(&codex, "fixture").unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        cli::resolve("codex", &desktop, dir.path(), None),
        Some(codex.clone())
    );
    assert_eq!(
        cli::resolve(
            "codex",
            Path::new("target/debug/dee-desktop"),
            dir.path(),
            Some(codex.clone().into_os_string())
        ),
        Some(codex)
    );
}
