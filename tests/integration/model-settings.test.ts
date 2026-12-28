import assert from "node:assert/strict";
import test from "node:test";
import { createServer } from "node:http";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { launch, responseEvents } from "./helpers.js";
import { post, readView } from "./helpers.js";

test("客户端只能选择服务器模型，鉴权和同源保护生效，重启后原会话与分叉使用所选连接", { timeout: 30000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), "pi-model-http-"));
  const calls: { path: string; key: string | undefined; model: string }[] = [];
  const provider = createServer(async (req, res) => {
    let body = "";
    for await (const chunk of req) body += chunk;
    const model = JSON.parse(body).model as string;
    calls.push({ path: req.url!, key: req.headers.authorization, model });
    res.writeHead(200, { "content-type": "text/event-stream" });
    res.end(responseEvents({ text: "已使用服务器连接", tool: "", arguments: "" }));
  });
  provider.listen(0, "127.0.0.1"); await once(provider, "listening");
  const address = provider.address(); assert.ok(address && typeof address === "object");
  const endpoint = `http://127.0.0.1:${address.port}`;
  const catalog = join(directory, "server-models.json");
  await writeFile(catalog, JSON.stringify([
    { id: "primary", name: "主模型", provider: "codex", baseUrl: endpoint + "/old/v1", model: "model-a", apiKey: "old-test-key" },
    { id: "backup", name: "备用模型", provider: "codex", baseUrl: endpoint + "/new/v1", model: "model-b", apiKey: "new-test-key" },
  ]));
  const config = { NODE_ENV: "test", PI_OFFLINE: "1", LLM_MODELS_FILE: catalog, DATA_DIR: directory, NOTIFY_MODE: "off", DEMO_PASSWORD: "test-password" };
  const headers = { authorization: "Basic " + Buffer.from("demo:test-password").toString("base64"), "content-type": "application/json" };
  let service: Awaited<ReturnType<typeof launch>> | undefined;
  try {
    service = await launch(directory, config);
    const path = "/api/settings/model";
    assert.equal((await fetch(service.origin + path)).status, 401);
    assert.equal((await fetch(service.origin + path, { method: "POST", body: "{}" })).status, 401);
    const get = () => fetch(service!.origin + path, { headers });
    const before = await get();
    assert.equal(before.headers.get("cache-control"), "no-store");
    assert.deepEqual(await before.json(), { models: [{ id: "primary", name: "主模型" }, { id: "backup", name: "备用模型" }], selectedModel: "primary", activeModel: "primary", restartRequired: false });
    const id = (await (await fetch(service.origin + "/api/conversations/direct", { method: "POST", headers })).json()).id;
    await fetch(service.origin + `/api/conversations/${id}/messages`, { method: "POST", headers, body: JSON.stringify({ text: "原连接的对话" }) });
    let completed = false;
    for (let attempt = 0; attempt < 500; attempt++) {
      const exported = await fetch(service.origin + `/api/conversations/${id}/export.md`, { headers });
      if ((await exported.text()).includes("已使用服务器连接")) { completed = true; break; }
      await new Promise(resolve => setTimeout(resolve, 20));
    }
    assert.equal(completed, true, "原连接应在切换前完成回复");
    const body = JSON.stringify({ modelId: "backup" });
    assert.equal((await fetch(service.origin + path, { method: "POST", headers: { ...headers, origin: "https://another.example" }, body })).status, 403);
    for (const input of [
      { provider: "codex", baseUrl: endpoint + "/client/v1", model: "client-model", apiKey: "client-test-key" },
      { modelId: "backup", apiKey: "client-test-key" }, { modelId: "missing" },
    ]) {
      assert.equal((await fetch(service.origin + path, { method: "POST", headers, body: JSON.stringify(input) })).status, 400);
    }
    assert.equal((await (await get()).json()).selectedModel, "primary");
    const result = await fetch(service.origin + path, { method: "POST", headers, body });
    assert.equal(result.status, 200);
    const saved = await result.text();
    for (const secret of ["test-key", endpoint, "baseUrl", "apiKey", "provider"]) assert.equal(saved.includes(secret), false);
    assert.equal(JSON.parse(saved).restartRequired, true);
    assert.equal(JSON.parse(saved).selectedModel, "backup");
    const unchanged = await (await fetch(service.origin + "/api/info", { headers })).json();
    assert.equal(unchanged.model, "model-a");
    await service.close(); service = undefined;
    service = await launch(directory, { ...config, DEMO_PASSWORD: "" });
    const restarted = await (await get()).json();
    assert.equal(restarted.restartRequired, false); assert.equal(restarted.activeModel, "backup");
    assert.equal((await post(service.origin, "/api/conversations/direct")).id, id);
    const oldView = await readView(service.origin, id, view => !view.busy);
    const oldEntry = oldView.entries.find(entry => entry.kind === "assistant")?.id;
    assert.ok(oldEntry);
    await post(service.origin, `/api/conversations/${id}/messages`, { text: "检查连接" });
    await readView(service.origin, id, view => view.entries.filter(entry => entry.kind === "assistant").length === 2 && !view.busy);
    const fork = await post(service.origin, `/api/conversations/${id}/fork`, { entryId: oldEntry });
    await post(service.origin, `/api/conversations/${fork.id}/messages`, { text: "从旧记录继续" });
    await readView(service.origin, fork.id, view => view.entries.filter(entry => entry.kind === "assistant").length === 2 && !view.busy);
    assert.deepEqual(calls, [
      { path: "/old/v1/responses", key: "Bearer old-test-key", model: "model-a" },
      { path: "/new/v1/responses", key: "Bearer new-test-key", model: "model-b" },
      { path: "/new/v1/responses", key: "Bearer new-test-key", model: "model-b" },
    ]);
  } finally {
    await service?.close();
    await new Promise<void>(resolve => provider.close(() => resolve()));
    await rm(directory, { recursive: true, force: true });
  }
});
