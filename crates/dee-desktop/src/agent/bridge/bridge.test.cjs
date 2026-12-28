const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const { randomUUID } = require("node:crypto");

const root = "http://127.0.0.1:4123/";
const source = fs.readFileSync(__dirname + "/bridge.js", "utf8").replace("__ROOT__", root);
function frame(href = root, top = true) {
  const calls = [];
  const window = { location: { href } };
  window.top = top ? window : {};
  let timeout;
  window.webkit = { messageHandlers: { ipc: { postMessage(body) {
    const [nonce, id, method, ...rest] = body.split("\n");
    assert.equal(nonce, "__NONCE__");
    calls.push([method, rest.join("\n"), timeout]);
    const result = method === "snapshot" ? { external: { progress: { startedAt: 1000 } } }
      : method === "peerSnapshot" ? { jobs: [{ id: "task", approvalDigest: "digest" }] } : {};
    window.__deeReply(id, true, JSON.stringify(result));
  } } } };
  vm.runInNewContext(source, {window, location:window.location, crypto:{randomUUID},
    URLSearchParams, setTimeout(_, ms) { timeout = ms; }, clearTimeout() {}});
  return { api:window.desktopAgent, calls, location:window.location };
}

test("native bridge accepts only the original local top frame", async () => {
  assert.equal(frame(root,false).api, undefined);
  assert.equal(frame(root+"page").api, undefined);
  const { api, location, calls } = frame(root+"#chat");
  assert(Object.isFrozen(api));
  await assert.rejects(api.send({id:"x\nabort",text:"x"}));
  location.href = "https://example.test";
  await assert.rejects(api.snapshot());
  assert.equal(calls.length, 0);
});

test("bridge sends the correct raw and JSON payloads for provider and peer requests", async () => {
  const { api, calls } = frame();
  const state = await api.snapshot();
  assert.equal(state.external.progress.startedAt,"1970-01-01T00:00:01.000Z");
  await api.approve("task");
  await api.peerSessions();
  await api.readPeerSession({node:"server"});
  await api.sendPeer({task:"line\nbreak"});
  await api.peerStatus("task");
  await api.generateSummaryDraft({sessionId:"s"});
  await api.cancelSummaryDraft({sessionId:"s"});
  await api.selectAgent({kind:"omp"});
  await api.answerApproval({id:"a",allow:false});
  await api.agentModels();
  await api.agentPermissions();
  assert.equal(calls.find(([m])=>m==="peerDraft")[2],190000);
  assert.deepEqual(calls.slice(2).map(([m,v])=>[m,v]),[
    ["peerApprove","task\ndigest"],["peerSessions","server"],["peerRead",'{"node":"server"}'],
    ["peerSend",'{"task":"line\\nbreak"}'],["peerStatus","task"],["peerDraft",'{"sessionId":"s"}'],
    ["peerCancelDraft",'{"sessionId":"s"}'],["selectAgent",'{"kind":"omp"}'],
    ["answerApproval",'{"id":"a","allow":false}'],["models",""],["permissions",""],
  ]);
});
