use super::*;

pub(super) enum Outcome {
    Sent,
    Retry(String, i64),
    Failed(String),
}

fn retry_after(header: &str, now: i64) -> i64 {
    let s = header.trim();
    let at = if s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse::<i64>()
            .ok()
            .and_then(|n| n.checked_mul(1000))
            .and_then(|ms| now.checked_add(ms))
    } else {
        DateTime::parse_from_rfc2822(s)
            .ok()
            .map(|t| t.timestamp_millis())
    };
    at.filter(|t| *t > now && *t <= 8_640_000_000_000_000)
        .unwrap_or(now)
}

fn classify(code: u16, after: &str, now: i64, feishu: bool, body: &[u8]) -> Outcome {
    if (200..300).contains(&code) {
        if feishu && !serde_json::from_slice::<Value>(body).is_ok_and(|v| v["code"] == 0) {
            return Outcome::Retry("Feishu rejected notification".into(), now);
        }
        Outcome::Sent
    } else if matches!(code, 408 | 429 | 500..=599) {
        Outcome::Retry(format!("HTTP {code}"), retry_after(after, now))
    } else {
        Outcome::Failed(format!("HTTP {code}"))
    }
}

async fn send(
    client: &reqwest::Client,
    c: &Config,
    job: &outbox::Job,
) -> Result<Outcome, reqwest::Error> {
    let mut response = client
        .post(&c.url)
        .header("content-type", "application/json")
        .header("x-pi-event-id", &job.id)
        .body(job.body.clone())
        .send()
        .await?;
    let code = response.status();
    let mut body = Vec::new();
    if code.is_success() && c.kind == "feishu" {
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > 65536 {
                return Ok(Outcome::Retry("Feishu rejected notification".into(), 0));
            }
            body.extend_from_slice(&chunk);
        }
    }
    let after = response
        .headers()
        .get("retry-after")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    Ok(classify(
        code.as_u16(),
        after,
        Utc::now().timestamp_millis(),
        c.kind == "feishu",
        &body,
    ))
}

async fn drain(app: &crate::state::App, c: &Config, client: &reqwest::Client) -> Sql<()> {
    for _ in 0..20 {
        let claim = outbox::claim(&app.locked(), c, Utc::now().timestamp_millis())?;
        let Some(job) = claim else { break };
        let result = send(client, c, &job)
            .await
            .unwrap_or_else(|_| Outcome::Retry("Network error or timeout".into(), 0));
        outbox::finish(
            &app.locked(),
            c,
            &job,
            result,
            Utc::now().timestamp_millis(),
        )?;
    }
    Ok(())
}

pub async fn work(app: Arc<crate::state::App>) {
    let c = Config::configured();
    if !c.enabled() {
        return;
    }
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        eprintln!("通知客户端初始化失败，待发送记录仍保留");
        return;
    };
    loop {
        if drain(&app, &c, &client).await.is_err() {
            eprintln!("通知队列处理失败，稍后重试")
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod checks {
    use super::*;
    #[test]
    fn response_policy() {
        assert!(matches!(
            classify(200, "", 0, true, br#"{"code":0}"#),
            Outcome::Sent
        ));
        assert!(matches!(
            classify(200, "", 0, true, b"{}"),
            Outcome::Retry(_, 0)
        ));
        assert!(matches!(
            classify(302, "", 0, false, b""),
            Outcome::Failed(_)
        ));
        assert!(matches!(
            classify(429, "120", 1000, false, b""),
            Outcome::Retry(_, 121000)
        ));
        assert!(matches!(
            classify(503, "Thu, 01 Jan 1970 00:02:00 GMT", 1000, false, b""),
            Outcome::Retry(_, 120000)
        ));
        assert_eq!(retry_after("999999999999999999", 42), 42);
    }
}
