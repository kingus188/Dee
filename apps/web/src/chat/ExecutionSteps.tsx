import type { ReactNode } from "react";
import { Collapse, ConfigProvider } from "antd";
import type { CollapseProps } from "antd";
import type { ExecutionActivity } from "./ExecutionStatus.js";
import { TerminalStep } from "./TerminalStep.js";

const collapseProps: CollapseProps = {
  ghost: true, expandIconPlacement: "end", destroyOnHidden: false,
  classNames: { header: "execution-header", title: "execution-title", body: "execution-body" },
  styles: { root: { color: "inherit", fontFamily: "inherit" }, header: { color: "inherit", alignItems: "center" }, body: { padding: 0, color: "inherit" }, icon: { color: "var(--text-muted)" } },
};

export default function ExecutionSteps({ activities, summary, children }: { activities: ExecutionActivity[]; summary: ReactNode; children?: ReactNode }) {
  return <ConfigProvider theme={{ token: { motion: false, fontSize: 13, fontFamily: "inherit" } }}>
    <Collapse {...collapseProps} className="turn-activities" items={[{ key: "execution", label: <span className="execution-heading">{summary}</span>, forceRender: true, children: <>
      {activities.length > 0 && <ol className="execution-list">{activities.map(activity => <TerminalStep key={activity.id} activity={activity} />)}</ol>}
      {children}
    </> }]} />
  </ConfigProvider>;
}
