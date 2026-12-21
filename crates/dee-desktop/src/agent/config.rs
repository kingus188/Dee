use super::{Agent, INVALID, Reply, Session, cli};
use serde_json::{Value, json};
use std::path::Path;
use tokio::{io::AsyncReadExt, process::Command};

pub(super) fn defaults(kind: &str) -> Value {
    match kind {
        "codex" => {
            json!({"executable":kind,"args":[],"sandbox":"read-only","approvalPolicy":"on-request"})
        }
        "claude" => json!({"executable":kind,"args":[],"permissionMode":"default"}),
        _ => json!({"executable":kind,"args":[],"access":"ask"}),
    }
}

pub(super) fn name(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.trim().is_empty()
            && s.len() <= 256
            && !s.starts_with('-')
            && !s.contains(char::is_control)
    })
}

pub(super) fn valid(kind: &str, c: &Value) -> bool {
    let Some(map) = c.as_object() else {
        return false;
    };
    // A renderer cannot choose an arbitrary executable or smuggle private CLI settings.
    if c["executable"] != kind || !matches!(kind, "codex" | "claude" | "omp" | "acp" | "pi") {
        return false;
    }
    let Some(args) = c["args"].as_array() else {
        return false;
    };
    if !args.is_empty()
        && (kind != "acp"
            || args.len() > 2
            || args
                .iter()
                .any(|v| !matches!(v.as_str(), Some("acp" | "--acp" | "--stdio" | "stdio"))))
    {
        return false;
    }
    map.iter().all(|(k, v)| match k.as_str() {
        "executable" | "args" => true,
        "model" | "effort" => name(v).is_some(),
        "provider" => kind == "pi" && name(v).is_some(),
        "mode" => kind == "acp" && (name(v).is_some() || v == ""),
        "access" => {
            matches!(kind, "omp" | "acp" | "pi") && matches!(v.as_str(), Some("ask" | "full"))
        }
        "permission" => {
            matches!(kind, "claude" | "codex")
                && (v == "autoEdit" || v == "default" || (kind == "codex" && v == "readOnly"))
        }
        "sandbox" => {
            kind == "codex"
                && matches!(
                    v.as_str(),
                    Some("workspace-write" | "read-only" | "danger-full-access")
                )
        }
        "approvalPolicy" => {
            kind == "codex" && matches!(v.as_str(), Some("never" | "on-request" | "untrusted"))
        }
        "permissionMode" => {
            kind == "claude"
                && matches!(
                    v.as_str(),
                    Some(
                        "default"
                            | "acceptEdits"
                            | "dontAsk"
                            | "plan"
                            | "auto"
                            | "bypassPermissions"
                    )
                )
        }
        _ => false,
    }) && (c["sandbox"] != "danger-full-access" || c["approvalPolicy"] == "never")
}

impl Agent {
    pub(super) fn selection(&self, input: &str) -> Result<(String, Value), &'static str> {
        let v: Value = match input {
            "codex" | "claude" => json!({"kind":input}),
            _ => serde_json::from_str(input).map_err(|_| INVALID)?,
        };
        let kind = v["kind"].as_str().ok_or(INVALID)?;
        let mut c = self.store.settings(kind, &self.store.active().workspace);
        if kind == "pi" {
            if v.get("config").is_some() {
                return Err(INVALID);
            }
            if let Some(model) = v.get("piModel") {
                if model.is_null() {
                    c.as_object_mut()
                        .unwrap()
                        .retain(|k, _| k != "provider" && k != "model");
                } else {
                    c["model"] = model["modelId"].clone();
                    c["provider"] = model["provider"].clone();
                }
            }
            if let Some(effort) = v.get("piEffort") {
                if effort.is_null() {
                    c.as_object_mut().unwrap().remove("effort");
                } else {
                    c["effort"] = effort.clone();
                }
            }
            if let Some(access) = v.get("piAccess") {
                c["access"] = access.clone();
            }
        } else if let Some(cfg) = v.get("config") {
            c = cfg.clone();
            // Accept a path typed in Settings only when it matches the host's pinned CLI.
            if c["executable"].as_str().is_some_and(|v| {
                Path::new(v).is_absolute() && self.binary(kind) == Ok(Path::new(v))
            }) {
                c["executable"] = json!(kind);
            }
            if !valid(kind, &c) {
                return Err(INVALID);
            }
            let auto = c["permission"] == "autoEdit";
            if kind == "codex" {
                if c.get("sandbox").is_none() {
                    c["sandbox"] = json!(if c["permission"] == "readOnly" {
                        "read-only"
                    } else {
                        "workspace-write"
                    });
                }
                if c.get("approvalPolicy").is_none() {
                    c["approvalPolicy"] = json!(if auto { "on-request" } else { "untrusted" });
                }
            }
            if kind == "claude" && c.get("permissionMode").is_none() {
                c["permissionMode"] = json!(if auto { "acceptEdits" } else { "default" });
            }
        }
        if !valid(kind, &c) {
            return Err(INVALID);
        }
        self.binary(kind)?;
        Ok((kind.into(), c))
    }
}

