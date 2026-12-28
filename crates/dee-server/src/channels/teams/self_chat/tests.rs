use super::*;
use std::collections::VecDeque;

#[derive(Default)]
struct Mock {
    responses: VecDeque<Result<Value>>,
    posts: Vec<String>,
    authorized: bool,
}

impl Mock {
    fn poll(&mut self, messages: Vec<Value>) {
        self.responses.push_back(Ok(
            json!({"id":"me","userPrincipalName":"User@example.org"}),
        ));
        self.responses.push_back(Ok(json!({"value":messages})));
    }

    fn delivery(&mut self, source: Value) {
        let receipt = format!("reply-{}", text(&source["id"]));
        self.responses.extend([
            Ok(source),
            Ok(json!({"id":receipt})),
            Ok(note(&receipt, &format!("{PREFIX}answer"))),
        ]);
    }
}

impl Transport for Mock {
    async fn authenticate(&mut self, sending: bool) -> Result<()> {
        self.authorized = sending;
        Ok(())
    }

    async fn request(&mut self, url: Url, body: Option<Value>) -> Result<Value> {
        assert_eq!(url.host_str(), Some("graph.microsoft.com"));
        if let Some(value) = body {
            assert!(self.authorized);
            assert_eq!(url, messages::chat_url(NOTES).unwrap());
            self.posts.push(text(&value["body"]["content"]).to_owned());
        }
        self.responses
            .pop_front()
            .expect("unexpected Graph request")
    }
}

fn note(mid: &str, body: &str) -> Value {
    json!({"id":mid,"chatId":NOTES,"messageType":"message","from":{"user":{"id":"me"}},
        "createdDateTime":(chrono::Utc::now()+chrono::Duration::seconds(1)).to_rfc3339(),
        "body":{"content":body,"contentType":"text"}})
}

fn worker(dir: &Path) -> Worker<Mock> {
    Worker {
        ledger: Ledger::open(dir).unwrap(),
        graph: Mock::default(),
        username: "user".into(),
        chat: NOTES.into(),
    }
}

async fn generate(input: String) -> Result<String> {
    assert_eq!(input, "question");
    Ok(" answer ".into())
}

async fn unexpected(_: String) -> Result<String> {
    panic!("unexpected generation")
}

fn recover(dir: &Path, args: &[&str]) -> Result<Value> {
    let mut command = vec![dir.display().to_string(), "me".into()];
    command.extend(args.iter().map(|s| s.to_string()));
    ledger::recover(&command)
}

#[tokio::test]
async fn baseline_and_echoes_are_excluded_across_restarts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = worker(dir.path());
    let old = note("old", "previous");
    let new = note("input", "question");
    w.graph.poll(vec![old.clone()]);
    assert_eq!(w.tick(unexpected, 1).await?, 0);
    let mut stale = note("stale", "stale");
    stale["createdDateTime"] = json!("2020-01-01T00:00:00Z");
    let page = vec![
        old,
        new.clone(),
        note("echo", &format!("{PREFIX}old")),
        stale,
    ];
    w.graph.poll(page.clone());
    w.graph.delivery(new);
    assert_eq!(w.tick(generate, 3).await?, 1);
    assert_eq!(w.graph.posts, [format!("{PREFIX}answer")]);
    drop(w);
    let mut w = worker(dir.path());
    w.graph.poll(page);
    assert_eq!(w.tick(unexpected, 3).await?, 0);
    assert!(w.ledger.claim("reply-input")?.is_none());
    Ok(())
}

#[tokio::test]
async fn wrong_account_or_malformed_history_cannot_establish_a_baseline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = worker(dir.path());
    w.graph.responses.push_back(Ok(
        json!({"id":"me","userPrincipalName":"other@example.org"}),
    ));
    assert!(w.tick(unexpected, 1).await.is_err());
    for (field, value) in [
        ("chatId", json!("other")),
        ("from", json!({"user":{"id":"other"}})),
        ("createdDateTime", json!("invalid")),
    ] {
        let mut input = note("input", "question");
        input[field] = value;
        w.graph.poll(vec![input]);
        assert!(w.tick(unexpected, 1).await.is_err());
        assert_eq!(w.ledger.since("me")?, None);
    }
    assert!(w.graph.posts.is_empty());
    Ok(())
}

