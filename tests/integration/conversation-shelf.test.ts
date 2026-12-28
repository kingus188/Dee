import type { ConversationItem } from "@assistant/contracts";
import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { launch, stop, post, readView } from "./helpers.js";

test("会话可以归档、恢复，并从列表移除", { timeout: 30000 }, async () => {
  const dir = await mkdtemp(join(tmpdir(), "pi-shelf-"));
  let app;
  try {
    app = await launch(dir);
    const first = await post(app.origin, "/api/conversations");
    const second = await post(app.origin, "/api/conversations");
    const prefix = "/api/conversations/" + first.id;
    assert.equal((await (await fetch(app.origin + "/api/conversations")).json()).find((item: ConversationItem) => item.id === first.id).status, "active");
    await post(app.origin, prefix + "/status", { status: "waiting" });
    assert.equal((await readView(app.origin, first.id)).status, "waiting");
    const invalidStatus = await fetch(app.origin + prefix + "/status", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ status: "running" }) });
    assert.equal(invalidStatus.status, 400);
    const created = await post(app.origin, prefix + "/schedules", {
      text: "归档前的计划", minutesFromNow: 10, everyMinutes: 0, requestId: "shelf-schedule",
    });
    assert.equal(created.item.status, "active");

    const archived = await post(app.origin, prefix + "/archive", {});
    assert.equal(typeof archived.archivedAt, "string");
    const again = await post(app.origin, prefix + "/archive", {});
    assert.equal(again.archivedAt, archived.archivedAt);

    const afterArchive: ConversationItem[] = await (await fetch(app.origin + "/api/conversations")).json();
    const archivedItem = afterArchive.find((item) => item.id === first.id);
    assert.equal(archivedItem!.archivedAt, archived.archivedAt);
    assert.equal(afterArchive.find((item) => item.id === second.id)!.archivedAt ?? null, null);

    const archivedView = await readView(app.origin, first.id);
    assert.equal(archivedView.readOnly, true);
    assert.equal(archivedView.status, "waiting");
    assert.ok(archivedView.archivedAt);
    const blocked = await fetch(app.origin + prefix + "/messages", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ text: "should not send" }) });
    assert.equal(blocked.status, 409);
    await stop(app.child); app = await launch(dir);
    assert.equal((await readView(app.origin, first.id)).status, "waiting");
    assert.equal((await readView(app.origin, first.id)).readOnly, true);
    const management = await (await fetch(app.origin + prefix + "/management")).json();
    assert.equal(management.schedules.length, 1);
    assert.equal(management.schedules[0].status, "cancelled");

    const restored = await post(app.origin, prefix + "/restore", {});
    assert.equal(restored.archivedAt, null);
    assert.equal((await readView(app.origin, first.id)).readOnly, undefined);
    assert.equal(restored.status, "waiting");
    const afterRestore: ConversationItem[] = await (await fetch(app.origin + "/api/conversations")).json();
    assert.equal(afterRestore.find((item) => item.id === first.id)!.archivedAt, null);

    await post(app.origin, "/api/conversations/" + second.id + "/remove", {});
    const afterRemove: ConversationItem[] = await (await fetch(app.origin + "/api/conversations")).json();
    assert.equal(afterRemove.some((item) => item.id === second.id), false);
    assert.equal(afterRemove.some((item) => item.id === first.id), true);
    // 删除只拿掉列表项，会话本身还在。
    const stillThere = await fetch(app.origin + "/api/conversations/" + second.id + "/management");
    assert.equal(stillThere.status, 200);

    const missing = await fetch(app.origin + "/api/conversations/999999/archive", { method: "POST" });
    const missingBody = await missing.json();
    assert.equal(missing.status, 400);
    assert.match(missingBody.error, /不在列表/);

    const removedAgain = await fetch(app.origin + "/api/conversations/" + second.id + "/remove", { method: "POST" });
    assert.equal(removedAgain.status, 400);
  } finally {
    if (app) await stop(app.child);
    await rm(dir, { recursive: true, force: true });
  }
});