pub(super) fn configure(cmd: &mut Command, s: &Session, inspect: bool) {
    let c = &s.config;
    match s.agent.as_str() {
        "codex" => {
            cmd.args(["app-server", "--listen", "stdio://"]);
        }
        "claude" => {
            cmd.args([
                "--print",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--permission-prompt-tool=stdio",
                "--include-partial-messages",
                "--strict-mcp-config",
                "--setting-sources",
                "user",
                "--settings",
                r#"{"disableAllHooks":true}"#,
            ]);
            if inspect {
                cmd.args([
                    "--no-session-persistence",
                    "--tools",
                    "",
                    "--permission-mode",
                    "dontAsk",
                ]);
            } else {
                let mode = c["permissionMode"].as_str().unwrap_or("default");
                cmd.args(["--permission-mode", mode]);
                if mode == "bypassPermissions" {
                    cmd.arg("--allow-dangerously-skip-permissions");
                }
                if !s.thread.is_empty() {
                    cmd.args(["--resume", &s.thread]);
                }
                for k in ["model", "effort"] {
                    if let Some(v) = name(&c[k]) {
                        cmd.arg(format!("--{k}")).arg(v);
                    }
                }
            }
        }
        "omp" => {
            cmd.arg("acp");
        }
        "acp" => {
            for arg in c["args"].as_array().unwrap() {
                cmd.arg(arg.as_str().unwrap());
            }
        }
        "pi" => {
            cmd.args([
                "--mode",
                "rpc",
                "--no-extensions",
                "--no-skills",
                "--no-prompt-templates",
                "--no-mcp",
                "--no-context-files",
                "--no-approve",
                "--no-tools",
                // Pi discovers SYSTEM.md and APPEND_SYSTEM.md independently of context files.
                "--system-prompt",
                "",
                "--append-system-prompt",
                "",
            ]);
            cmd.env("PI_OFFLINE", "1");
            if inspect {
                cmd.arg("--no-session");
            } else if !s.thread.is_empty() {
                cmd.args(["--session", &s.thread]);
            }
        }
        _ => unreachable!(),
    }
}

pub(super) async fn permissions(mut cmd: Command, kind: &str) -> Reply {
    const ERROR: &str = "无法读取本机 Agent 权限参数";
    if !matches!(kind, "codex" | "claude") {
        return Ok("[]".into());
    }
    let mut child = cli::Worker(cmd.arg("--help").spawn().map_err(|_| ERROR)?);
    child.0.stdin.take();
    let mut help = String::new();
    let mut stdout = child.0.stdout.take().ok_or(ERROR)?.take(1024 * 1024);
    stdout.read_to_string(&mut help).await.map_err(|_| ERROR)?;
    if stdout.limit() == 0 || !child.0.wait().await.map_err(|_| ERROR)?.success() {
        return Err(ERROR);
    }
    let mut rows = vec![];
    for (key, flag, options) in [
        (
            "permissionMode",
            "--permission-mode",
            &[
                "default",
                "acceptEdits",
                "plan",
                "bypassPermissions",
                "dontAsk",
                "auto",
            ][..],
        ),
        (
            "sandbox",
            "--sandbox",
            &["read-only", "workspace-write", "danger-full-access"][..],
        ),
        (
            "approvalPolicy",
            "--ask-for-approval",
            &["untrusted", "on-request", "never"][..],
        ),
    ] {
        if (kind == "claude") != (key == "permissionMode") {
            continue;
        }
        let section = help
            .split_once(flag)
            .ok_or(ERROR)?
            .1
            .lines()
            .take_while(|line| !line.trim_start().starts_with("--") && !line.contains(", --"))
            .collect::<Vec<_>>()
            .join(" ");
        let values: Vec<_> = options
            .iter()
            .filter(|v| {
                section
                    .split(|c: char| !c.is_ascii_alphabetic() && c != '-')
                    .any(|s| s == **v)
            })
            .collect();
        if values.is_empty() {
            return Err(ERROR);
        }
        rows.push(json!({"parameter":key,"values":values}));
    }
    Ok(json!(rows).to_string())
}
