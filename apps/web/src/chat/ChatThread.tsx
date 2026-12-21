import { Fragment, memo, useState } from "react";
import type { ReactNode } from "react";
import type { ConversationView, ViewEntry } from "@assistant/contracts";
import { MarkdownContent } from "./MarkdownContent.js";
import { extractLiveInfo } from "./live.js";
import { chatTurns } from "./turns.js";
import { describeModelError } from "./model-errors.js";
import type { ChatTurn } from "./turns.js";
import { activityLabel, toolActivities } from "./activities.js";
import { ExecutionFlow } from "./ExecutionFlow.js";
import type { TurnExecution } from "./ExecutionStatus.js";
import { formatFileSize } from "../ui/format.js";
import { showToast } from "../ui/toast.js";
import { Icon } from "../ui/Icon.js";
import { TeamsMedia } from "./TeamsMedia.js";
import { TeamsRecords, teamsRecords, type ChatRecord } from "./TeamsRecords.js";
import { chatTimestamp } from "./timestamps.js";
import type { PendingMessage } from "./useMessageDelivery.js";
import type { OpenLocalFile } from "./local-files.js";

function MessageTime({ timestamp }: { timestamp?: number }) {
  const value = chatTimestamp(timestamp);
  return value && <time className="message-time" dateTime={value.iso} title={`${value.fullDate} ${value.time}`}>{value.time}</time>;
}

function AssistantIdentity({ timestamp }: { timestamp?: number }) {
  return <div className="assistant-identity"><span className="assistant-avatar" aria-hidden="true"><Icon name="message-circle-more" /></span><strong>Dee</strong><MessageTime timestamp={timestamp} /></div>;
}

export function ResponseCard({ text, streaming = false, timestamp, openFile }: { text: string; streaming?: boolean; timestamp?: number; openFile?: OpenLocalFile }) {
  const [copied, setCopied] = useState(false);
  async function copy() {
    try { await navigator.clipboard.writeText(text); setCopied(true); }
    catch { showToast("暂时无法复制，请手动选择文字。", "error"); }
  }
  return <div className="assistant-wrapper response-card" data-response-card-variant="response">
    <AssistantIdentity timestamp={streaming ? undefined : timestamp} />
    <div className="assistant-bubble md"><MarkdownContent text={text} streaming={streaming} openFile={openFile} /></div>
    {streaming ? <span className="cursor-blink" aria-label="正在回复" /> : text && <button type="button" className="response-copy" onClick={() => void copy()} aria-label="复制回复"><Icon name="copy" />{copied ? "已复制" : "复制"}</button>}
  </div>;
}

function UserMessageBubble({ entry, status }: { entry: ViewEntry; status?: string }) {
  if (!entry.text && !entry.attachments?.length) return null;
  if (/^\[(定时提醒|计划任务|后台任务结果)\]/.test(entry.text)) return <div className="message-row reminder-system-row"><div className="reminder-system-card">{entry.text.replace(/^\[(定时提醒|计划任务|后台任务结果)\]\s*/, "")}</div></div>;
  return <div className="message-row user-row">
    {!!entry.attachments?.length && <div className="user-attachments-grid">{entry.attachments.map((file, index) => file.kind === "image" && file.url ?
      <a key={index} href={file.url} target="_blank" rel="noopener noreferrer" className="msg-image-link"><img className="msg-image-thumb" src={file.url} alt={file.name} loading="lazy" /></a> :
      <div key={index} className="msg-file-card"><Icon name="file-text" /><span>{file.name}<small>{formatFileSize(file.size)}</small></span></div>)}</div>}
    {entry.text && <div className="user-bubble"><div className="user-text-body">{entry.text}</div></div>}
    <MessageTime timestamp={entry.timestamp} />
    {status && <span className="message-delivery-status" role="status">{status}</span>}
  </div>;
}

type ChatActions = { onRetry?: (text: string) => void; onSettings?: () => void; onQuote?: (record: ChatRecord) => void; openFile?: OpenLocalFile };

type ExecutionProps = { execution?: TurnExecution; executionRequests?: ReactNode };

