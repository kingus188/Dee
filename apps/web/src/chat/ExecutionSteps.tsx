import type { ReactNode } from "react";
import { Collapse, ConfigProvider, Timeline } from "antd";
import type { CollapseProps } from "antd";
import { StatusIcon, type ExecutionActivity } from "./ExecutionStatus.js";

const collapseProps: CollapseProps = {
  ghost: true, expandIconPlacement: "end", destroyOnHidden: false,
  classNames: { header: "execution-header", title: "execution-title", body: "execution-body" },
  styles: { root: { color: "inherit", fontFamily: "inherit" }, header: { padding: "4px 0", color: "inherit", alignItems: "center" }, body: { padding: 0, color: "inherit" }, icon: { color: "var(--text-muted)" } },
};

export default function ExecutionSteps({ activities, summary, children }: { activities: ExecutionActivity[]; summary: ReactNode; children?: ReactNode }) {
  return <ConfigProvider theme={{ token: { motion: false, fontSize: 13, fontFamily: "inherit" } }}>
    <Collapse {...collapseProps} className="turn-activities" items={[{ key: "execution", label: <span className="execution-heading">{summary}</span>, forceRender: true, children: <>
      {activities.length > 0 && <Timeline className="execution-timeline" styles={{ root: { color: "var(--text-muted)", fontFamily: "inherit" }, itemRail: { borderColor: "var(--border)" }, itemContent: { minWidth: 0, color: "var(--text-muted)" }, itemWrapper: { paddingBottom: 2 } }} items={activities.map(activity => ({
        key: activity.id, icon: <StatusIcon status={activity.status} />,
        content: <Collapse {...collapseProps} className="turn-activity" items={[{ key: activity.id, label: activity.title, forceRender: true, children: <>
          {activity.args && <pre aria-label="调用参数">{JSON.stringify(activity.args, null, 2)}</pre>}
          <pre aria-label="执行结果">{activity.detail || (activity.status === "interrupted" ? "步骤已停止，尚无完成结果。" : activity.status === "ended" ? "步骤已结束，暂未收到结果。" : activity.status === "pending" ? "等待执行。" : activity.status === "error" ? "步骤未完成，未提供详细结果。" : activity.status === "completed" ? "工具已完成，未返回文本结果。" : "等待执行结果。")}</pre>
        </> }]} />,
      }))} />}
      {children}
    </> }]} />
  </ConfigProvider>;
}
