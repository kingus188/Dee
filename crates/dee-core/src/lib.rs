#![forbid(unsafe_code)]

pub mod runs;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Bind approval to the task and both session addresses, excluding progress updates.
pub fn peer_digest(job: &Value) -> String {
    let session = |s: &Value| {
        if s.is_null() {
            Value::Null
        } else {
            json!([s["agent"], s["sessionId"]])
        }
    };
    let body = json!([
        job["id"],
        job["source"],
        job["target"],
        job["task"],
        job["workspace"],
        job["constraints"],
        job["acceptanceCriteria"],
        session(&job["sourceSession"]),
        session(&job["targetSession"])
    ]);
    format!("{:x}", Sha256::digest(body.to_string()))
}
