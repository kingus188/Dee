use super::*;
use rusqlite::Connection;

const SETTINGS: &str = "/api/settings/mail";

fn settings() -> Value {
    json!({
        "enabled":true,
        "tenantId":"11111111-1111-1111-1111-111111111111",
        "clientId":"22222222-2222-2222-2222-222222222222",
    })
}

async fn assert_offline(request: RequestBuilder) {
    let error = body(request, 409).await;
    assert!(error["error"].as_str().unwrap().contains("离线"));
}

#[tokio::test]
async fn offline_settings_persist_without_exposing_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let password = Uuid::new_v4().to_string();
    let app = Server::start(dir.path(), &password, &[]).await;
    response(app.client.get(app.url(SETTINGS)), 401).await;
    response(
        app.post(SETTINGS, &settings())
            .header("origin", "https://evil.test"),
        403,
    )
    .await;
    let mut invalid = settings();
    invalid["clientId"] = json!("not-a-uuid");
    response(app.post(SETTINGS, &invalid), 400).await;
    let saved = response(app.post(SETTINGS, &settings()), 200).await;
    assert_eq!(saved.headers()["cache-control"], "no-store");
    assert_eq!(saved.json::<Value>().await.unwrap()["enabled"], true);
    assert_offline(app.post("/api/mail/login", &json!({}))).await;
    app.stop().await;

    let tokens = json!({
        "accessToken":"private-test-access", "refreshToken":"private-test-refresh",
        "expiresAt":9999999999999_i64
    });
    let changed = Connection::open(dir.path().join("dee.sqlite"))
        .unwrap()
        .execute(
            "UPDATE outlook_state SET value=json_set(value,'$.tokens',json(?)) WHERE id=1",
            [tokens.to_string()],
        )
        .unwrap();
    assert_eq!(changed, 1);

    let app = Server::start(dir.path(), &password, &[]).await;
    let text = response(app.get(SETTINGS), 200).await.text().await.unwrap();
    assert!(!text.contains("private-test"));
    let status: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(status["connected"], true);
    assert_eq!(status["clientId"], settings()["clientId"]);
    response(app.get("/api/mail/notices?after=bad"), 400).await;
    let cleared = body(app.post("/api/mail/disconnect", &json!({})), 200).await;
    assert_eq!(cleared["connected"], false);
    app.stop().await;
}

#[tokio::test]
async fn saved_account_login_requires_auth_and_same_origin_and_hides_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("account.json");
    let username = "synthetic@example.test";
    let password = Uuid::new_v4().to_string();
    let account = json!({"account":{
        "tenantId":settings()["tenantId"],"clientId":settings()["clientId"],
        "username":username,"password":password
    }});
    let mut options = std::fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    serde_json::to_writer(options.open(&file).unwrap(), &account).unwrap();
    let file = file.to_str().unwrap();
    let app = Server::start(
        dir.path(),
        &Uuid::new_v4().to_string(),
        &[("MAIL_ACCOUNT_FILE", file)],
    )
    .await;
    let text = response(app.get(SETTINGS), 200).await.text().await.unwrap();
    for secret in [username, &password, file] {
        assert!(!text.contains(secret));
    }
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["savedAccountAvailable"],
        true
    );
    let path = "/api/mail/login-account";
    response(app.client.post(app.url(path)).json(&json!({})), 401).await;
    response(
        app.post(path, &json!({}))
            .header("origin", "https://evil.test"),
        403,
    )
    .await;
    assert_offline(app.post(path, &json!({}))).await;
    app.stop().await;
}
