import test from "node:test";
import assert from "node:assert/strict";
import { chmod, mkdir, mkdtemp, realpath, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { openResultFile } from "../dist/open-result-file.js";

test("generated documents open with the system handler using a canonical workspace path", async t => {
  const directory = await mkdtemp(join(tmpdir(), "dee-result-open-")); t.after(() => rm(directory, { recursive: true, force: true }));
  const root = await realpath(directory);
  await mkdir(join(root, "工作记录"));
  const path = join(root, "工作记录", "昨日 工作总结.md"); await writeFile(path, "# 工作总结");
  const calls: string[] = [];
  const open = async (file: string) => { calls.push(file); return ""; };
  await openResultFile({ path: "工作记录/昨日 工作总结.md" }, root, open);
  await openResultFile({ path }, root, open);
  assert.deepEqual(calls, [path, path]);
  await assert.rejects(openResultFile({ path }, root, async () => "no association"), /对应软件/);
  await assert.rejects(openResultFile({ path }, root, async () => { throw new Error("native failure /private"); }), /对应软件/);
});

test("目录链接将已有工作区子目录交给文件管理器", async t => {
  const directory = await mkdtemp(join(tmpdir(), "dee-folder-open-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const root = await realpath(directory), folder = join(root, "交付 目录");
  await mkdir(folder);
  const calls: string[] = [];
  await openResultFile({ path: "./交付 目录/" }, root, async (value, directory) => { assert.equal(directory, true); calls.push(value); return ""; });
  assert.deepEqual(calls, [folder]);
});

test("file opening rejects traversal, links, hidden directories, scripts, hidden and executable files before invoking the shell", async t => {
  const directory = await mkdtemp(join(tmpdir(), "dee-result-boundary-")); t.after(() => rm(directory, { recursive: true, force: true }));
  const root = await realpath(directory), workspace = join(root, "workspace"); await mkdir(workspace);
  await writeFile(join(root, "outside.md"), "outside");
  await writeFile(join(workspace, "safe.md"), "safe");
  await writeFile(join(workspace, "run.sh"), "echo dangerous");
  await writeFile(join(workspace, "executable.md"), "executable"); await chmod(join(workspace, "executable.md"), 0o755);
  await writeFile(join(workspace, ".private.md"), "private");
  await mkdir(join(workspace, ".private"));
  await symlink(join(workspace, "safe.md"), join(workspace, "link.md"));
  await symlink(root, join(workspace, "escape"));
  let opened = 0; const open = async () => { opened++; return ""; };
  for (const input of [{ path: "../outside.md" }, { path: join(root, "outside.md") }, { path: "link.md" }, { path: "escape/outside.md" }, { path: "escape" }, { path: ".private/" }, { path: "." }, { path: "run.sh" }, { path: "executable.md" }, { path: ".private.md" }, { path: "missing.md" }, { path: "https://example.test/a.md" }, { path: "file:///tmp/a.md" }, { path: "//server/a.md" }, { path: "safe.md\0" }, { path: "safe.md", extra: true }, null, "safe.md"]) await assert.rejects(openResultFile(input, workspace, open));
  await assert.rejects(openResultFile({ path: "safe.md" }, null, open));
  assert.equal(opened, 0);
});
