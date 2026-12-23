import type { ReactNode } from "react";
import { lazy, Suspense } from "react";
import { StatusIcon, type ExecutionActivity, type ExecutionStatus } from "./ExecutionStatus.js";

// Ant Design's interactive layer requires browser APIs and eagerly loads react-dom/client.
// Keep it behind the client render boundary; SSR retains the real execution summary.
const ExecutionSteps = lazy(() => import("./ExecutionSteps.js"));

export function ExecutionFlow({ activities, status, streaming = false, children }: { activities: ExecutionActivity[]; status: ExecutionStatus; streaming?: boolean; children?: ReactNode }) {
  const active = status === "running" || status === "waiting";
  const errors = activities.filter(activity => activity.status === "error").length;
  const pending = activities.filter(activity => activity.status === "pending").length;
  const current = activities.findLast(activity => activity.status === "running");
  const outcome = status === "interrupted" ? "interrupted"
    : status === "error" || errors ? "error"
    : activities.some(activity => activity.status === "interrupted") ? "interrupted"
    : status === "ended" || activities.some(activity => ["pending", "running", "ended"].includes(activity.status)) ? "ended" : "completed";
  const label = status === "waiting" ? "等待你确认"
    : status === "running" ? current ? `正在执行：${current.title}` : pending ? "等待工具执行" : activities.some(activity => activity.status === "ended") ? "等待执行结果" : streaming ? "正在回复" : "思考中…"
    : outcome === "error" ? "有步骤未完成"
    : outcome === "interrupted" ? "已停止"
    : outcome === "ended" ? "已结束，结果未确认" : "已完成";
  const summary = <>
    <StatusIcon status={active ? status : outcome} />
    <span className="execution-label" role="status">{label}{!active && activities.length > 0 && <span className="execution-count"> · {activities.length} 次工具调用</span>}</span>
    {active && errors > 0 && <span className="execution-warning">{errors} 步未完成</span>}
    {active && pending > 0 && <span className="execution-count">{pending} 步等待</span>}
  </>;
  if (typeof document === "undefined" || !activities.length && !children) return <div className="execution-summary" data-status={active ? status : outcome}>{summary}</div>;
  return <div className="turn-execution" data-status={active ? status : outcome}>
    <Suspense fallback={<div className="execution-summary">{summary}</div>}>
      <ExecutionSteps activities={activities} summary={summary}>{children}</ExecutionSteps>
    </Suspense>
  </div>;
}
