import { ConversationSync } from "./ConversationSync.js";
import { AgentRuns } from "./AgentRuns.js";
import { AgentContext } from "./AgentContext.js";
import { useState } from "react";
import { PeerJobs } from "./PeerJobs.js";
import { Icon } from "../ui/Icon.js";
import { ExternalAgentSettings } from "./ExternalAgentSettings.js";
import { AgentPicker, agentNames } from "./AgentPicker.js";
import { PermissionPicker } from "./PermissionPicker.js";
import type { useDesktopConversation } from "./useDesktopConversation.js";

type LocalConversation = ReturnType<typeof useDesktopConversation>;

export function DesktopAgentControls({ local }: { local: LocalConversation }) {
  const [settingsOpen, setSettingsOpen] = useState(false);
  const { bridge, snapshot, pending, action, warning } = local;
  if (!bridge) return null;
  const kind = snapshot?.agent ?? "pi";
  return <>
    {warning && <span className="desktop-agent-warning" role="alert" aria-label={warning} title={warning} tabIndex={0}><Icon name="circle-alert" /></span>}
    <AgentPicker bridge={bridge} saved={local.refresh} snapshot={snapshot} disabled={!snapshot || snapshot.busy || pending.length > 0} select={kind => action("agent", () => bridge.selectAgent({ kind }))} settings={() => setSettingsOpen(true)} />
    <PermissionPicker snapshot={snapshot} bridge={bridge} disabled={!snapshot || snapshot.busy || pending.length > 0} select={config => action("permission", () => bridge.selectAgent({ kind, config }))} selectPi={piAccess => action("permission", () => bridge.selectAgent({ kind: "pi", piAccess }))} />
    {(kind === "acp" || kind === "omp") && <button className="icon-button" type="button" aria-label="Agent 设置" aria-expanded={settingsOpen} onClick={() => setSettingsOpen(value => !value)}><Icon name="settings" /></button>}
    {settingsOpen && snapshot && <div className="local-agent-settings" role="dialog" aria-label="本机 Agent 设置"><header><strong>{agentNames[kind]}</strong><button type="button" className="icon-button" aria-label="关闭 Agent 设置" onClick={() => setSettingsOpen(false)}><Icon name="x" /></button></header>
      {(kind === "acp" || kind === "omp") && <ExternalAgentSettings key={kind} snapshot={snapshot} bridge={bridge} busy={snapshot.busy || pending.length > 0} saved={local.refresh} />}
      <div className="local-agent-settings-details">
        <AgentRuns snapshot={snapshot} openFile={bridge.openFile ? path => bridge.openFile!({ path }) : undefined} disabled={pending.length > 0 || !!local.pollError} review={bridge.reviewRun ? async input => { if (!await action("run-review", () => bridge.reviewRun!(input))) throw new Error("Review was not saved; refresh before trying again"); } : undefined} />
        <AgentContext snapshot={snapshot} directoryControls={!!bridge.chooseKnowledgeDirectory && !!bridge.clearKnowledgeDirectory}>
          {bridge.chooseKnowledgeDirectory && bridge.clearKnowledgeDirectory && <div className="desktop-knowledge-directory">
            <dl className="related-task-fields"><div><dt>资料目录</dt><dd>{snapshot.knowledgeDirectory ?? "未开启"}{snapshot.agent && snapshot.agent !== "pi" ? "（仅 Pi 支持检索）" : ""}</dd></div></dl>
            <button className="text-button" type="button" disabled={pending.length > 0 || !!local.pollError} onClick={() => void action("knowledge-directory", () => bridge.chooseKnowledgeDirectory!())}>{snapshot.knowledgeDirectory ? "更换资料目录" : "选择资料目录"}</button>
            {snapshot.knowledgeDirectory && <button className="text-button" type="button" disabled={pending.length > 0 || !!local.pollError} onClick={() => void action("knowledge-directory", () => bridge.clearKnowledgeDirectory!())}>清除资料目录</button>}
          </div>}
          {snapshot.conversationSync && bridge.setConversationSync && <ConversationSync key={snapshot.conversationSync.sessionId} sync={snapshot.conversationSync} generate={bridge.generateSummaryDraft} cancel={bridge.cancelSummaryDraft} disabled={pending.length > 0 || !!local.pollError} save={async input => {
            if (!await action("conversation-sync", () => bridge.setConversationSync!(input))) throw new Error("Sync preference was not saved. Check the current conversation and try again.");
          }} />}
        </AgentContext>
        <PeerJobs local={local} view="history" />
      </div>
    </div>}
  </>;
}

export function DesktopAgent({ local }: { local: LocalConversation }) {
  if (!local.bridge) return null;
  return <PeerJobs local={local} view="active" />;
}