#[tokio::test]
async fn only_a_unique_self_member_chat_or_explicit_notes_is_allowed() -> Result<()> {
    let mut mock = Mock::default();
    assert_eq!(mock.test_chat("me", NOTES).await?, NOTES);
    let chat = json!({"id":"only","chatType":"oneOnOne","members":[{"userId":"me"}]});
    let mut group = chat.clone();
    group["chatType"] = json!("group");
    let mut others = chat.clone();
    others["members"] = json!([{"userId":"me"},{"userId":"other"}]);
    for list in [json!([group]), json!([others]), json!([chat, chat])] {
        mock.responses.push_back(Ok(json!({"value":list})));
        assert!(mock.test_chat("me", "").await.is_err());
    }
    mock.responses.push_back(Ok(json!({"value":[chat]})));
    assert!(mock.test_chat("me", "different").await.is_err());
    mock.responses.push_back(Ok(json!({"value":[chat]})));
    assert_eq!(mock.test_chat("me", "only").await?, "only");
    Ok(())
}

#[tokio::test]
async fn edited_source_and_failed_generation_do_not_send() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = worker(dir.path());
    w.graph.poll(vec![]);
    w.tick(unexpected, 1).await?;
    w.graph.poll(vec![note("edit", "question")]);
    w.graph.responses.push_back(Ok(note("edit", "changed")));
    assert!(w.tick(generate, 1).await.is_err());
    w.graph.poll(vec![note("empty", "question")]);
    assert!(w.tick(async |_| Ok(String::new()), 1).await.is_err());
    w.graph.poll(vec![note("failure", "question")]);
    assert!(
        w.tick(async |_| Err("model failed".into()), 1)
            .await
            .is_err()
    );
    assert!(w.graph.posts.is_empty());
    let states = recover(dir.path(), &["status"])?;
    assert_eq!(states.as_array().unwrap().len(), 3);
    assert!(
        states
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["state"] == "failed")
    );
    Ok(())
}

#[tokio::test]
async fn unknown_post_blocks_new_input_until_audited_skip() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = worker(dir.path());
    w.graph.poll(vec![]);
    w.tick(unexpected, 1).await?;
    let input = note("input", "question");
    w.graph.poll(vec![input.clone()]);
    w.graph.responses.extend([Ok(input), Err("timeout".into())]);
    assert!(w.tick(generate, 1).await.is_err());
    assert_eq!(w.graph.posts.len(), 1);
    drop(w);
    let mut w = worker(dir.path());
    w.graph.poll(vec![note("next", "question")]);
    assert!(w.tick(unexpected, 1).await.is_err());
    assert!(recover(dir.path(), &["retry", "input", "unknown"]).is_err());
    recover(dir.path(), &["skip", "input", "unknown"])?;
    assert!(recover(dir.path(), &["skip", "input", "unknown"]).is_err());
    let action: String = w.ledger.db.query_row(
        "SELECT action FROM recovery_audit WHERE previous_state='unknown'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(action, "skip");
    assert!(w.ledger.retries()?.is_empty());
    assert!(w.graph.posts.is_empty());
    Ok(())
}

#[tokio::test]
async fn known_receipt_requires_exact_readback_after_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut w = worker(dir.path());
    w.graph.poll(vec![]);
    w.tick(unexpected, 1).await?;
    let input = note("input", "question");
    w.graph.poll(vec![input.clone()]);
    w.graph
        .responses
        .extend([Ok(input), Ok(json!({"id":"reply"})), Err("timeout".into())]);
    assert!(w.tick(generate, 1).await.is_err());
    drop(w);
    let mut w = worker(dir.path());
    let receipt = note("reply", &format!("{PREFIX}answer"));
    for (field, wrong) in [
        ("id", json!("other")),
        ("body", json!({"content":"changed"})),
        ("chatId", json!("other")),
        ("from", json!({"user":{"id":"other"}})),
        ("deletedDateTime", json!("now")),
    ] {
        let mut mismatch = receipt.clone();
        mismatch[field] = wrong;
        w.graph.poll(vec![]);
        w.graph.responses.push_back(Ok(mismatch));
        assert!(w.tick(unexpected, 1).await.is_err());
        assert_eq!(recover(dir.path(), &["status"])?[0]["state"], "unknown");
    }
    w.graph.poll(vec![]);
    w.graph.responses.push_back(Ok(receipt));
    assert_eq!(w.tick(unexpected, 1).await?, 0);
    assert_eq!(recover(dir.path(), &["status"])?[0]["state"], "sent");
    assert!(w.graph.posts.is_empty());
    Ok(())
}

