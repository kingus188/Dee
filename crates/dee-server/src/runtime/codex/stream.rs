use super::*;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{ChildStdin, ChildStdout};

// This process serves exactly one ephemeral thread and one turn.
struct Wire {
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Wire {
    async fn write(&mut self, msg: Value) -> io::Result<()> {
        let mut line = serde_json::to_vec(&msg)?;
        line.push(b'\n');
        self.input.write_all(&line).await
    }

    async fn next(&mut self) -> io::Result<Value> {
        loop {
            let line = self.output.next_line().await?.ok_or(InvalidData)?;
            let v: Value = serde_json::from_str(&line)?;
            if v.get("id").is_some() && v.get("method").is_some() {
                self.write(
                    json!({"id":v["id"],"error":{"code":-32601,"message":"Unsupported request"}}),
                )
                .await?;
                continue;
            }
            return Ok(v);
        }
    }

    async fn request(&mut self, id: u8, method: &str, params: Value) -> io::Result<Value> {
        self.write(json!({"id":id,"method":method,"params":params}))
            .await?;
        loop {
            let mut response = self.next().await?;
            if response["id"] == id {
                return response
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or(InvalidData.into());
            }
        }
    }
}

// Keep a short tail for the final bubble. Avoid breaking fenced code and limit
// the number of early pushes, even when a model produces many small paragraphs.
fn boundary(text: &str, first: bool) -> Option<usize> {
    let minimum = if first { 64 } else { 180 };
    let mut fenced = false;
    let mut count = 0;
    let mut bytes = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        for (offset, ch) in line.char_indices() {
            count += 1;
            if fenced || count < minimum {
                continue;
            }
            if (ch == '\n'
                || matches!(ch, '。' | '！' | '？')
                || (count >= 360 && ch.is_whitespace()))
                && !text[..bytes + offset + ch.len_utf8()].trim().is_empty()
            {
                let end = bytes + offset + ch.len_utf8();
                return (text[end..].trim_start().chars().take(18).count() == 18).then_some(end);
            }
        }
        bytes += line.len();
    }
    None
}

#[derive(Default)]
struct Messages {
    item: String,
    text: String,
    offset: usize,
    emitted: usize,
    running_command: bool,
    answer: Option<Value>,
}

impl Messages {
    fn update(&mut self, method: &str, p: &Value, emit: &mut Emit<'_>) -> io::Result<()> {
        let item = &p["item"];
        match method {
            "item/started"
                if matches!(
                    item["type"].as_str(),
                    Some("commandExecution" | "fileChange")
                ) =>
            {
                self.running_command = true;
            }
            "item/started" if item["type"] == "agentMessage" => {
                self.item = item["id"].as_str().ok_or(InvalidData)?.to_owned();
                self.text.clear();
                self.offset = 0;
            }
            "item/agentMessage/delta" if !self.item.is_empty() && p["itemId"] == self.item => {
                self.text.push_str(p["delta"].as_str().ok_or(InvalidData)?);
                let rest = &self.text[self.offset..];
                if self.emitted < 4
                    && self.text.len() < 60_000
                    && let Some(end) = boundary(rest, self.offset == 0)
                {
                    emit(rest[..end].trim())?;
                    self.emitted += 1;
                    self.offset += end;
                }
            }
            "item/completed" if item["type"] == "agentMessage" && item["id"] == self.item => {
                let text = item["text"].as_str().ok_or(InvalidData)?;
                let tail = text
                    .strip_prefix(&self.text[..self.offset])
                    .ok_or(InvalidData)?
                    .trim();
                if item["phase"] == "commentary" {
                    if !tail.is_empty() && (self.emitted == 0 || self.offset > 0) {
                        emit(tail)?;
                        self.emitted += 1;
                    }
                } else if !text.trim().is_empty() {
                    self.answer = Some(json!({"text":text,"tool":"","remaining":tail}));
                }
                self.item.clear();
            }
            _ => (),
        }
        Ok(())
    }
}

