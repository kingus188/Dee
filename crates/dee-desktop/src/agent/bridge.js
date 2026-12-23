(() => {
  const trusted = () => window === window.top && location.href.split("#")[0] === "__ROOT__";
  if (!trusted()) return;
  const pending = new Map();
  const post = window.webkit.messageHandlers.ipc.postMessage.bind(window.webkit.messageHandlers.ipc);
  function call(method, input = "") {
    return new Promise((resolve, reject) => {
      if (!trusted()) throw Error("本机窗口已切换");
      const id = crypto.randomUUID();
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(Error("本机操作未确认，请核对状态"));
      }, method === "peerDraft" ? 190000 : ["chooseWorkspace", "peerShare", "peerSave", "skillsAdd", "skillsImport"].includes(method) ? 140000 : 30000);
      pending.set(id, { resolve, reject, timer });
      post(["__NONCE__", id, method, input].join("\n"));
    });
  }
  Object.defineProperty(window, "__deeReply", { value(id, ok, body) {
    const request = pending.get(id);
    if (!request || !trusted()) return;
    clearTimeout(request.timer);
    pending.delete(id);
    if (ok) request.resolve(body);
    else request.reject(Error(new URLSearchParams(body).get("error")));
  } });
  const peerAction = method => id => call(method, id + "\n" + approvals.get(id));
  const approvals = new Map();
  const skill = method => async input => JSON.parse(await call(method, input));
  Object.defineProperty(window, "localSkills", { value: Object.freeze({
    version: 1, list: skill("skillsList"), read: skill("skillsRead"),
    reveal: id => call("skillsReveal", id), addDirectory: skill("skillsAdd"),
    removeDirectory: skill("skillsRemove"), importSkill: skill("skillsImport"),
  }) });
  Object.defineProperty(window, "desktopAgent", { value: Object.freeze({
    platform: "darwin",
    async snapshot() {
      const local = JSON.parse(await call("snapshot"));
      const progress = local.external?.progress;
      if (progress) for (const key of ["startedAt", "lastEventAt"]) {
        if (progress[key] !== undefined) progress[key] = new Date(progress[key]).toISOString();
      }
      for (const run of local.runs || []) for (const review of run.reviews || []) {
        review.reviewedAt = new Date(review.reviewedAt).toISOString();
      }
      const peer = JSON.parse(await call("peerSnapshot"));
      for (const job of peer.jobs || []) {
        if (job.approvalDigest && !approvals.has(job.id)) approvals.set(job.id, job.approvalDigest);
      }
      return {
        nodeId: "desktop-local", jobs: [], serverConnected: false, collaboration: "offline", peerAgent: "codex",
        ...peer, ...local, error: local.error || peer.error,
      };
    },
    agentModels: async () => JSON.parse(await call("models")),
    agentPermissions: async () => JSON.parse(await call("permissions")),
    async selectAgent(input) { await call("selectAgent", JSON.stringify(input)); },
    async answerApproval(input) { await call("answerApproval", JSON.stringify(input)); },
    async reviewRun(input) { await call("reviewRun", JSON.stringify(input)); },
    async openFile(input) { await call("openFile", JSON.stringify(input)); },
    async send({ id, text }) {
      if (typeof id !== "string" || /[\r\n\0]/.test(id) || typeof text !== "string" || text.includes("\0")) throw Error("本机消息格式错误");
      await call("send", id + "\n" + text);
    },
    async newSession() { await call("newSession"); },
    async abort() { await call("abort"); },
    async chooseWorkspace() { await call("chooseWorkspace"); },
    async setConversationSync(input) { await call("peerSync", JSON.stringify(input)); },
    peerSessions: async (node = "server") => JSON.parse(await call("peerSessions", node)),
    readPeerSession: async input => JSON.parse(await call("peerRead", JSON.stringify(input))),
    sendPeer: async input => JSON.parse(await call("peerSend", JSON.stringify(input))),
    peerStatus: async id => JSON.parse(await call("peerStatus", id)),
    generateSummaryDraft: async input => JSON.parse(await call("peerDraft", JSON.stringify(input))),
    cancelSummaryDraft: async input => call("peerCancelDraft", JSON.stringify(input)),
    async listArtifacts(id) { return JSON.parse(await call("peerFiles", id)); },
    async shareArtifact(id) { await call("peerShare", id); },
    async saveArtifact(id, file) { await call("peerSave", id + "\n" + file); },
    approve: peerAction("peerApprove"), reject: peerAction("peerReject"),
    cancelPeer: peerAction("peerCancel"),
    async openServer(hash = "") {
      if (!trusted() || !/^(?:#(?:today|chat|teams|tasks|activity|memory|skills|notes|reports|schedules|settings))?$/.test(hash)) throw Error("无效的服务器页面");
      location.hash = hash;
    },
    async openConnection() { await window.desktopAgent.openServer("#settings"); },
  }) });
})();
