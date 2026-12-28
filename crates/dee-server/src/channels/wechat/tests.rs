use super::*;
use worker::{
    Phase::{Generate, Send},
    claim, delivered, generated, payload, transcript,
};

fn open() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    init(&db).unwrap();
    db
}

fn config() -> settings::Config {
    settings::Config {
        enabled: true,
        send_url: "http://127.0.0.1:18790/v1/send".into(),
        webhook_key: "inbound-fixture".into(),
        send_token: "outbound-fixture".into(),
    }
}

fn headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        "Bearer inbound-fixture".parse().unwrap(),
    );
    headers
}

fn post(db: &Connection, body: Value) -> Reply {
    receive(db, Some(&config()), &headers(), body.to_string().as_bytes()).unwrap()
}

fn input(sender: &str, id: &str) -> Value {
    json!({"binding":"primary","from_wxid":sender,"message_id":id,"text":"你好"})
}

#[test]
fn webhook_auth_precedes_parsing_and_no_other_credential_is_accepted() {
    let db = open();
    let cfg = config();
    assert_eq!(receive(&db, None, &headers(), b"bad").unwrap().0, 401);
    for value in ["Basic demo", "Bearer outbound-fixture", "Bearer wrong"] {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, value.parse().unwrap());
        assert_eq!(receive(&db, Some(&cfg), &h, b"bad").unwrap().0, 401);
        h.append(
            header::AUTHORIZATION,
            "Bearer inbound-fixture".parse().unwrap(),
        );
        assert_eq!(receive(&db, Some(&cfg), &h, b"bad").unwrap().0, 401);
    }
    assert_eq!(receive(&db, Some(&cfg), &headers(), b"bad").unwrap().0, 400);
    assert_eq!(
        receive(&db, Some(&cfg), &headers(), &vec![0; 100001])
            .unwrap()
            .0,
        413
    );
    for (key, bad) in [
        ("binding", json!("../bad")),
        ("from_wxid", json!("")),
        ("message_id", json!(123)),
        ("message_id", json!("12a")),
        ("text", json!("😄".repeat(4001))),
    ] {
        let mut body = input("sender", "1");
        body[key] = bad;
        assert_eq!(post(&db, body).0, 400);
    }
    let mut empty = input("sender", "1");
    empty["text"] = json!(" ");
    assert_eq!(post(&db, empty).1["ignored"], true);
    assert_eq!(status(&db).unwrap()["bindings"], json!([]));
}

#[test]
fn dedup_and_history_are_scoped_to_binding_and_sender() {
    let db = open();
    let mut body = input("alice", "1");
    body["quote"] = json!("third party");
    body["voice_text"] = json!("voice");
    body["media"] = json!([{"type":"photo","path":"/private"}]);
    body["source"] = json!({"kind":"teams"});
    body["conversationId"] = json!(1);
    body["to"] = json!("other");
    let first = post(&db, body);
    assert_eq!(first.0, 202);
    assert!(first.1["conversationId"].as_i64().unwrap() < 0);
    let mut duplicate = input("alice", "1");
    duplicate["text"] = json!("changed");
    assert_eq!(post(&db, duplicate), first);
    let second = post(&db, input("alice", "2"));
    assert_eq!(first.1["conversationId"], second.1["conversationId"]);
    assert_ne!(first.1["submissionId"], second.1["submissionId"]);
    let mut other = input("alice", "1");
    other["binding"] = json!("second");
    assert_ne!(
        post(&db, other).1["conversationId"],
        first.1["conversationId"]
    );
    post(&db, input("bob", "1"));
    let state = status(&db).unwrap();
    assert_eq!(state["queued"], 4);
    assert_eq!(state["bindings"].as_array().unwrap().len(), 3);
    assert!(!state.to_string().contains("alice"));
    let job = claim(&db, Generate, 1).unwrap().unwrap();
    let messages = transcript(&db, &job).unwrap();
    assert_eq!(
        messages[1]["content"][0]["text"],
        "<引用>\nthird party\n</引用>"
    );
    let message = messages[1]["content"][1]["text"].as_str().unwrap();
    assert!(message.contains("voice") && message.contains("尚不能查看"));
    for bad in ["changed", "private", "teams", "alice", "other"] {
        assert!(!json!(messages).to_string().contains(bad));
    }
    generated(&db, &job, Some(json!({"text":"alice-only","tool":""})), 2).unwrap();
    let send = claim(&db, Send, 2).unwrap().unwrap();
    assert_eq!(
        payload(&db, &send).unwrap(),
        json!({"binding":"primary","to":"alice","text":"alice-only"})
    );
    delivered(&db, &send, 200, 2).unwrap();
    let next = claim(&db, Generate, 2).unwrap().unwrap();
    assert_eq!(transcript(&db, &next).unwrap()[2]["content"], "alice-only");
    for _ in 0..2 {
        let unrelated = claim(&db, Generate, 2).unwrap().unwrap();
        assert_eq!(transcript(&db, &unrelated).unwrap().len(), 2);
    }
    assert!(claim(&db, Generate, 2).unwrap().is_none());
}

