use dee_protocol::conversations::{ToolArgs, Usage};
use dee_protocol::daily_reports::DailyReportInput;
use dee_protocol::daylight::DaylightTaskPatch;
use dee_protocol::socket::{ApiRequest, ServerMessage};
use dee_protocol::tasks::CalendarRule;
use dee_protocol::teams_triage::TeamsTriageActionResult;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

fn round_trip<T: Serialize + DeserializeOwned>(value: Value) {
    let decoded = serde_json::from_value::<T>(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), value);
}

#[test]
fn omission_and_null_have_distinct_meanings() {
    round_trip::<DaylightTaskPatch>(json!({}));
    round_trip::<DaylightTaskPatch>(json!({"dueDate": null}));
    round_trip::<DaylightTaskPatch>(json!({"dueDate": "2026-01-01", "position": 0.5}));
    assert!(serde_json::from_value::<DaylightTaskPatch>(json!({"title": null})).is_err());
    round_trip::<DailyReportInput>(json!({"markdown": "", "revision": null}));
    assert!(serde_json::from_value::<DailyReportInput>(json!({"markdown": ""})).is_err());
}

#[test]
fn socket_discriminators_and_unknown_payloads() {
    round_trip::<ApiRequest>(json!({
        "type":"request", "id":"a", "method":"POST", "path":"/", "body":{"nested":[null, 1]}
    }));
    round_trip::<ServerMessage>(json!({"type":"response","id":"a","status":200,"data":null}));
    let mut event = json!({"type":"event", "event":"peer-tasks", "data":{"deviceId":"local"}});
    round_trip::<ServerMessage>(event.clone());
    event["event"] = json!("view");
    assert!(serde_json::from_value::<ServerMessage>(event).is_err());
}

#[test]
fn calendar_variants_require_their_own_fields() {
    let mut rule = json!({"kind":"daily", "time":"08:00", "timeZone":"UTC"});
    round_trip::<CalendarRule>(rule.clone());
    rule["kind"] = json!("weekly");
    assert!(serde_json::from_value::<CalendarRule>(rule.clone()).is_err());
    rule["weekdays"] = json!([1, 5]);
    round_trip::<CalendarRule>(rule);
    round_trip::<CalendarRule>(json!({
        "kind":"monthly", "time":"08:00", "timeZone":"UTC", "monthDay":7
    }));
}

#[test]
fn literal_flags_and_open_records_preserve_wire_values() {
    round_trip::<TeamsTriageActionResult>(json!({"ok":true}));
    assert!(serde_json::from_value::<TeamsTriageActionResult>(json!({"ok":false})).is_err());
    round_trip::<ToolArgs>(json!({"task":"a", "seconds":0.25, "custom":{"x":null}}));
    round_trip::<Usage>(json!({"models":{"a":{"inputTokens":4, "models":{"b":{}}}}}));
}

#[test]
fn checked_in_frontend_contracts_match_rust() {
    let check = std::process::Command::new(env!("CARGO_BIN_EXE_dee-protocol"))
        .arg("--check")
        .status()
        .unwrap();
    assert!(check.success());
}
