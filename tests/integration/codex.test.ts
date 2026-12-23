import assert from "node:assert/strict";
import test from "node:test";
import { createServer } from "node:http";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import { readConfig, startServer } from "../../apps/server/dist/index.js";
import { post, readView } from "./helpers.js";

test("Codex SDK uses the configured Responses endpoint and returns Dee tool results to the next turn", { timeout: 45000 }, async t => {
  const directory = await mkdtemp(join(tmpdir(), "dee-sdk-test-"));
  const key = randomUUID(), date = "2026-11-02";
  const requests: string[] = [];
  let failure: unknown;
  const upstream = createServer(async (req, res) => {
    try {
      let raw = "";
      req.setEncoding("utf8");
      for await (const chunk of req) raw += chunk;
      assert.equal(req.url, "/v1/responses");
      assert.ok(req.headers.authorization === "Bearer " + key);
      assert.ok(!raw.includes(key));
      const body = JSON.parse(raw);
      assert.equal(body.model, "gpt-5.4");
      assert.ok(body.text.format.schema.properties.tool.enum.includes("get_daily_report"));
      assert.ok(body.tools.every((tool: { name?: string }) => tool.name === "message_user"));
      requests.push(body.input.at(-1).content[0].text);
      const answer = [
        { text: "", tool: "get_daily_report", arguments: JSON.stringify({ date }) },
        { text: "尚无日报记录", tool: "", arguments: "" },
        { text: "", tool: "undeclared_tool", arguments: "{}" },
      ][requests.length - 1];
      assert.ok(answer);
      const item = { type: "message", id: "msg_1", role: "assistant", phase: "final_answer",
        content: [{ type: "output_text", text: JSON.stringify(answer) }] };
      res.writeHead(200, { "content-type": "text/event-stream" });
      for (const event of [
        { type: "response.created", response: { id: "resp_1" } },
        { type: "response.output_item.done", item },
        { type: "response.completed", response: { id: "resp_1", status: "completed",
          usage: { input_tokens: 5, output_tokens: 3, total_tokens: 8 } } },
      ]) res.write("data: " + JSON.stringify(event) + "\n\n");
      res.end();
    } catch (error) {
      failure = error;
      res.writeHead(400).end();
    }
  });
  upstream.listen(0, "127.0.0.1");
  await once(upstream, "listening");
  const address = upstream.address();
  assert.ok(address && typeof address === "object");
  t.after(async () => {
    upstream.close();
    await rm(directory, { recursive: true, force: true });
  });
  const config = readConfig({ NODE_ENV: "test", PI_OFFLINE: "1", DATA_DIR: directory, PORT: "0",
    LLM_BASE_URL: `http://127.0.0.1:${address.port}/v1`, LLM_MODEL: "gpt-5.4", LLM_API_KEY: key });
  let service = await startServer(config, "127.0.0.1");
  try {
    const { id } = await post(service.origin, "/api/conversations/direct");
    await post(service.origin, `/api/conversations/${id}/messages`, { text: "读取 " + date + " 的日报" });
    const view = await readView(service.origin, id, state => !state.busy && state.entries.some(entry => entry.kind === "assistant"));
    if (failure) throw failure;
    assert.equal(requests.length, 2);
    assert.match(requests[0], /读取 2026-11-02/);
    const result = JSON.parse(requests[1]).at(-1);
    assert.equal(result.role, "toolResult");
    assert.equal(result.name, "get_daily_report");
    assert.equal(result.isError, false);
    assert.deepEqual(result.content, ["null"]);
    assert.ok(view.entries.some(entry => entry.kind === "assistant" && entry.text.includes("尚无日报记录")));
    await service.close();
    service = await startServer(config, "127.0.0.1");
    await post(service.origin, `/api/conversations/${id}/messages`, { text: "继续核对" });
    const failed = await readView(service.origin, id, state => !state.busy && state.entries.some(entry => entry.text.includes("继续核对")));
    if (failure) throw failure;
    assert.equal(requests.length, 3);
    assert.match(requests[2], /尚无日报记录/);
    assert.match(JSON.stringify(failed.entries), /Codex 执行失败/);
    assert.ok(!JSON.stringify(failed.entries).includes("undeclared_tool"));
  } finally { await service.close(); }
});
