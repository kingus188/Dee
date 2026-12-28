import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { launch, stop } from "./helpers.js";

test("Teams 数据库截图走既有鉴权，离线可读，缺失返回 404 且不泄漏文件路径", async () => {
  const dir = await mkdtemp(join(tmpdir(), "dee-media-http-"));
  const id = "a".repeat(64);
  const bytes = Buffer.from("89504e470d0a1a0a00000000", "hex");
  const db = new DatabaseSync(join(dir, "dee.sqlite"));
  try {
    db.exec("CREATE TABLE teams_archive_media(id TEXT PRIMARY KEY,chat_id TEXT,message_id TEXT,source TEXT,name TEXT,kind TEXT,url TEXT,mime TEXT,bytes BLOB,status TEXT,error TEXT,attempts INTEGER,retry_at INTEGER)");
    db.exec("CREATE TABLE teams_archive_messages(chat_id TEXT,id TEXT,created_at TEXT,value TEXT)");
    db.exec("INSERT INTO teams_archive_messages VALUES('chat','message','2026-11-01','{}')");
    db.prepare("INSERT INTO teams_archive_media(id,chat_id,message_id,name,kind,mime,bytes,status) VALUES(?,'chat','message','screenshot','image','image/png',?,'ready')").run(id, bytes);
  } finally { db.close(); }
  const password = "local-test-only";
  const app = await launch(dir, { PI_OFFLINE: "1", DEMO_PASSWORD: password });
  try {
    const path = `/api/teams/media/${id}`;
    assert.equal((await fetch(app.origin + path)).status, 401);
    const headers = { authorization: "Basic " + Buffer.from("demo:" + password).toString("base64") };
    const response = await fetch(app.origin + path, { headers });
    assert.equal(response.status, 200); assert.equal(response.headers.get("content-type"), "image/png");
    assert.match(response.headers.get("cache-control")!, /private/);
    assert.deepEqual(Buffer.from(await response.arrayBuffer()), bytes);
    const archive = new DatabaseSync(join(dir, "dee.sqlite"));
    try {
      archive.exec("UPDATE teams_archive_media SET mime='image/jpeg'");
      assert.equal((await fetch(app.origin + path, { headers })).status, 404);
      archive.exec("UPDATE teams_archive_media SET mime='image/png'");
      archive.exec("UPDATE teams_archive_messages SET value=json_object('deletedDateTime','2026-12-01')");
      assert.equal((await fetch(app.origin + path, { headers })).status, 404);
      archive.exec("UPDATE teams_archive_messages SET value='{}'");
      archive.exec("INSERT INTO source_message_revocations VALUES('teams:chat','chat:message','2026-12-01')");
      assert.equal((await fetch(app.origin + path, { headers })).status, 404);
    } finally { archive.close(); }
    const missing = await fetch(app.origin + "/api/teams/media/" + "0".repeat(64), { headers });
    assert.equal(missing.status, 404); assert.doesNotMatch(await missing.text(), /agent\.sqlite|\/tmp\//);
  } finally { await stop(app.child); await rm(dir, { recursive: true, force: true }); }
});
