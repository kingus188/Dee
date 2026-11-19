import type { DesktopAgentSnapshot } from "@assistant/contracts";
import type { ExecutionStatus, TurnExecution } from "../chat/ExecutionStatus.js";

/** External activities belong only to the latest admitted request, not every turn. */
export function desktopExecution(snapshot: DesktopAgentSnapshot | null): TurnExecution | undefined {
  const external = snapshot?.external;
  if (!snapshot || !external || external.status === "idle" && !external.activities.length && !external.approvals.length) return;
  const requestId = external.progress?.requestId ?? snapshot.runs?.at(-1)?.id;
  const index = requestId ? snapshot.messages.findIndex(message => message.role === "user" && message.id === requestId)
    : snapshot.messages.findLastIndex(message => message.role === "user");
  if (index < 0 && (requestId || snapshot.messages.some(message => message.role === "user"))) return;
  const stopped = external.status === "cancelled" || external.status === "interrupted";
  const status: ExecutionStatus = external.approvals.length || external.status === "waiting" ? "waiting"
    : stopped ? "interrupted" : external.status === "failed" ? "error"
    : snapshot.busy || external.status === "running" ? "running" : external.status === "done" ? "completed" : "ended";
  return { turnId: index + 1, status, activities: external.activities.map(activity => ({
    id: activity.id, title: activity.title, detail: activity.detail,
    status: activity.status === "done" ? "completed" : stopped ? "interrupted" : activity.status === "failed" ? "error" : status === "running" || status === "waiting" ? "running" : "ended",
  })) };
}