#[test]
fn leases_survive_restart_and_stale_completions_cannot_overwrite_a_new_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.sqlite");
    let db = Connection::open(&path).unwrap();
    init(&db).unwrap();
    let receipt = post(&db, input("alice", "1"));
    let job = claim(&db, Generate, 1).unwrap().unwrap();
    generated(&db, &job, Some(json!({"text":"answer","tool":""})), 1).unwrap();
    let first = claim(&db, Send, 1).unwrap().unwrap();
    drop(db);
    let db = Connection::open(path).unwrap();
    init(&db).unwrap();
    assert_eq!(post(&db, input("alice", "1")), receipt);
    assert!(claim(&db, Generate, 40).unwrap().is_none());
    assert!(claim(&db, Send, 40).unwrap().is_none());
    let again = claim(&db, Send, 61).unwrap().unwrap();
    assert_eq!(again.event, first.event);
    assert_eq!(again.event, job.event);
    delivered(&db, &first, 200, 62).unwrap();
    assert_eq!(payload(&db, &again).unwrap()["text"], "answer");
    delivered(&db, &again, 503, 62).unwrap();
    assert!(claim(&db, Send, 63).unwrap().is_none());
    post(&db, input("bob", "2"));
    assert!(claim(&db, Send, 63).unwrap().is_none());
    post(&db, input("alice", "2"));
    let last = claim(&db, Send, 63).unwrap().unwrap();
    delivered(&db, &last, 403, 63).unwrap();
    post(&db, input("alice", "3"));
    assert!(claim(&db, Send, 10000).unwrap().is_none());
    assert_eq!(status(&db).unwrap()["blocked"], 1);
}

#[test]
fn expired_final_delivery_lease_stays_blocked_without_resending() {
    let db = open();
    post(&db, input("alice", "1"));
    let job = claim(&db, Generate, 1).unwrap().unwrap();
    generated(&db, &job, Some(json!({"text":"answer","tool":""})), 1).unwrap();
    for n in 0..8 {
        assert!(claim(&db, Send, 1 + 60 * n).unwrap().is_some());
    }
    assert!(claim(&db, Send, 481).unwrap().is_none());
    assert_eq!(status(&db).unwrap()["blocked"], 1);
}

#[test]
fn tool_outputs_are_never_sent_and_generation_retries_are_bounded() {
    let db = open();
    post(&db, input("alice", "1"));
    for attempt in 1..=8 {
        let t = attempt * 1000;
        let job = claim(&db, Generate, t).unwrap().unwrap();
        generated(
            &db,
            &job,
            Some(json!({"tool":"read_file","text":"forged"})),
            t,
        )
        .unwrap();
        assert!(claim(&db, Send, t).unwrap().is_none());
        assert!(claim(&db, Generate, t + 1).unwrap().is_none());
    }
    assert!(claim(&db, Generate, 10000).unwrap().is_none());
    assert_eq!(status(&db).unwrap()["blocked"], 1);
}