function TurnCard({ turn, live, busy, execution, executionRequests, openFile, onRetry, onSettings, onQuote }: { turn: ChatTurn; live?: ConversationView["live"]; busy: boolean } & ChatActions & ExecutionProps) {
  const info = extractLiveInfo(live);
  const activities = toolActivities(turn.entries, info?.runningTools ?? [], busy);
  const forwarded = turn.user.teams;
  const records = teamsRecords([...activities, ...(forwarded ? [{ id: `forward-${turn.user.id}`, name: "teams_messages", status: "completed" as const, text: `<teams-records>${JSON.stringify(forwarded.records)}</teams-records>` }] : [])]);
  const responses = turn.entries.filter(entry => entry.kind === "assistant" && entry.text && !entry.error);
  const errorIndex = turn.entries.findLastIndex(entry => !!entry.error);
  const failed = errorIndex < 0 ? undefined : turn.entries[errorIndex];
  const recovered = turn.entries.slice(errorIndex + 1).some(entry => entry.kind === "assistant" && entry.text && !entry.error);
  const failure = !busy && !info?.text && !recovered ? failed : undefined;
  const previousErrors = turn.entries.filter(entry => entry.error && entry !== failure);
  const notice = failure?.error ? describeModelError(failure.error) : undefined;
  const flowActivities = execution?.activities ?? activities.map(activity => ({ id: activity.id, title: activityLabel(activity.name), status: activity.status, detail: activity.text, args: activity.args }));
  const status = execution?.status ?? (busy ? "running" : failure ? "error" : "completed");
  const flowDetails = previousErrors.length > 0 || info?.thinking ? <>
    {previousErrors.map(entry => <details className="model-error-details" key={entry.id}><summary>{describeModelError(entry.error!).title}</summary><pre>{entry.error}</pre></details>)}
    {info?.thinking && <pre className="turn-thinking">{info.thinking}</pre>}
  </> : undefined;
  const activityDetails = (busy || flowActivities.length > 0 || flowDetails || execution) && <ExecutionFlow key="execution" activities={flowActivities} status={status} streaming={!!info?.text}>{flowDetails}</ExecutionFlow>;
  const responseCards = [
    ...responses.map((entry, key) => ({ key, text: entry.text, timestamp: entry.timestamp, streaming: false })),
    ...(info?.text ? [{ key: responses.length, text: info.text, timestamp: undefined, streaming: true }] : []),
  ].map(response => <div className="message-row assistant-row" key={response.key}><ResponseCard text={response.text} streaming={response.streaming} timestamp={response.timestamp} openFile={openFile} /></div>);
  // Keep keyed response and disclosure nodes mounted when a live turn completes.
  const content = [...responseCards.slice(0, -1), ...(busy || records.length ? [responseCards.at(-1), activityDetails] : [activityDetails, responseCards.at(-1)])];
  return <section className="chat-turn" data-turn-id={turn.id}>
    {!forwarded && <UserMessageBubble entry={turn.user} />}
    <div className="assistant-turn">
      {forwarded && !forwarded.records.length && <div className="reminder-system-card">Teams 原消息已不可用</div>}
      {records.length ? <TeamsRecords records={records} onQuote={onQuote} /> : <TeamsMedia activities={activities} />}
      {notice && failure && <div className="error-system-card model-error-notice" role="alert">
        <Icon name="circle-alert" />
        <div className="model-error-content"><p className="model-error-title">{notice.title}</p><p className="model-error-description">{notice.description}</p>
          <div className="model-error-actions">
            {!forwarded && !notice.settings && onRetry && turn.user.text && <button type="button" className="text-button" onClick={() => onRetry(turn.user.text)}><Icon name="rotate-ccw" />编辑后重试</button>}
            {notice.settings && onSettings && <button type="button" className="text-button" onClick={onSettings}><Icon name="settings" />查看服务器模型</button>}
          </div>
          <details className="model-error-details"><summary>查看错误详情</summary><pre>{failure.error}</pre></details>
        </div>
      </div>}
      {!responseCards.length && (busy || execution) && <span className="execution-identity">Dee</span>}
      {content}
      {executionRequests}
    </div>
  </section>;
}

export const ChatThread = memo(function ChatThread({ view, pendingMessages = [], execution, executionRequests, openFile, onRetry, onSettings, onQuote }: { view: ConversationView | null; pendingMessages?: PendingMessage[] } & ChatActions & ExecutionProps) {
  const turns = chatTurns(view?.entries ?? []);
  const busy = !!view?.busy || !!view?.inbox || !!Object.keys(view?.live ?? {}).length;
  if (!turns.length && !pendingMessages.length) return busy || execution ? <div className="assistant-turn"><span className="execution-identity">Dee</span><ExecutionFlow activities={execution?.activities ?? []} status={execution?.status ?? "running"} />{executionRequests}</div> : <div className="chat-welcome"><Icon name="message-circle-more" /><h1>有什么想交给我？</h1><p>我可以帮你思考、整理、规划和执行日常事务。</p></div>;
  let previousDay: string | undefined;
  return <>{turns.map((turn, index) => {
    const timestamp = chatTimestamp(turn.user.timestamp ?? turn.entries.find(entry => entry.timestamp !== undefined)?.timestamp);
    const showDay = timestamp && timestamp.day !== previousDay;
    if (timestamp) previousDay = timestamp.day;
    return <Fragment key={turn.id}>
      {showDay && <div className="chat-day-separator"><time dateTime={timestamp.day} title={timestamp.fullDate}>{timestamp.dayLabel}</time></div>}
      <TurnCard turn={turn} live={index === turns.length - 1 ? view?.live : undefined} busy={index === turns.length - 1 && busy} execution={execution?.turnId === turn.id ? execution : undefined} executionRequests={execution?.turnId === turn.id ? executionRequests : undefined} openFile={openFile} onRetry={index === turns.length - 1 ? onRetry : undefined} onSettings={onSettings} onQuote={onQuote} />
    </Fragment>;
  })}
    {pendingMessages.map(message => <section className="chat-turn" key={message.requestId}><UserMessageBubble entry={{ id: -1, kind: "user", text: message.text, attachments: message.attachments }} status={{ sending: "正在发送…", waiting: "已发送，等待处理", unconfirmed: "发送未确认，可在输入框重试", stopped: "已停止处理" }[message.status]} /></section>)}
  </>;
});
