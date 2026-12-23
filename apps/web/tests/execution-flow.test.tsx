import test from "node:test";
import assert from "node:assert/strict";
import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ConversationView, DesktopAgentSnapshot } from "@assistant/contracts";
import { ChatThread } from "../dist/chat/ChatThread.js";
import { ExecutionFlow } from "../dist/chat/ExecutionFlow.js";
import { desktopExecution } from "../dist/desktop/execution.js";
import { mount } from "./dom.js";

const base: ConversationView = { conversationId: 1, entries: [{ id: 1, kind: "user", text: "核对昨天的项目变更" }], live: {}, busy: true, inbox: 0, usage: null, notes: { todos: [], memos: [] }, tasks: [], reminders: [], subagents: [], parentId: null };

test("工具详情和展开状态在更新与完成后保留，最终回复位于过程下方", async t => {
  const entries: ConversationView["entries"] = [...base.entries, { id: 2, kind: "assistant", text: "先读取工作记录。", toolCalls: [{ id: "read", name: "read_knowledge", args: { path: "工作记录.md" } }] }];
  const view: ConversationView = { ...base, entries, live: { tools: [{ callId: "read", name: "read_knowledge", status: "running" }] } };
  const { dom, render } = await mount(t, <ChatThread view={view} />), doc = dom.window.document;
  // Exercise the browser-only module loading boundary after JSDOM is installed.
  await act(async () => { await import("../dist/chat/ExecutionSteps.js"); });
  const flow = doc.querySelector<HTMLElement>(".turn-activities")!;
  const header = flow.querySelector<HTMLElement>('[role="button"]')!;
  assert.equal(header.getAttribute("aria-expanded"), "false");
  assert.match(header.textContent!, /正在执行：阅读知识库/);
  assert.equal(doc.querySelectorAll('[role="status"]').length, 1);
  await act(async () => { header.click(); });
  assert.equal(header.getAttribute("aria-expanded"), "true");
  const step = flow.querySelector<HTMLElement>("li")!;
  assert.match(step.querySelector('[aria-label="调用参数"]')!.textContent!, /工作记录.md/);
  await render(<ChatThread view={{ ...view, busy: false, live: {}, entries: [...entries,
    { id: 3, kind: "tool", toolCallId: "read", name: "read_knowledge", text: "<script>原始记录</script>" },
    { id: 4, kind: "assistant", text: "已核对项目变更。" },
  ] }} />);
  assert.equal(doc.querySelector(".turn-activities"), flow);
  assert.equal(flow.querySelector("li"), step);
  assert.equal(header.getAttribute("aria-expanded"), "true");
  assert.match(header.textContent!, /已完成 · 1 次工具调用/);
  assert.equal(step.querySelector('[aria-label="执行结果"]')!.textContent, "<script>原始记录</script>");
  assert.equal(doc.querySelector("script"), null);
  const final = [...doc.querySelectorAll(".assistant-bubble")].at(-1)!;
  assert.ok(flow.compareDocumentPosition(final) & dom.window.Node.DOCUMENT_POSITION_FOLLOWING);
});

test("展开记录即可读取完整多行命令、失败结果和步骤状态", async t => {
  const title = '/bin/zsh -lc "python3 - <<\'PY\'\nfrom pathlib import Path\nprint(\'<script>记录</script>\')\nPY"';
  const { dom } = await mount(t, <ExecutionFlow status="completed" activities={[{ id: "command", title, status: "error", detail: "进程退出，exit code 1" }]} />);
  const doc = dom.window.document;
  await act(async () => { await import("../dist/chat/ExecutionSteps.js"); });
  const header = doc.querySelector<HTMLElement>('.turn-activities > .ant-collapse-item > .execution-header')!;
  await act(async () => { header.click(); });
  const step = doc.querySelector(".execution-list li")!;
  assert.equal(step.querySelector('button, [role="button"]'), null);
  assert.equal(step.querySelector('[aria-label="步骤内容"]')!.textContent, title);
  assert.equal(step.querySelector('[aria-label="执行结果"]')!.textContent, "进程退出，exit code 1");
  assert.match(step.textContent!, /未完成/);
  assert.equal(doc.querySelector("script"), null);
});

