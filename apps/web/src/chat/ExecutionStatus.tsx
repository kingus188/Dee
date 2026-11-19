import type { ToolActivity } from "./activities.js";
import { Icon } from "../ui/Icon.js";

export type ExecutionStatus = "running" | "waiting" | "completed" | "error" | "interrupted" | "ended";
export type ExecutionActivity = { id: string; title: string; status: ToolActivity["status"]; detail?: string; args?: ToolActivity["args"] };
export type TurnExecution = { turnId: number; status: ExecutionStatus; activities: ExecutionActivity[] };

const statusLabels = { pending: "等待执行", running: "正在执行", completed: "已完成", error: "未完成", interrupted: "已停止", ended: "结果未确认", waiting: "等待确认" };

export function StatusIcon({ status }: { status: ExecutionActivity["status"] | "waiting" }) {
  return <span className={`activity-status activity-${status}`} aria-label={statusLabels[status]}>
    {status === "running" ? <span className="activity-spinner" aria-hidden="true" />
      : status === "completed" ? <Icon name="check" />
      : status === "error" ? <Icon name="circle-alert" />
      : status === "interrupted" ? <Icon name="square" />
      : status === "ended" ? <Icon name="circle-help" /> : <Icon name="clock-3" />}
  </span>;
}
