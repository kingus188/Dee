import { peerServer } from "./peer-server.js";
import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fauxAssistantMessage, fauxToolCall } from "@earendil-works/pi-ai/providers/faux";
import { createModelCatalog } from "@assistant/runtime";
import { openDesktopAgent } from "../dist/local-agent.js";
import { openAgentSettings } from "../dist/agent-settings.js";
import { createAgentRequest } from "../dist/peer-connection.js";

const model = { api: "faux", apiKey: "", baseUrl: "", model: "", contextWindow: 128000, maxTokens: 8192 };
async function until<T>(read: () => Promise<T>, ready: (value: T) => boolean): Promise<T> {
  const deadline = Date.now() + 12000;
  do { const value = await read(); if (ready(value)) return value; await new Promise(resolve => setTimeout(resolve, 10)); } while (Date.now() < deadline);
  throw new Error("source transport integration timed out");
}

for (const revoke of [false, true, "cancel-arrived-first"] as const) test(`two-process source proof over real WS/HTTP, cancelled during desktop confirmation=${revoke}`, { timeout: 30000 }, async t => {
  const directory = await mkdtemp(join(tmpdir(), "dee-source-transport-"));
  const server = await peerServer(directory);
  t.after(async () => { await server.close(); await rm(directory, { recursive: true, force: true }); });
  const { origin, token } = server;
  const desktop = join(directory, "desktop"); await mkdir(desktop);
  const settings = openAgentSettings(desktop); settings.selectAgent({ kind: "pi", piAccess: "ask" });
  const secret = "approved-workspace-content-" + revoke;
  await writeFile(join(settings.get().workspace!, "fixture.txt"), secret);
  let entered = false, release!: () => void, proofRequests = 0, sockets = 0;
  const gate = new Promise<boolean>(resolve => { release = () => resolve(true); });
  const results: string[] = [];
  const catalog = await createModelCatalog(model, transcript => {
    const last = transcript.messages.at(-1);
    if (last?.role === "toolResult") { results.push(JSON.stringify(last)); return fauxAssistantMessage("desktop checked"); }
    return fauxAssistantMessage(fauxToolCall("read", { path: "fixture.txt" }), { stopReason: "toolUse" });
  });
  const transport = createAgentRequest({ origin: () => origin, serverId: () => origin, username: () => undefined, password: () => undefined, token: () => token,
    socket: url => { sockets++; return new WebSocket(url); }, fetch: async (url, init) => { if (url.includes("/authority?")) proofRequests++; return fetch(url, init); },
  });
  t.after(() => transport.close());
  const agent = await openDesktopAgent({ directory: desktop, settings, request: transport, serverId: () => origin,
    confirm: async () => { entered = true; return gate; }, loadModels: async () => ({ ...catalog, model: { ...model, hasApiKey: false } }),
  });
  const device = settings.get().nodeId;
  try {
    const job = await server.issue(device, "read fixture.txt");
    const status = () => server.get(device, job.id);
    await until(() => agent.snapshot(), snapshot => snapshot.jobs.some(value => value.id === job.id));
    assert.equal(results.length, 0);
    await agent.approve(job.id); await until(async () => entered, Boolean);
    if (revoke) await server.cancel(device, job.id);
    if (revoke === "cancel-arrived-first") {
      await until(() => agent.peerStatus(job.id), value => !!value.cancellation?.requestedAt);
      assert.equal(results.length, 0, "target receives cancellation before approval is released");
    }
    release();
    const final = await until(() => status(), value => value.status === "done" || value.status === "failed");
    if (revoke) {
      assert.ok(final.cancellation?.requestedAt);
      assert.ok(final.cancellation.confirmedAt);
      assert.equal(final.status, "failed");
      assert.equal(final.result, "已取消");
      if (results.length === 0) {
        // The pushed cancellation can abort the dedicated submission before a
        // denied tool result reaches another model turn. Require durable target
        // confirmation, not merely the absence of model output.
        const stopped = await until(() => agent.peerStatus(job.id), value => value.status === "failed" && !!value.cancellation?.confirmedAt);
        assert.ok(stopped.cancellation?.requestedAt);
        await until(() => agent.snapshot(), value => !value.busy);
        assert.equal(results.length, 0);
        const acknowledged = await until(() => status(), value => value.status === "failed" && !!value.cancellation?.confirmedAt);
        assert.ok(!JSON.stringify([stopped, acknowledged]).includes(secret));
      } else {
        assert.equal(results.length, 1);
        assert.match(results[0]!, /源宿主授权缺失|范围已撤销|有效只读权限/);
      }
      assert.ok(results.every(value => !value.includes(secret)), "revoked source never exposes file content to model");
    } else {
      assert.equal(final.status, "done"); assert.equal(results.length, 1); assert.ok(results[0]!.includes(secret));
      await until(status, value => value.resultDelivered === true);
      await assert.rejects(agent.approve(job.id), /没有可批准/);
      assert.equal(server.calls.filter(call => call.includes(job.id) && call.includes("desktop checked")).length, 1);
      assert.equal(results.length, 1);
    }
    assert.ok(sockets > 0); assert.ok(proofRequests > 0);
  } finally {
    release(); await agent.close();
  }
});