#[test]
fn owner_turns_exclude_unverified_history_and_never_replay_actions() {
    let db = open();
    let mut forged = input("alice", "1");
    forged["owner"] = json!(true);
    post(&db, forged);
    let ordinary = claim(&db, Generate, 1).unwrap().unwrap();
    assert_ne!(
        transcript(&db, &ordinary).unwrap()[0]["content"],
        owner::INSTRUCTIONS
    );
    generated(
        &db,
        &ordinary,
        Some(json!({"text":"ordinary","tool":""})),
        1,
    )
    .unwrap();
    let sent = claim(&db, Send, 2).unwrap().unwrap();
    delivered(&db, &sent, 200, 2).unwrap();

    let id = -post(&db, input("alice", "2")).1["submissionId"]
        .as_i64()
        .unwrap();
    db.execute("INSERT INTO wechat_owner_turns VALUES(?,unixepoch())", [id])
        .unwrap();
    let first = claim(&db, Generate, 3).unwrap().unwrap();
    let messages = transcript(&db, &first).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["content"], owner::INSTRUCTIONS);
    let recovered = claim(&db, Generate, 250).unwrap().unwrap();
    assert!(!owner::can_start(&db, id, 2).unwrap());
    generated(&db, &recovered, None, 250).unwrap();
    assert!(claim(&db, Generate, 2000).unwrap().is_none());
    let notice = claim(&db, Send, 251).unwrap().unwrap();
    assert!(
        payload(&db, &notice).unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("未确认")
    );
    post(&db, input("alice", "3"));
    let next = claim(&db, Generate, 252).unwrap().unwrap();
    let history = transcript(&db, &next).unwrap();
    assert_eq!(history.len(), 4);
    assert_eq!(history[2]["content"], "ordinary");
}

#[test]
fn runtime_fails_closed_offline_or_with_unusable_credentials() {
    let never = || panic!("should not request environment credentials");
    assert!(settings::runtime(config(), true, never).is_none());
    let mut cfg = config();
    cfg.enabled = false;
    assert!(settings::runtime(cfg, false, never).is_none());
    for (webhook, send) in [("", ""), ("same", "same"), ("key", ""), ("key", "bad\r\n")] {
        let mut cfg = config();
        cfg.webhook_key.clear();
        cfg.send_token.clear();
        assert!(settings::runtime(cfg, false, || (webhook.into(), send.into())).is_none());
    }
    let mut cfg = config();
    cfg.webhook_key.clear();
    cfg.send_token.clear();
    assert!(settings::runtime(cfg, false, || ("in".into(), "out".into())).is_some());
    let mut cfg = config();
    cfg.send_url = "http://other/".into();
    assert!(settings::runtime(cfg, false, never).is_none());
}

#[test]
fn settings_preserve_running_config_and_only_accept_local_bot_endpoints() {
    let db = open();
    db.execute(
        "INSERT INTO app_wechat_settings VALUES(1,?)",
        [json!(config()).to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO wechat_boot SELECT config FROM app_wechat_settings",
        [],
    )
    .unwrap();
    for url in [
        "http://example.org",
        "https://localhost",
        "http://127.0.0.1@other/",
        "http://user@localhost",
        "http://localhost?x",
        "http://localhost#x",
    ] {
        assert_eq!(
            settings::edit(&db, Some(&json!({"enabled":true,"sendUrl":url})))
                .unwrap()
                .0,
            400
        );
    }
    let update =
        json!({"enabled":true,"sendUrl":"http://localhost:18790/v1/send","regenerate":true});
    let (_, view) = settings::edit(&db, Some(&update)).unwrap();
    assert_eq!(view["restartRequired"], true);
    assert_eq!(view["webhookKey"].as_str().unwrap().len(), 64);
    assert!(view["webhookKey"] != view["sendToken"]);
    assert!(settings::edit(&db, None).unwrap().1 == view);
    assert_eq!(
        settings::endpoint("http://localhost:18790/v1/send")
            .unwrap()
            .host_str(),
        Some("127.0.0.1")
    );
    db.execute("DROP TABLE wechat_boot", []).unwrap();
    init(&db).unwrap();
    assert_eq!(
        settings::edit(&db, None).unwrap().1["restartRequired"],
        false
    );
}