test("终端记录保留缩进和语法高亮，命令只显示一次", async t => {
  const command = 'printf "%s\\n" "<script>记录</script>"\n  echo "$HOME"';
  const args = { command, cwd: "/work/项目" };
  const result = '```python\nfrom pathlib import Path\n\nif True:\n    print("<script>结果</script>")\n```';
  const { dom } = await mount(t, <ExecutionFlow status="completed" activities={[{ id: "shell", title: "执行命令", args, status: "completed", detail: result }]} />);
  await act(async () => { await import("../dist/chat/ExecutionSteps.js"); });
  const doc = dom.window.document;
  const source = doc.querySelector('[aria-label="步骤内容"]')!;
  assert.equal(source.textContent, command);
  assert.ok(source.querySelector(".hljs-string"));
  const params = doc.querySelector('[aria-label="调用参数"]')!;
  assert.equal(params.textContent, JSON.stringify({ cwd: args.cwd }));
  assert.ok(params.querySelector(".hljs-attr"));
  const output = doc.querySelector('[aria-label="执行结果"]')!;
  assert.equal(output.textContent, result.split("\n").slice(1, -1).join("\n"));
  assert.ok(output.querySelector(".hljs-keyword"));
  assert.equal(doc.querySelector("script"), null);
});

test("停止、失败和工具结束但无结果不能显示成完成", async t => {
  for (const [status, expected] of [["interrupted", "已停止"], ["error", "有步骤未完成"], ["ended", "已结束，结果未确认"]] as const) {
    const html = renderToStaticMarkup(<ExecutionFlow status="completed" activities={[{ id: "a", title: "读取记录", status }]} />);
    assert.ok(html.includes(expected)); assert.ok(!html.includes('aria-label="已完成"'));
  }
  const { dom, render } = await mount(t, <ExecutionFlow activities={[]} status="running" />);
  assert.equal(dom.window.document.querySelector("details"), null, "没有步骤不显示空折叠入口");
  assert.match(dom.window.document.querySelector('[role="status"]')!.textContent!, /思考中/);
  await render(<ExecutionFlow activities={[]} status="waiting" />);
  assert.equal(dom.window.document.querySelector(".activity-spinner"), null);
  assert.match(dom.window.document.querySelector('[role="status"]')!.textContent!, /等待你确认/);
});

test("桌面活动按请求 ID 绑定到原轮次，未知请求不能泄漏到最后一轮", () => {
  const snapshot: DesktopAgentSnapshot = { configured: true, model: { api: "openai-completions", baseUrl: "", model: "local", contextWindow: 64000, maxTokens: 4096, hasApiKey: false }, workspace: null, nodeId: "local", jobs: [], serverConnected: false, busy: false, messages: [
    { id: "request-1", role: "user", text: "第一轮" }, { id: "reply-1", role: "assistant", text: "回复" },
    { id: "request-2", role: "user", text: "第二轮" },
  ], external: { status: "done", progress: { requestId: "request-1", startedAt: "2026-11-19T00:00:00Z" }, activities: [{ id: "read", title: "读取记录", status: "done" }], approvals: [] } };
  assert.equal(desktopExecution(snapshot)?.turnId, 1);
  assert.equal(desktopExecution(snapshot)?.activities[0]?.status, "completed");
  assert.equal(desktopExecution({ ...snapshot, external: { ...snapshot.external!, progress: { ...snapshot.external!.progress!, requestId: "missing" } } }), undefined);
  const persisted = { ...snapshot, external: { ...snapshot.external!, progress: undefined }, runs: [{ id: "request-2" }] } as DesktopAgentSnapshot;
  assert.equal(desktopExecution(persisted)?.turnId, 3);
  assert.equal(desktopExecution({ ...persisted, runs: [], external: { ...persisted.external!, status: "cancelled", activities: [{ id: "read", title: "读取记录", status: "failed" }] } })?.status, "interrupted");
});
