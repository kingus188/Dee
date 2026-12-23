import test from "node:test";
import assert from "node:assert/strict";
import { act } from "react";
import { MarkdownContent } from "../dist/chat/MarkdownContent.js";
import { ChatThread } from "../dist/chat/ChatThread.js";
import type { ConversationView } from "@assistant/contracts";
import { mount } from "./dom.js";

const path = "/Users/example/Library/Application Support/Dee/workspace/昨日 工作总结.md";

test("local Markdown, file URLs, inline code and plain document paths become explicit clickable file references", async t => {
  const calls: string[] = [];
  const text = `[工作总结](<${path}>)\n\n[文件 URL](file:///Users/example/workspace/report.pdf)\n\n\`${path}\`\n\n已生成 ${path}。\n\n[网页](https://example.test/report.pdf)\n\n[坏链接](javascript:alert%281%29)`;
  const { dom } = await mount(t, <MarkdownContent text={text} openFile={async file => { calls.push(file); }} />), doc = dom.window.document;
  const files = [...doc.querySelectorAll<HTMLAnchorElement>("a[data-local-file]")];
  assert.equal(files.length, 4);
  assert.deepEqual(files.map(link => link.dataset.localFile), [path, "/Users/example/workspace/report.pdf", path, path]);
  assert.deepEqual(calls, [], "rendering cannot launch an application");
  for (const link of files) await act(async () => { link.click(); });
  assert.deepEqual(calls, [path, "/Users/example/workspace/report.pdf", path, path]);
  const web = doc.querySelector<HTMLAnchorElement>('a[href="https://example.test/report.pdf"]')!;
  assert.equal(web.target, "_blank"); assert.equal(web.rel, "noopener noreferrer");
  assert.equal(doc.querySelector('a[href^="javascript:"]'), null);
  assert.equal(doc.querySelector("script"), null);
});

test("本机目录链接支持 Markdown、行内代码和正文路径", async t => {
  const calls: string[] = [];
  const text = "[输出](<交付 目录>)\n\n`reports/昨日 汇总`\n\n已生成 ./reports/昨日/。\n\n目录：/workspace/exports\n\n`build`";
  const { dom, render } = await mount(t, <MarkdownContent text={text} openFile={async value => { calls.push(value); }} />);
  const links = [...dom.window.document.querySelectorAll<HTMLAnchorElement>("a[data-local-file]")];
  for (const link of links) await act(async () => { link.click(); });
  assert.deepEqual(calls, ["交付 目录", "reports/昨日 汇总", "./reports/昨日/", "/workspace/exports"]);
  await render(<MarkdownContent text={text} />);
  assert.equal(dom.window.document.querySelector("a[data-local-file]"), null);
});

test("percent signs and encoded spaces in filenames are decoded exactly once", async t => {
  const calls: string[] = [];
  const { dom } = await mount(t, <MarkdownContent text={'[报告](</workspace/100%25%20完成.md>)\n\n`/workspace/100% 完成.md`\n\n[空格字面量](</workspace/%2520.md>)'} openFile={async file => { calls.push(file); }} />);
  const links = [...dom.window.document.querySelectorAll<HTMLAnchorElement>("a[data-local-file]")];
  assert.equal(links.length, 3);
  for (const link of links) await act(async () => { link.click(); });
  assert.deepEqual(calls, ["/workspace/100% 完成.md", "/workspace/100% 完成.md", "/workspace/%20.md"]);
});

test("server content never opens local files and native failures remain visible", async t => {
  const text = `[文件](<${path}>)\n\n\`${path}\``;
  const view: ConversationView = { conversationId: 1, entries: [{ id: 1, kind: "user", text: "生成总结" }, { id: 2, kind: "assistant", text }], busy: false, live: {}, inbox: 0, usage: null, notes: { todos: [], memos: [] }, tasks: [], reminders: [], subagents: [], parentId: null };
  const { dom, render } = await mount(t, <ChatThread view={view} />), doc = dom.window.document;
  assert.equal(doc.querySelector("a[data-local-file]"), null);
  await render(<ChatThread view={view} openFile={async () => { throw new Error("文件已被移动"); }} />);
  const file = doc.querySelector<HTMLAnchorElement>("a[data-local-file]")!;
  assert.ok(file);
  await act(async () => { file.click(); });
  assert.match(doc.getElementById("toast-container")!.textContent!, /文件已被移动/);
});