pub(super) async fn respond(
    mut command: Command,
    model: &str,
    sandbox: &str,
    cwd: &Path,
    prompt: &str,
    input: &str,
    mut emit: Emit<'_>,
) -> io::Result<Value> {
    let mut child = command.spawn()?;
    let mut wire = Wire {
        input: child.stdin.take().ok_or(InvalidData)?,
        output: BufReader::new(child.stdout.take().ok_or(InvalidData)?).lines(),
    };
    wire.request(
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"dee","title":"Dee","version":"0.1.0"},"capabilities":{}
        }),
    )
    .await?;
    wire.write(json!({"method":"initialized","params":{}}))
        .await?;
    let started = wire
        .request(
            2,
            "thread/start",
            json!({
                "cwd":cwd,"ephemeral":true,"sandbox":sandbox,"approvalPolicy":"never",
                "model":model,"modelProvider":"dee","baseInstructions":prompt
            }),
        )
        .await?;
    let expected = if sandbox == "danger-full-access" {
        "dangerFullAccess"
    } else {
        "readOnly"
    };
    if started["sandbox"]["type"] != expected
        || started["approvalPolicy"] != "never"
        || started["model"] != model
    {
        return Err(InvalidData.into());
    }
    let thread = started["thread"]["id"].as_str().ok_or(InvalidData)?;
    let turn = wire
        .request(
            3,
            "turn/start",
            json!({
                "threadId":thread,"input":[{"type":"text","text":input}]
            }),
        )
        .await?;
    let id = turn["turn"]["id"].as_str().ok_or(InvalidData)?;
    let mut messages = Messages::default();
    let progress_at = tokio::time::Instant::now() + std::time::Duration::from_secs(6);
    loop {
        let v = tokio::select! {
            result = wire.next() => result?,
            () = tokio::time::sleep_until(progress_at),
                if messages.running_command && messages.emitted == 0 && messages.text.is_empty() => {
                emit("正在这台 Mac 上处理你的请求。")?;
                messages.emitted += 1;
                continue;
            }
        };
        let p = &v["params"];
        if p["threadId"] != thread {
            continue;
        }
        let method = v["method"].as_str().unwrap_or_default();
        if method == "turn/completed" && p["turn"]["id"] == id {
            if p["turn"]["status"] != "completed" {
                return Err(InvalidData.into());
            }
            return messages.answer.ok_or(InvalidData.into());
        }
        if p["turnId"] == id {
            messages.update(method, p, &mut emit)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_assistant_text_is_split_and_final_tail_is_not_repeated() {
        let mut messages = Messages::default();
        let mut parts = Vec::new();
        let mut emit: Emit<'_> = &mut |s| {
            parts.push(s.to_owned());
            Ok(())
        };
        let started = json!({"item":{"type":"agentMessage","id":"a"}});
        messages
            .update("item/started", &started, &mut emit)
            .unwrap();
        let private = json!({"itemId":"a","delta":"private".repeat(80)});
        messages
            .update("item/commandExecution/outputDelta", &private, &mut emit)
            .unwrap();
        messages
            .update("item/reasoning/textDelta", &private, &mut emit)
            .unwrap();
        let first = format!("{}。", "首段".repeat(36));
        let last = "末段".repeat(20);
        let text = format!("{first}\n\n{last}");
        for ch in text.chars() {
            let p = json!({"itemId":"a","delta":ch.to_string()});
            messages
                .update("item/agentMessage/delta", &p, &mut emit)
                .unwrap();
        }
        let end =
            json!({"item":{"id":"a","type":"agentMessage","text":text,"phase":"final_answer"}});
        messages.update("item/completed", &end, &mut emit).unwrap();
        assert_eq!(parts, [first]);
        let answer = messages.answer.unwrap();
        assert_eq!(answer["text"], text);
        assert_eq!(answer["remaining"], last);
    }

    #[test]
    fn short_answers_and_code_stay_together() {
        assert_eq!(boundary("已处理。", true), None);
        let code = format!("```rust\n{}\n```", "语句。\n".repeat(90));
        assert_eq!(boundary(&code, true), None);
    }
}
