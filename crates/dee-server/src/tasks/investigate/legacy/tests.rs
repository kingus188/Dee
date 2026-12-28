use super::*;
use rusqlite::params;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
};

const ID: &str = "ab1234567890";
const CREATED: &str = "2025-01-02T00:00:00.000Z";
const CID: i64 = 9;

fn sha(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

fn old_store(path: &Path) {
    let old = Connection::open(path).unwrap();
    old.execute_batch("CREATE TABLE durable_schema(singleton,version); INSERT INTO durable_schema VALUES(1,1);
        CREATE TABLE documents(id,kind,family,key_value,scope_kind,owner_id,created_at,retired_at,record);
        CREATE TABLE document_revisions(document_id,seq,kind,version,content);
        CREATE TABLE source_lifecycle(source,revision,revoked_at);
        CREATE TABLE source_message_revocations(source,message_id,revoked_at);
        CREATE TABLE conversations(id,owner_conversation_id,owner_task_id,record);
        CREATE TABLE entries(id,conversation_id,record,head);
        CREATE TABLE tasks(id,conversation_id,kind,status,record);
        INSERT INTO conversations VALUES(9,NULL,NULL,'{\"id\":9}');
        INSERT INTO tasks VALUES(25,9,'\"pi.tool\"','terminal','{\"id\":25,\"conversationId\":9,\"kind\":\"pi.tool\",\"state\":{\"status\":\"terminal\"},\"input\":{\"kind\":\"model\",\"callId\":\"demo\"}}');").unwrap();
    doc(
        &old,
        2,
        "app.index",
        json!({"items":[{"id":CID,"title":"example","createdAt":CREATED}]}),
    );
    let text = format!(
        "已开始，任务 ID：{ID}，分支 fix/pi-{ID}（基于 demo@1234567 的已提交代码，本地未提交改动不在内）。通常几分钟到二十分钟；完成后会尝试推送通知，也可随时用 investigation_status 查看。"
    );
    let receipt = json!({"id":26,"conversationId":CID,"byTaskId":25,"kind":"pi.tool-result",
        "model":[{"role":"toolResult","toolName":"investigate_issue","toolCallId":"demo","isError":false,
        "content":[{"type":"text","text":text}]}],"data":{"diagnostics":[]}});
    old.execute(
        "INSERT INTO entries VALUES(26,9,?,NULL)",
        [receipt.to_string()],
    )
    .unwrap();
}

fn doc(old: &Connection, id: i64, name: &str, data: Value) {
    let header = json!({"id":id,"kind":name,"createdAt":1,"scope":{"kind":"session"}});
    old.execute(
        "INSERT INTO documents VALUES(?,?,0,'\"\"','session',0,1,NULL,?)",
        params![id, json!(name).to_string(), header.to_string()],
    )
    .unwrap();
    old.execute(
        "INSERT INTO document_revisions VALUES(?,1,'base',1,?)",
        (id, data.to_string()),
    )
    .unwrap();
}

struct CopyDir {
    db: Connection,
    run: PathBuf,
    root: tempfile::TempDir,
}

impl CopyDir {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("investigations").join(ID);
        fs::create_dir_all(&run).unwrap();
        let db = Connection::open(root.path().join("dee.sqlite")).unwrap();
        crate::conversations::init(&db).unwrap();
        db.execute(
            "INSERT INTO conversations(id,title,created_at) VALUES(9,'example',?),(10,'other',?)",
            [CREATED, CREATED],
        )
        .unwrap();
        db.execute("INSERT INTO entries(id,conversation_id,kind,text,at) VALUES(100,9,'user',?,1),(101,10,'user',?,2)",
            [format!("查看旧调查 {ID}"),format!("查看旧调查 {ID}")]).unwrap();
        db.execute_batch(
            "INSERT INTO submissions VALUES(100,9,NULL,'placed'),(101,10,NULL,'placed');",
        )
        .unwrap();
        old_store(&root.path().join("agent.sqlite"));
        let f = Self { db, run, root };
        f.provision("0", Some("报告"), 1_750_000_000_000);
        f
    }

    fn provision(&self, code: &str, body: Option<&str>, at: i64) {
        let meta=json!({"id":ID,"repo":"demo","branch":format!("fix/pi-{ID}"),"base":"1234567","kind":"fix","startedAt":at}).to_string();
        fs::write(self.run.join("meta.json"), &meta).unwrap();
        let exit = self.run.join("exit");
        if code == "missing" {
            if exit.exists() {
                fs::remove_file(exit).unwrap()
            }
        } else {
            fs::write(exit, format!("{code}\n")).unwrap();
        }
        if let Some(text) = body {
            fs::write(
                self.run
                    .join(if code == "0" { "report.md" } else { "err.log" }),
                text,
            )
            .unwrap();
        }
        let m = self.root.path().join("dee.sqlite").metadata().unwrap();
        let grant = json!({"conversationId":CID,"createdAt":CREATED,"device":"server","receiptId":26,
            "database":format!("{}:{}",m.dev(),m.ino()),"exit":code,
            "metaSha256":sha(&meta),"bodySha256":body.map(sha).unwrap_or_default()});
        self.db
            .execute(
                "INSERT OR REPLACE INTO settings VALUES(?,?)",
                [format!("legacy.investigation.v1.{ID}"), grant.to_string()],
            )
            .unwrap();
    }
    fn get(&self) -> Value {
        status(&self.db, ID, CID).ok().unwrap()
    }
    fn denied(&self) {
        assert!(matches!(
            status(&self.db, ID, CID),
            Err(super::super::Fault(404, _))
        ))
    }
    fn old(&self) -> Connection {
        Connection::open(self.root.path().join("agent.sqlite")).unwrap()
    }
}

#[test]
fn owner_only_read_only_and_never_merges() {
    let f = CopyDir::new();
    let file = f.root.path().join("agent.sqlite");
    let before = fs::read(&file).unwrap();
    let count = f.db.total_changes();
    let args = json!({"id":ID});
    let call = |name, cid| super::super::tool(&f.db, name, &args, cid);
    let v = call("investigation_status", CID).ok().unwrap();
    assert_eq!(v["report"], "报告");
    assert_eq!(v["status"], "done");
    assert_eq!(v["agent"], "claude");
    assert_eq!(v["policy"], "read-only");
    assert_eq!(v["legacy"], true);
    assert!(call("investigation_status", 10).is_err());
    assert!(call("merge_investigation", CID).is_err());
    assert_eq!(f.db.total_changes(), count);
    assert_eq!(fs::read(file).unwrap(), before);
    f.db.execute(
        "INSERT INTO task_items(id,owner,kind,data) VALUES(?,10,'background','{}')",
        [ID],
    )
    .unwrap();
    assert!(call("investigation_status", CID).is_err());
}

#[test]
fn requires_live_private_web_turn_and_database_grant() {
    let f = CopyDir::new();
    for statement in [
        "DELETE FROM settings",
        "UPDATE settings SET value=json_set(value,'$.database','another') WHERE key LIKE 'legacy.%'",
        "UPDATE settings SET value=json_set(value,'$.device','desktop') WHERE key LIKE 'legacy.%'",
        "UPDATE settings SET value=json_set(value,'$.receiptId',99) WHERE key LIKE 'legacy.%'",
        "UPDATE conversations SET created_at='2025-02-03T00:00:00Z'",
        "UPDATE conversations SET archived_at='then'",
        "UPDATE conversations SET removed=1",
        "UPDATE conversations SET fork_of=10",
        "UPDATE conversations SET channel='desktop'",
        "UPDATE entries SET extra='{\"peer\":\"remote\"}'",
        "UPDATE entries SET text='查看旧调查 000000000000'",
        "UPDATE submissions SET state='done'",
        "INSERT INTO entries VALUES(103,9,'user','取消',3,'{}')",
        "INSERT INTO source_lifecycle VALUES('conv:9',1,NULL)",
        "INSERT INTO source_message_revocations VALUES('conv:9','100','then')",
        "INSERT INTO peer_jobs(id,device,payload,job,owner,revoked) VALUES('x','y','{}','{}',9,1)",
        "INSERT INTO desktop_sessions(device,session,agent,conversation_id,revision) VALUES('x','pi-9','pi',9,1)",
    ] {
        let tx = f.db.unchecked_transaction().unwrap();
        tx.execute(statement, []).unwrap();
        f.denied();
        tx.rollback().unwrap();
    }
    assert_eq!(f.get()["status"], "done");
}

#[test]
fn old_receipt_and_source_must_still_match() {
    for sql in [
        "DELETE FROM entries",
        "UPDATE entries SET conversation_id=10",
        "UPDATE entries SET record=json_set(record,'$.kind','pi.user')",
        "UPDATE entries SET record=json_set(record,'$.model[0].toolName','investigation_status')",
        "UPDATE entries SET record=replace(record,'1234567 的','7654321 的')",
        "UPDATE tasks SET conversation_id=10",
        "UPDATE document_revisions SET content=json_set(content,'$.items[0].archivedAt','then')",
        "INSERT INTO source_message_revocations VALUES('conv:9','26','then')",
        "INSERT INTO source_lifecycle VALUES('conv:9',0,'then')",
    ] {
        let f = CopyDir::new();
        f.old().execute(sql, []).unwrap();
        f.denied();
    }
    let f = CopyDir::new();
    doc(
        &f.old(),
        3,
        "app.peer-jobs",
        json!({"items":[{"targetSession":{"agent":"pi","sessionId":"pi-9"}}]}),
    );
    f.denied();
    let f = CopyDir::new();
    fs::write(f.root.path().join("agent.sqlite-wal"), "synthetic").unwrap();
    f.denied();
}

#[test]
fn snapshots_bound_utf16_and_do_not_infer_success() {
    let f = CopyDir::new();
    let now = chrono::Utc::now().timestamp_millis();
    let prefix = "甲".repeat(5999);
    f.provision("0", Some(&format!("{prefix}😀")), now);
    assert_eq!(f.get()["report"], prefix);
    f.provision("1", None, now);
    assert_eq!(f.get()["status"], "failed");
    let tail = "乙".repeat(1499);
    f.provision("1", Some(&format!("😀{tail}")), now);
    let v = f.get();
    assert_eq!(v["error"], format!("任务失败（退出码 1）：\n{tail}"));
    assert!(v["report"].is_null());
    f.provision("missing", None, now);
    assert_eq!(f.get()["status"], "running");
    f.provision("missing", None, now - 41 * 60_000);
    assert_eq!(f.get()["status"], "failed");
    fs::write(f.run.join("exit"), "0").unwrap();
    f.denied();
}

#[test]
fn rejects_swaps_links_and_overlarge_files() {
    let f = CopyDir::new();
    for id in ["../ab1234567", "AB1234567890", "123"] {
        assert!(status(&f.db, id, CID).is_err())
    }
    let path = f.run.join("report.md");
    fs::write(&path, "swapped").unwrap();
    f.denied();
    fs::write(&path, "报告").unwrap();
    let other = f.root.path().join("other");
    fs::rename(&path, &other).unwrap();
    symlink(&other, &path).unwrap();
    f.denied();
    fs::remove_file(&path).unwrap();
    fs::hard_link(&other, &path).unwrap();
    f.denied();
    fs::remove_file(&path).unwrap();
    f.provision("0", Some(&"a".repeat(1024 * 1024 + 1)), 1_750_000_000_000);
    f.denied();
    let f = CopyDir::new();
    let alt = f.root.path().join("moved");
    fs::rename(&f.run, &alt).unwrap();
    symlink(alt, &f.run).unwrap();
    f.denied();
}
