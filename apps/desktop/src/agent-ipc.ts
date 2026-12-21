import { execFile } from "node:child_process";
import { promisify } from "node:util";
import type { BrowserWindow, IpcMain, IpcMainInvokeEvent } from "electron";
import { dialog, shell } from "electron";
import { openAgentSettings, validateAgentSelection } from "./agent-settings.js";
import { readAgentModels } from "./agents/models.js";
import { loadPiModels } from "./pi-models.js";
import { readAgentPermissions } from "./agents/permissions.js";
import { openDesktopAgent } from "./local-agent.js";
import type { AgentRequest } from "./local-agent.js";
import { isAppUrl, validateServerRoute } from "./policy.js";
import { openResultFile } from "./open-result-file.js";

export async function registerDesktopAgent(options: { ipc: IpcMain; directory: string; getWindow(): BrowserWindow | undefined; getOrigin(): string; localUrl: string; request: AgentRequest; serverId?: () => string; searchPath?: string; env?: NodeJS.ProcessEnv; openServer(hash?: string): Promise<void>; openConnection(): void }) {
  const settings = openAgentSettings(options.directory);
  const agent = await openDesktopAgent({ directory: options.directory, settings, request: options.request, serverId: options.serverId, searchPath: options.searchPath, env: options.env, confirm: async (tool, args) => {
    const window = options.getWindow();
    if (!window || window.isDestroyed()) return false;
    const response = await dialog.showMessageBox(window, { type: "question", title: "允许本机操作", message: `小 D 请求执行 ${tool}`, detail: JSON.stringify(args, null, 2).slice(0, 10000), buttons: ["拒绝", "允许本次"], defaultId: 0, cancelId: 0, noLink: true });
    return response.response === 1;
  } });
  const pending = new Set<Promise<unknown>>();
  let closing: Promise<void> | undefined;
  function trusted(event: IpcMainInvokeEvent) {
    const window = options.getWindow();
    if (!window || window.isDestroyed() || event.sender !== window.webContents || event.senderFrame !== window.webContents.mainFrame) throw new Error("Untrusted local Agent window");
    const url = event.senderFrame.url.split("#")[0] ?? "";
    if (url !== options.localUrl && !isAppUrl(url, options.getOrigin())) throw new Error("Untrusted local Agent window");
  }
  let knowledgeSelection = 0;
  const handlers: Record<string, (input: never) => unknown> = {
    permissions: () => { const current = settings.get(); if (current.agent !== "codex" && current.agent !== "claude") return []; return readAgentPermissions(current.agent, current.agents[current.agent], options.searchPath, options.env); },
    models: async () => {
      const current = settings.get();
      if (!current.workspace) throw new Error("请选择工作目录");
      if (current.agent === "pi") {
        const { getSupportedThinkingLevels } = await import("@earendil-works/pi-ai");
        const catalog = await loadPiModels({ cwd: current.workspace, searchPath: options.searchPath, env: options.env, piModel: current.piModel });
        return (await catalog.models.getAvailable()).map(model => ({ id: JSON.stringify([model.provider, model.id]), name: `${model.name || model.id} · ${model.provider}`, efforts: getSupportedThinkingLevels(model) }));
      }
      return readAgentModels(current.agent, current.agents[current.agent], current.workspace, options.searchPath, options.env);
    },
    "generate-summary-draft": input => agent.generateSummaryDraft(input),
    "cancel-summary-draft": input => agent.cancelSummaryDraft(input),
    "review-run": input => agent.reviewRun(input),
    "set-conversation-sync": input => agent.setConversationSync(input),
    snapshot: () => agent.snapshot(), "select-agent": async input => {
      const selection = validateAgentSelection(input);
      if (selection.kind === "pi" && selection.piEffort) {
        const { getSupportedThinkingLevels } = await import("@earendil-works/pi-ai");
        const catalog = await loadPiModels({ cwd: settings.get().workspace ?? options.directory, searchPath: options.searchPath, env: options.env, piModel: selection.piModel ?? settings.get().piModel });
        const model = catalog.models.getModel(catalog.agentModel.provider, catalog.agentModel.modelId);
        if (!model || !getSupportedThinkingLevels(model).includes(selection.piEffort)) throw new Error("该模型不支持所选思考强度");
      }
      const keys = ["permissionMode", "sandbox", "approvalPolicy"] as const;
      if (selection.config && keys.some(key => selection.config?.[key] !== undefined)) {
        const parameters = await readAgentPermissions(selection.kind, selection.config, options.searchPath, options.env);
        for (const key of keys) if (selection.config[key] !== undefined && !parameters.find(item => item.parameter === key)?.values.includes(selection.config[key]!)) throw new Error("Agent 不支持该权限参数");
      }
      return agent.selectAgent(selection);
    }, "new-session": () => agent.newSession(), "answer-approval": input => agent.answerApproval(input), send: input => agent.send(input), approve: input => agent.approve(input), reject: input => agent.reject(input), abort: () => agent.abort(),
    "open-file": async input => openResultFile(input, (await agent.snapshot()).workspace, async (path, directory) => {
      // Ask Finder to browse directories, including macOS packages.
      if (directory && process.platform === "darwin") {
        await promisify(execFile)("/usr/bin/open", ["-b", "com.apple.finder", path]);
        return "";
      }
      return shell.openPath(path);
    }),
    "peer-sessions": input => agent.sessions(input), "read-peer-session": input => agent.readSession(input), "send-peer": input => agent.sendPeer(input), "peer-status": input => agent.peerStatus(input), "cancel-peer": input => agent.cancelPeer(input),
    "list-artifacts": async (id: string) => {
      const origin = options.getOrigin();
      const items = await agent.artifacts(id);
      if (origin !== options.getOrigin()) throw new Error("Server changed; reload result files");
      return items.map(item => ({ ...item, downloadUrl: new URL(`/api/peers/tasks/${item.taskId}/artifacts/${item.id}?deviceId=${item.deviceId}&download=1`, origin).href }));
    },
    "share-artifact": async (id: string) => {
      const window = options.getWindow(); if (!window) throw new Error("Desktop window closed");
      const selected = await dialog.showOpenDialog(window, { title: "Share result file to paired server (up to 1 MiB)", properties: ["openFile"] });
      if (selected.canceled || !selected.filePaths[0]) return;
      await agent.shareArtifact(id, selected.filePaths[0]);
    },
    "choose-knowledge-directory": async () => {
      const selection = ++knowledgeSelection;
      const window = options.getWindow(); if (!window || window.isDestroyed()) throw new Error("桌面窗口已关闭");
      const selected = await dialog.showOpenDialog(window, { title: "选择只读资料目录", properties: ["openDirectory"] });
      if (selected.canceled || !selected.filePaths[0] || window.isDestroyed() || options.getWindow() !== window || closing || selection !== knowledgeSelection) return;
      const confirmation = await dialog.showMessageBox(window, { type: "question", title: "允许检索资料目录", message: selected.filePaths[0], detail: "仅 Pi 支持此检索能力，不会为其他原生 Agent 配置目录。仅按请求检索 Markdown 和文本文件。读取的片段会进入当前模型的会话；使用云模型时可能发送至模型提供商。不会自动扫描或上传整个目录，也不会自动保存为记忆。清除目录可停止后续读取，但不会撤回已进入会话的内容。", buttons: ["取消", "允许只读检索"], defaultId: 0, cancelId: 0, noLink: true });
      if (confirmation.response === 1 && !window.isDestroyed() && options.getWindow() === window && !closing && selection === knowledgeSelection) await agent.chooseKnowledgeDirectory(selected.filePaths[0]);
    },
    "clear-knowledge-directory": () => { knowledgeSelection++; return agent.chooseKnowledgeDirectory(null); },
    "choose-workspace": async () => {
      const window = options.getWindow(); if (!window) throw new Error("桌面窗口已关闭");
      const selected = await dialog.showOpenDialog(window, { title: "选择小 D 的工作目录", properties: ["openDirectory"] });
      if (!selected.canceled && selected.filePaths[0]) await agent.chooseWorkspace(selected.filePaths[0]);
    },
    "open-server": input => options.openServer(validateServerRoute(input)), "open-connection": () => options.openConnection(),
  };
  for (const [name, handler] of Object.entries(handlers)) options.ipc.handle(`desktop:agent:${name}`, async (event, input) => {
    trusted(event);
    if (closing) throw new Error("本机 Agent 正在退出");
    const call = Promise.resolve().then(() => handler(input as never));
    pending.add(call);
    try { return await call; }
    catch (cause) {
      const message = cause instanceof Error ? cause.message : "本机操作失败";
      throw new Error(message);
    }
    finally { pending.delete(call); }
  });
  return { ...agent, close() {
    return closing ??= (async () => {
      await Promise.allSettled([...pending]);
      await agent.close();
    })();
  } };
}
