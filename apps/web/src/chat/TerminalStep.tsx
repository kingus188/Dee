import { memo, type ReactNode } from "react";
import MarkdownIt from "markdown-it";
import hljs from "highlight.js/lib/common";
import type { ExecutionActivity } from "./ExecutionStatus.js";

const fences = new MarkdownIt({ html: false, breaks: false, linkify: false });
const statusText = { pending: "等待执行", running: "执行中", error: "未完成", interrupted: "已停止", ended: "结果未确认", completed: "" };

const Syntax = memo(function Syntax({ source, language }: { source: string; language: string }) {
  if (source.length > 100_000 || !hljs.getLanguage(language)) return <>{source}</>;
  return <span dangerouslySetInnerHTML={{ __html: hljs.highlight(source, { language, ignoreIllegals: true }).value }} />;
});

const Output = memo(function Output({ text }: { text: string }) {
  if (!/^ {0,3}(?:`{3,}|~{3,})/m.test(text)) return <>{text}</>;
  const lines = text.split("\n"), parts: ReactNode[] = [];
  let cursor = 0;
  for (const token of fences.parse(text, {})) {
    if (token.type !== "fence" || !token.map) continue;
    const [start, end] = token.map;
    if (start > cursor) parts.push(lines.slice(cursor, start).join("\n"), "\n");
    parts.push(<Syntax key={start} source={token.content.replace(/\n$/, "")} language={token.info.trim().split(/\s+/)[0] || "text"} />);
    if (end < lines.length) parts.push("\n");
    cursor = end;
  }
  parts.push(lines.slice(cursor).join("\n"));
  return <>{parts}</>;
});

export function TerminalStep({ activity }: { activity: ExecutionActivity }) {
  const { command, ...otherArgs } = activity.args ?? {};
  const shell = typeof command === "string";
  const args = shell ? otherArgs : activity.args;
  const status = statusText[activity.status];
  return <li className="terminal-step" data-status={activity.status}>
    <pre><code><span className="terminal-prompt" aria-hidden="true">{shell ? "$ " : "› "}</span><span aria-label="步骤内容"><Syntax source={shell ? command : activity.title} language="bash" /></span>
      {args && Object.keys(args).length > 0 && <>{"\n"}<span aria-label="调用参数"><Syntax source={JSON.stringify(args)} language="json" /></span></>}
      {activity.detail && <>{"\n"}<span aria-label="执行结果"><Output text={activity.detail} /></span></>}
      {status && <>{"\n"}<span className="terminal-status">{status}</span></>}
    </code></pre>
  </li>;
}
