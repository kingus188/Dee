import type { ConversationView } from "@assistant/contracts";
import { native, codexBinary, stop } from "./native.js";
import { createServer } from "node:http";
import { once } from "node:events";
import { randomUUID } from "node:crypto";
import assert from "node:assert/strict";
export { stop };

export function responseEvents(answer: unknown) {
  const text = typeof answer === "string" ? answer : JSON.stringify(answer);
  const item = { type: "message", id: "msg_1", role: "assistant", phase: "final_answer",
    content: [{ type: "output_text", text }] };
  return [
    { type: "response.created", response: { id: "resp_1" } },
    { type: "response.output_item.done", item },
    { type: "response.completed", response: { id: "resp_1", status: "completed",
      usage: { input_tokens: 5, output_tokens: 3, total_tokens: 8 } } },
  ].map(event => "data: " + JSON.stringify(event) + "\n\n").join("");
}

async function fixtureModel() {
  const provider = createServer(async (req, res) => {
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const body = JSON.parse(raw);
    const payload = body.input.at(-1).content.findLast((part: { text?: string }) => part.text?.startsWith("["));
    if (!payload) {
      res.writeHead(400).end("Missing transcript");
      return;
    }
    const transcript = JSON.parse(payload.text);
    const user = transcript.findLast((m: { role: string }) => m.role === "user");
    const results = transcript.filter((m: { role: string }) => m.role === "toolResult");
    const tasks = ["第一步：查资料", "第二步：等待 10 秒", "第三步：整理结论"];
    const answer = { text: "演示任务完成。", tool: "", arguments: "" };
    if (user?.content[0] === "聊天回归" && results.length < 6) {
      answer.tool = "todo";
      answer.text = "";
      answer.arguments = JSON.stringify({ action: results.length < 3 ? "add" : "done", text: tasks[results.length % 3] });
    } else if (user?.content[0] === "停止检查" && !results.length) {
      answer.tool = "wait_seconds";
      answer.text = "";
      answer.arguments = JSON.stringify({ seconds: 10 });
    }
    res.writeHead(200, { "content-type": "text/event-stream" });
    res.end(responseEvents(body.text?.format?.schema ? answer : answer.text));
  });
  provider.listen(0, "127.0.0.1");
  await once(provider, "listening");
  const address = provider.address();
  assert.ok(address && typeof address === "object");
  return { provider, url: "http://127.0.0.1:" + address.port + "/v1" };
}

export async function post(origin: string, path: string, data: unknown = {}) {
  const response: Response = await fetch(origin + path, {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(data),
  });
  const raw = await response.text();
  if (!raw) throw new Error("接口返回空响应：" + path + " HTTP " + response.status);
  const body = JSON.parse(raw);
  assert.equal(response.status < 400, true, JSON.stringify(body));
  return body;
}
export async function launch(dataDir: string, overrides: NodeJS.ProcessEnv = {}) {
  const cli = codexBinary();
  const fixture = overrides.LLM_BASE_URL || overrides.LLM_MODELS_FILE ? undefined : await fixtureModel();
  const env = {
    DEE_CODEX_BIN: cli, LLM_MODEL: "gpt-5.4", LLM_API_KEY: randomUUID(), LLM_BASE_URL: fixture?.url,
    PI_OFFLINE: "1", DATA_DIR: dataDir, DATABASE_URL: "sqlite", PORT: "0", NODE_ENV: "test", NOTIFY_MODE: "off",
    ...overrides,
  };
  try {
    const service = await native("dee-server", env);
    service.child.once("exit", () => fixture?.provider.close());
    return service;
  } catch (error) {
    fixture?.provider.close();
    throw error;
  }
}

export async function readView(origin: string, id: number, ready: (view: ConversationView) => boolean = () => true) {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 20000);
  let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
  try {
    const response = await fetch(origin + `/api/conversations/${id}/events`, { signal: controller.signal });
    assert.equal(response.status, 200);
    reader = response.body!.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    while (true) {
      const part = await reader.read();
      if (part.done) throw new Error("SSE 在期望状态前关闭");
      buffer += decoder.decode(part.value, { stream: true });
      let end: number;
      while ((end = buffer.indexOf("\n\n")) >= 0) {
        const frame = buffer.slice(0, end); buffer = buffer.slice(end + 2);
        const line = frame.split("\n").find(value => value.startsWith("data: "));
        if (line) {
          const view: ConversationView = JSON.parse(line.slice(6));
          if (ready(view)) return view;
        }
      }
    }
  } finally { clearTimeout(timeout); controller.abort(); await reader?.cancel().catch(() => {}); }
}
