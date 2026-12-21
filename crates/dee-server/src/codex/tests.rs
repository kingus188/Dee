use super::*;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::TcpListener,
    time::{Duration, timeout},
};

#[test]
fn rejects_incomplete_turns_and_invalid_decisions() {
    let reply = br#"{"type":"item.completed","item":{"type":"agent_message","text":"partial"}}"#;
    assert!(final_response(reply).is_err());
    assert!(decision("  ", &[]).is_err());
    assert_eq!(
        decision("hello", &[]).unwrap(),
        json!({"text":"hello","tool":"","arguments":{}})
    );
    for (text, tool, args) in [
        ("", "unknown", "{}"),
        ("", "report", "[]"),
        ("", "report", "null"),
        ("answer", "report", "{}"),
        ("answer", "", "{}"),
        (" ", "", ""),
    ] {
        let raw = json!({"text": text, "tool": tool, "arguments": args});
        assert!(decision(&raw.to_string(), &["report"]).is_err());
    }
}

#[tokio::test]
#[ignore = "requires the native Codex CLI in PATH or DEE_CODEX_BIN"]
async fn native_cli_round_trip() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let key = uuid::Uuid::new_v4().to_string();
    let tools =
        [json!({"name":"report","description":"Fetch report","parameters":{"type":"object"}})];
    let mut messages = vec![
        json!({"role":"system","content":"Use Dee."}),
        json!({"role":"user","content":"Read report"}),
    ];
    for (index, answer) in [
        json!({"text":"","tool":"report","arguments":"{\"day\":1}"}),
        json!({"text":"Done","tool":"","arguments":""}),
        json!({"text":"","tool":"undeclared","arguments":"{}"}),
        json!("Plain response"),
    ]
    .into_iter()
    .enumerate()
    {
        let tools: &[Value] = if answer.is_string() { &[] } else { &tools };
        let mock = async {
            let (stream, _) = server.accept().await.unwrap();
            let mut socket = BufReader::new(stream);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("POST /v1/responses "));
            let mut length = None;
            let mut authenticated = false;
            loop {
                line.clear();
                assert!(socket.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                let (header, value) = line.trim().split_once(':').unwrap();
                if header.eq_ignore_ascii_case("content-length") {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
                if header.eq_ignore_ascii_case("authorization") {
                    authenticated = value.trim() == format!("Bearer {key}");
                }
            }
            assert!(authenticated);
            let mut bytes = vec![0; length.unwrap()];
            socket.read_exact(&mut bytes).await.unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains(&key));
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["model"], "gpt-5.4");
            let input = body["input"].as_array().unwrap();
            assert!(
                input.iter().any(
                    |item| item["role"] == "developer" && item.to_string().contains("Use Dee.")
                )
            );
            let schema = &body["text"]["format"]["schema"];
            if tools.is_empty() {
                assert!(schema.is_null());
            } else {
                assert_eq!(schema["properties"]["tool"]["enum"], json!(["", "report"]));
            }
            assert!(
                body["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|t| t["name"] == "message_user")
            );
            let last = input.last().unwrap();
            let history: Vec<Value> =
                serde_json::from_str(last["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(history[0], json!({"role":"user","content":["Read report"]}));
            if index > 0 {
                assert_eq!(
                    history[1]["content"][0],
                    json!({"id":"call1","name":"report","arguments":{"day":1}})
                );
                assert_eq!(
                    history[2],
                    json!({"role":"toolResult","id":"call1","name":"report","isError":false,"content":["null"]})
                );
            }
            let text = match answer {
                Value::String(text) => text,
                _ => answer.to_string(),
            };
            let item = json!({"type":"message","id":"msg_1","role":"assistant","phase":"final_answer",
                "content":[{"type":"output_text","text":text}]});
            let mut response = String::from(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            for event in [
                json!({"type":"response.created","response":{"id":"resp_1"}}),
                json!({"type":"response.output_item.done","item":item}),
                json!({"type":"response.completed","response":{"id":"resp_1","status":"completed",
                    "usage":{"input_tokens":5,"output_tokens":3,"total_tokens":8}}}),
            ] {
                response.push_str(&format!("data: {event}\n\n"));
            }
            socket.write_all(response.as_bytes()).await.unwrap();
        };
        let result = timeout(Duration::from_secs(15), async {
            let mut mock = Box::pin(mock);
            let mut generate = Box::pin(generate("gpt-5.4", &url, &key, &messages, tools));
            tokio::select! {
                () = &mut mock => generate.await,
                _ = &mut generate => panic!("CLI exited before mock responded"),
            }
        })
        .await
        .unwrap();
        let result = result.map(|mut v| {
            let usage = v.as_object_mut().unwrap().remove("usage").unwrap();
            assert_eq!(usage["input_tokens"], 5);
            assert_eq!(usage["output_tokens"], 3);
            v
        });
        match index {
            0 => {
                assert_eq!(
                    result.unwrap(),
                    json!({"text":"","tool":"report","arguments":{"day":1}})
                );
                messages.push(json!({"role":"assistant","content":[{"type":"toolCall","id":"call1","name":"report","arguments":{"day":1}}]}));
                messages.push(json!({"role":"toolResult","toolCallId":"call1","toolName":"report","isError":false,"content":[{"type":"text","text":"null"}]}));
            }
            1 => assert_eq!(
                result.unwrap(),
                json!({"text":"Done","tool":"","arguments":{}})
            ),
            2 => assert_eq!(result.unwrap_err(), FAILURE),
            _ => assert_eq!(
                result.unwrap(),
                json!({"text":"Plain response","tool":"","arguments":{}})
            ),
        }
    }
}

#[tokio::test]
#[ignore = "requires the native Codex CLI in PATH or DEE_CODEX_BIN"]
async fn dropping_generation_closes_pending_request() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let messages = [json!({"role":"user","content":"wait"})];
    timeout(Duration::from_secs(10), async {
        let mut pending = Box::pin(generate("gpt-5.4", &url, "mock", &messages, &[]));
        let mut stream = tokio::select! {
            accepted = server.accept() => accepted.unwrap().0,
            _ = &mut pending => panic!("CLI exited before connecting"),
        };
        let mut prefix = [0; 4];
        stream.read_exact(&mut prefix).await.unwrap();
        assert_eq!(&prefix, b"POST");
        drop(pending);
        tokio::io::copy(&mut stream, &mut tokio::io::sink())
            .await
            .unwrap();
    })
    .await
    .unwrap();
}
