use super::super::tests::THREAD;
use super::*;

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