#[test]
fn legacy_crash_recovery_locks_and_competing_claims() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Connection::open(dir.path().join("teams-self-chat.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE account(id INTEGER PRIMARY KEY,user_id TEXT,since INTEGER);
        INSERT INTO account VALUES(1,'me',1234);
        CREATE TABLE replies(source_id TEXT PRIMARY KEY,state TEXT,reply_id TEXT);
        INSERT INTO replies VALUES('a','processing',NULL),('b','sending','receipt');",
    )?;
    drop(db);
    let ledger = Ledger::open(dir.path())?;
    assert!(Ledger::open(dir.path()).is_err());
    assert!(ledger.since("other").is_err());
    assert_eq!(ledger.since("me")?, Some(1234));
    assert!(
        ledger::recover(&[
            dir.path().display().to_string(),
            "other".into(),
            "status".into()
        ])
        .is_err()
    );
    assert!(ledger.retries().is_err());
    let rows = recover(dir.path(), &["skip", "b", "unknown"])?;
    assert_eq!(rows[0]["reply_id"], "receipt");
    recover(dir.path(), &["retry", "a", "failed"])?;
    let token = ledger.claim("a")?.unwrap();
    assert!(ledger.claim("a")?.is_none());
    assert!(ledger.sending("a", "stale", "hash").is_err());
    assert!(ledger.finish("a", "stale", false).is_err());
    ledger.sending("a", &token, "hash")?;
    assert!(recover(dir.path(), &["skip", "a", "sending"]).is_err());
    ledger.finish("a", &token, true)?;
    assert!(recover(dir.path(), &["retry", "a", "sent"]).is_err());
    Ok(())
}

#[tokio::test]
async fn missing_retry_does_not_starve_new_notes_and_transient_failures_preserve_it() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let mut w = worker(dir.path());
    w.ledger.baseline("me", ms() - DAY * 2, &[])?;
    for mid in ["missing", "expired", "retry"] {
        let token = w.ledger.claim(mid)?.unwrap();
        w.ledger.finish(mid, &token, false)?;
        recover(dir.path(), &["retry", mid, "failed"])?;
        w.graph.poll(vec![]);
        w.graph.responses.push_back(Err("throttled".into()));
        assert!(w.tick(unexpected, 1).await.is_err());
        assert_eq!(w.ledger.retries()?, [mid]);
        let input = note(mid, "question");
        match mid {
            "missing" => {
                let new = note("new", "question");
                w.graph.poll(vec![new.clone()]);
                w.graph.responses.push_back(Err(Box::new(graph::Missing)));
                w.graph.delivery(new);
                assert_eq!(w.tick(generate, 1).await?, 1);
            }
            "expired" => {
                let mut expired = input;
                expired["createdDateTime"] =
                    json!((chrono::Utc::now() - chrono::Duration::hours(25)).to_rfc3339());
                w.graph.poll(vec![]);
                w.graph.responses.push_back(Ok(expired));
                assert!(w.tick(unexpected, 1).await.is_err());
            }
            _ => {
                w.graph.poll(vec![]);
                w.graph.responses.push_back(Ok(input.clone()));
                w.graph.delivery(input);
                assert_eq!(w.tick(generate, 1).await?, 1);
            }
        }
        assert!(w.ledger.retries()?.is_empty());
    }
    assert_eq!(w.graph.posts.len(), 2);
    Ok(())
}

#[tokio::test]
async fn next_page_is_read_before_processing_and_foreign_cursors_are_rejected() -> Result<()> {
    let mut graph = Mock::default();
    let url = messages::chat_url(NOTES).unwrap();
    for (next, valid) in [
        (format!("{url}?page=2"), true),
        ("https://example.org/".into(), false),
    ] {
        graph.responses.push_back(Ok(
            json!({"value":[note("known","echo")],"@odata.nextLink":next}),
        ));
        if valid {
            graph
                .responses
                .push_back(Ok(json!({"value":[note("new","question")]})));
            assert_eq!(graph.messages(NOTES, ms()).await?[1]["id"], "new");
        } else {
            assert!(graph.messages(NOTES, ms()).await.is_err());
        }
    }
    Ok(())
}

#[test]
fn legacy_html_receipt_must_match_the_original_normalized_text() {
    let mut message = note("receipt", "");
    message["body"] = json!({"contentType":"html","content":"<div>[Dee AI 测试回复] <b>A</b><i>B &amp; C</i></div>"});
    let expected = hash(&format!("{PREFIX}A B & C"));
    assert!(verified(&message, NOTES, "me", "receipt", &expected));
    message["attachments"] = json!([{"name":"changed"}]);
    assert!(!verified(&message, NOTES, "me", "receipt", &expected));
}
