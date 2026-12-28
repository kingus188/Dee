use dee_core::peer_digest;
use serde_json::json;

#[test]
fn approval_matches_the_legacy_digest_with_absent_and_populated_fields() {
    // Captured from peerPayloadDigest before retiring the TypeScript runtime.
    let minimal = json!({"id":"id","source":"desktop-a","target":"server","task":"read record"});
    assert_eq!(
        peer_digest(&minimal),
        "27fb37eb6b1e03f29430a872e18cf0dfa2bd7a4205352fa749e3882ef2e23915"
    );
    let mut job = json!({
        "id":"id","source":"desktop-a","target":"server","task":"读 😀\n记录",
        "workspace":"/tmp/unit","constraints":"read only","acceptanceCriteria":"end",
        "sourceSession":{"agent":"codex","sessionId":"a"},
        "targetSession":{"agent":"pi","sessionId":"b"}
    });
    let expected = "7418f9f71ac869678c4b3b8342a18e1472fb6cd5691774d56697ef0be982f85b";
    assert_eq!(peer_digest(&job), expected);
    job["status"] = json!("running");
    assert_eq!(peer_digest(&job), expected);
    for field in job
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| *key != "status")
    {
        let mut changed = job.clone();
        changed[field] = json!(null);
        assert_ne!(peer_digest(&changed), expected, "{field}");
    }
}
