import assert from "node:assert/strict";
import test from "node:test";
import { createServer } from "node:http";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { launch, responseEvents } from "./helpers.js";
import { post, readView } from "./helpers.js";

test("聊天通过真实注册的工具保存日报，页面接口与重启后读取相同记录", { timeout: 30000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), "pi-reports-tools-"));
  const date = "2026-10-26";
  const original = "## 今日进展\n\n1. 添加 Gina 的 OKR 录入。\n2. 配合刘博文测试 PartterX License 的生成。\n3. 排查 Bai Ying 邮箱收信问题。\n4. 处理日常系统事务。";
  const updated = original + "\n5. 补充日报保存验证。";
  const available = new Set<string>();
  const reads: unknown[] = [], saves: { revision: number; markdown: string }[] = [];
  let turn = 0, providerError: unknown;
  const provider = createServer(async (req, res) => {
    try {
      let body = "";
      for await (const chunk of req) body += chunk;
      const input = JSON.parse(body);
      for (const tool of input.text.format.schema.properties.tool.enum) available.add(tool);
      const phase = turn++ % 3, round = Math.floor((turn - 1) / 3);
      const last = JSON.parse(input.input.at(-1).content[0].text).at(-1);
      if (phase === 1) {
        assert.equal(last.role, "toolResult");
        const report = JSON.parse(last.content[0]);
        reads.push(report);
        assert.equal(report?.revision ?? null, round === 0 ? null : 1);
      }
      if (phase === 2) {
        assert.equal(last.role, "toolResult");
        const report = JSON.parse(last.content[0]);
        saves.push(report);
        assert.equal(report.revision, round + 1);
      }
      const name = phase === 0 ? "get_daily_report" : "save_daily_report";
      const args = phase === 0 ? { date } : { date, markdown: round === 0 ? original : updated, revision: round === 0 ? null : 1 };
      const answer = phase === 2 ? { text: "已保存日报 " + date, tool: "", arguments: "" }
        : { text: "", tool: name, arguments: JSON.stringify(args) };
      res.writeHead(200, { "content-type": "text/event-stream" });
      res.end(responseEvents(answer));
    } catch (error) {
      providerError = error;
      res.writeHead(500); res.end("Local mock assertion failed");
    }
  });
  provider.listen(0, "127.0.0.1"); await once(provider, "listening");
  const address = provider.address(); assert.ok(address && typeof address === "object");
  const config = { NODE_ENV: "test", PI_OFFLINE: "1", DATA_DIR: directory, NOTIFY_MODE: "off", LLM_BASE_URL: `http://127.0.0.1:${address.port}/v1`, LLM_MODEL: "local-report-test", LLM_API_KEY: "local-fixture-key" };
  let service: Awaited<ReturnType<typeof launch>> | undefined;
  try {
    service = await launch(directory, config);
    const { id } = await post(service.origin, "/api/conversations/direct");
    await post(service.origin, `/api/conversations/${id}/messages`, { text: "今天的日报：添加 Gina 的 OKR 录入；配合刘博文测试 PartterX License；排查 Bai Ying 邮箱收信；日常事务。" });
    await readView(service.origin, id, view => !view.busy && view.entries.some(entry => entry.kind === "assistant" && !!entry.text));
    assert.equal(providerError, undefined);
    assert.ok(available.has("get_daily_report")); assert.ok(available.has("save_daily_report"));
    assert.deepEqual(reads, [null]);
    const getReport = async () => (await fetch(service!.origin + `/api/daily-reports/${date}`)).json();
    assert.equal((await getReport()).markdown, original);
    const list = await (await fetch(service.origin + "/api/daily-reports")).json();
    assert.equal(list[0].date, date);
    await post(service.origin, `/api/conversations/${id}/messages`, { text: "补充日报保存验证。" });
    await readView(service.origin, id, view => !view.busy && view.entries.filter(entry => entry.kind === "assistant" && !!entry.text && entry.text.includes(`已保存日报 ${date}`)).length === 2);
    assert.equal(providerError, undefined);
    assert.deepEqual(saves.map(report => report.revision), [1, 2]);
    const saved = await getReport();
    assert.equal(saved.markdown, updated); assert.equal(saved.revision, 2);
    await service.close(); service = undefined;
    service = await launch(directory, config);
    assert.deepEqual(await getReport(), saved);
  } catch (error) {
    throw new Error(`日报工具链验证失败：${JSON.stringify({ turn, tools: [...available], reads: reads.length, saves: saves.length })}`, { cause: providerError ?? error });
  } finally {
    await service?.close();
    await new Promise<void>(resolve => provider.close(() => resolve()));
    await rm(directory, { recursive: true, force: true });
  }
});
