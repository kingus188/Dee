import { peerServer } from "./peer-server.js";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm, mkdir, writeFile, chmod } from "node:fs/promises";
import { writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import { fauxAssistantMessage } from "@earendil-works/pi-ai/providers/faux";
import { createModelCatalog } from "@assistant/runtime";
import { openDesktopAgent, type AgentRequest } from "../dist/local-agent.js";
import { openAgentSettings } from "../dist/agent-settings.js";
import { createAgentRequest, PeerConnectionError } from "../dist/peer-connection.js";
import { openCodex } from "../dist/agents/codex.js";

async function until<T>(read: () => Promise<T>, ready: (value: T) => boolean): Promise<T> {
  const deadline = Date.now() + 12000;
  do { const value = await read(); if (ready(value)) return value; await new Promise(resolve => setTimeout(resolve, 10)); } while (Date.now() < deadline);
  throw new Error("peer integration timed out");
}
test("authenticated WS returns unsupported native failures, preserves busy sources and retries unknown admission once", async () => {
  const directory = await mkdtemp(join(tmpdir(), "dee-peer-e2e-"));
  let nativeCalls = 0, release: (() => void) | undefined;
  const model = { api: "faux", apiKey: "", baseUrl: "", model: "", contextWindow: 128000, maxTokens: 8192 };
  const server = await peerServer(directory);
  const { origin, token } = server;
  const desktop = join(directory, "desktop");
  await mkdir(desktop);
  const executable = join(desktop, "codex-fixture.mjs");
  await writeFile(executable, `#!${process.execPath}
import {createInterface} from 'node:readline';
import {readFileSync,writeFileSync,existsSync} from 'node:fs';
const stateFile=${JSON.stringify(join(desktop, "native-sessions.json"))};
const releaseFile=${JSON.stringify(join(desktop, "release"))};
let thread,turn=0,text='';
const send=m=>process.stdout.write(JSON.stringify(m)+'\\n');
const done=()=>{send({method:'item/completed',params:{threadId:thread,turnId:'turn-'+turn,item:{id:'reply',type:'agentMessage',text:'native answer:'+text}}});send({method:'turn/completed',params:{threadId:thread,turn:{id:'turn-'+turn,status:'completed'}}});};
createInterface({input:process.stdin}).on('line',line=>{
 const m=JSON.parse(line);
 if(m.method==='initialize')send({id:m.id,result:{}});
 if(m.method==='thread/start'||m.method==='thread/resume'){
  if(m.params.sandbox!=='workspace-write'||m.params.approvalPolicy!=='untrusted'||!m.params.config?.mcp_servers?.dee_peers)throw Error('native permission/tool config missing');
  const sessions=existsSync(stateFile)?JSON.parse(readFileSync(stateFile,'utf8')):{};
  thread=m.params.threadId||'native-'+(Object.keys(sessions).length+1);sessions[thread]??=[];writeFileSync(stateFile,JSON.stringify(sessions));
  send({id:m.id,result:{thread:{id:thread}}});
 }
 if(m.method==='turn/start'){
  turn++;text=m.params.input[0].text;
  const sessions=JSON.parse(readFileSync(stateFile,'utf8'));
  if(text==='peer work'&&!sessions[thread].includes('target original context'))throw Error('resumed wrong native thread');
  if(text.startsWith('协作任务 ')&&!sessions[thread].includes('source original context'))throw Error('continued wrong source native thread');
  sessions[thread].push(text);writeFileSync(stateFile,JSON.stringify(sessions));
  send({id:m.id,result:{turn:{id:'turn-'+turn}}});
  if(text==='hold'){const timer=setInterval(()=>{if(existsSync(releaseFile)){clearInterval(timer);done();}},5);}
  else if(text==='peer work')send({id:'permission',method:'item/commandExecution/requestApproval',params:{threadId:thread,turnId:'turn-'+turn,command:'fixture only'}});
  else done();
 }
 if(m.id==='permission'){if(m.result?.decision!=='decline')throw Error('native permission bypassed');done();}
});`);
  await chmod(executable, 0o700);
  const settings = openAgentSettings(desktop); settings.selectAgent({ kind: "codex", config: { executable, args: [], permission: "default" } });
  let connectedSocket: WebSocket | undefined;
  const transport = createAgentRequest({ origin: () => origin, serverId: () => origin, username: () => undefined, password: () => undefined, token: () => token, fetch, socket: url => (connectedSocket = new WebSocket(url)) });
  let dropAdmissionResponse = false, dropped = 0;
  const request: AgentRequest = Object.assign(async (path: string, body?: unknown, serverId?: string) => {
    const response = await transport(path, body, serverId);
    if (dropAdmissionResponse && path === "/api/peers/messages") { dropAdmissionResponse = false; dropped++; throw new PeerConnectionError(503); }
    return response;
  }, { onChange: transport.onChange });
  const options = { directory: desktop, settings, request, serverId: () => origin, confirm: async () => false,
    loadModels: async () => ({ ...await createModelCatalog(model, fauxAssistantMessage("local Pi")), model: { ...model, hasApiKey: false } }),
    driverFactory: async (_kind: "codex" | "claude" | "acp" | "omp", config: import("../dist/agents/types.js").DriverOptions) => {
      const driver = await openCodex(config);
      return { abort: driver.abort, close: driver.close, send: async (text: string, id: string) => {
        nativeCalls++;
        if (text === "hold") release = () => { writeFileSync(join(desktop, "release"), "release"); };
        await driver.send(text, id);
      } };
    } };
  let agent = await openDesktopAgent(options);
  try {
    const cid = await server.submit("server original context");
    const device = settings.get().nodeId;
    await agent.send({ id: randomUUID(), text: "target original context" }); await until(() => agent.snapshot(), value => !value.busy);
    const target = (await agent.sessions()).find(item => item.agent === "codex")!;
    const privateCatalog = await request(`/api/peers/sessions?nodeId=${settings.get().nodeId}`) as { items: Array<{ sessionId: string }> };
    assert.ok(!privateCatalog.items.some(item => item.sessionId === target.sessionId), "new local history is private until opt-in");
    await agent.setConversationSync({ sessionId: target.sessionId, mode: "full" });
    await agent.newSession();
    await agent.send({ id: randomUUID(), text: "source original context" }); await until(() => agent.snapshot(), value => !value.busy);
    const source = (await agent.sessions()).filter(item => item.agent === "codex").at(-1)!;
    assert.notEqual(source.sessionId, target.sessionId);
    await agent.send({ id: randomUUID(), text: "hold" }); await until(async () => release, Boolean);
    const input = { id: randomUUID(), source: "server", sourceSession: { agent: "pi", sessionId: `pi-${cid}` }, target: settings.get().nodeId, targetSession: target, task: "peer work" };
    // New requests cannot impersonate the server. A persisted older job with a
    // native target must still fail closed when the desktop reconnects.
    await assert.rejects(request("/api/peers/messages", input), PeerConnectionError);
    const db = new DatabaseSync(join(server.dir, "dee.sqlite"));
    try {
      const now = new Date().toISOString();
      const legacy = { ...input, status: "queued", createdAt: now, updatedAt: now };
      const entry = db.prepare("SELECT id FROM entries WHERE conversation_id=? AND kind='user'").get(cid)!;
      db.prepare("INSERT INTO peer_jobs(id,device,payload,job,owner,origin,expires) VALUES(?,?,?,?,?,?,?)")
        .run(input.id, device, JSON.stringify(input), JSON.stringify(legacy), cid, entry.id!, Date.now() + 60000);
    } finally { db.close(); }
    connectedSocket!.close();
    await until(() => agent.snapshot(), value => value.jobs.some(job => job.id === input.id));
    assert.equal(nativeCalls, 3, "remote admission did not auto-approve desktop execution");
    await agent.approve(input.id);
    assert.equal((await agent.peerStatus(input.id)).status, "queued", "busy native process retains approved queue intent");
    await agent.close(); agent = await openDesktopAgent(options);
    await until(() => server.get(device, input.id), value => value?.status === "failed");
    assert.match((await server.get(device, input.id))!.result!, /源宿主授权缺失/);
    assert.equal(nativeCalls, 3, "unsupported native peer never starts a target turn");
    assert.ok(!(await agent.snapshot()).messages.some(message => message.text === "peer work"), "background failure never replaces selected source");
    await until(() => server.get(device, input.id), job => job.resultDelivered === true);
    assert.equal(server.calls.filter(call => call.includes(input.id)).length, 1);
    dropAdmissionResponse = true;
    const outbound = { id: randomUUID(), source: settings.get().nodeId, sourceSession: source, target: "server", targetSession: { agent: "pi" as const, sessionId: `pi-${cid}` }, task: "continue server context" };
    await agent.sendPeer(outbound);
    const result = await until(() => agent.peerStatus(outbound.id), value => value.status === "done");
    assert.equal(result.result, "server relay result"); assert.equal(dropped, 1); assert.equal(server.calls.length, 3);
    assert.ok(server.calls.every(call => call.includes("server original context")));
    await until(() => agent.snapshot(), value => !value.busy);
    assert.equal(nativeCalls, 4, "completion starts exactly one source native turn, with no unsupported target turn");
    const sourceRead = await agent.readSession({ node: settings.get().nodeId, session: source });
    assert.equal(sourceRead.messages.filter(message => message.id === `peer-result:${outbound.id}`).length, 1);
    const nativeBefore = nativeCalls;
    await agent.sendPeer(outbound); await request("/api/peers/messages", outbound);
    await agent.close(); agent = await openDesktopAgent(options);
    assert.equal((await agent.peerStatus(outbound.id)).status, "done");
    assert.equal(nativeCalls, nativeBefore); assert.equal(server.calls.length, 3);
    assert.equal((await server.list(device)).length, 2, "bidirectional receipts do not recursively create new jobs");
    const catalogResponse = await request(`/api/peers/sessions?nodeId=${settings.get().nodeId}`) as { items: Array<{ sessionId: string }> };
    assert.ok(catalogResponse.items.some(item => item.sessionId === target.sessionId));
    await assert.rejects(request("/api/peers/messages", { ...outbound, task: "changed" }));
    assert.equal((await server.list(device)).filter(job => job.id === outbound.id).length, 1);
    const cancelled = await server.issue(device, "never execute this cancelled fixture");
    await until(() => agent.snapshot(), value => value.jobs.some(job => job.id === cancelled.id));
    await agent.close();
    const pendingStop = await server.cancel(device, cancelled.id);
    assert.ok(pendingStop.cancellation?.requestedAt);
    assert.equal(pendingStop.cancellation?.confirmedAt, undefined, "server cannot confirm an offline desktop stop");
    assert.equal(pendingStop.status, "queued");
    connectedSocket!.close(); // Exercise a real client disconnect without shutting down the server.
    agent = await openDesktopAgent(options);
    const confirmedStop = await until(() => server.get(device, cancelled.id), value => Boolean(value?.cancellation?.confirmedAt));
    assert.equal(confirmedStop!.status, "failed");
    assert.equal(nativeCalls, nativeBefore, "reconnection and cancellation never start an unapproved task");
    assert.equal(server.calls.filter(call => call.includes(outbound.id)).length, 1, "reconnection does not replay completed execution");
    assert.equal((await server.list(device)).filter(job => job.id === cancelled.id).length, 1);

  } finally {
    release?.();
    await agent.close();
    transport.close();
    await server.close();
    await rm(directory, { recursive: true, force: true });
  }
});
