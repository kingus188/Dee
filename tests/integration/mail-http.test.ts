import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { launch } from "./helpers.js";
import { DatabaseSync } from "node:sqlite";

const settings = { enabled: true, tenantId: "11111111-1111-1111-1111-111111111111", clientId: "22222222-2222-2222-2222-222222222222" };
test("邮件 API 复用鉴权与同源保护，离线不授权，重启保留配置且不暴露令牌", { timeout: 20000 }, async () => {
  const dir = await mkdtemp(join(tmpdir(), "pi-mail-http-"));
  const config = { NODE_ENV: "test", DATA_DIR: dir, DEMO_PASSWORD: "mail-unit-password", PI_OFFLINE: "1", NOTIFY_MODE: "off" };
  let service: Awaited<ReturnType<typeof launch>> | undefined;
  try {
    service = await launch(dir, config);
    const path = "/api/settings/mail", headers = { authorization: "Basic " + Buffer.from("demo:mail-unit-password").toString("base64"), "content-type": "application/json" };
    assert.equal((await fetch(service.origin + path)).status, 401);
    const write = (body: unknown, origin?: string) => fetch(service!.origin + path, { method: "POST", headers: { ...headers, ...(origin ? { origin } : {}) }, body: JSON.stringify(body) });
    assert.equal((await write(settings, "https://evil.test")).status, 403);
    assert.equal((await write({ ...settings, clientId: "not-a-uuid" })).status, 400);
    const saved = await write(settings); assert.equal(saved.status, 200); assert.equal(saved.headers.get("cache-control"), "no-store"); assert.equal((await saved.json()).enabled, true);
    const login = await fetch(service.origin + "/api/mail/login", { method: "POST", headers, body: "{}" }); assert.equal(login.status, 409); assert.match((await login.json()).error, /离线/);
    await service.close(); service = undefined;
    const db = new DatabaseSync(join(dir, "dee.sqlite"));
    try {
      const tokens = { accessToken: "private-test-access", refreshToken: "private-test-refresh", expiresAt: 9999999999999 };
      assert.equal(db.prepare("UPDATE outlook_state SET value=json_set(value,'$.tokens',json(?)) WHERE id=1").run(JSON.stringify(tokens)).changes, 1);
    } finally { db.close(); }
    service = await launch(dir, config);
    const response = await fetch(service.origin + path, { headers }), text = await response.text();
    assert.equal(JSON.parse(text).connected, true); assert.equal(JSON.parse(text).clientId, settings.clientId); assert.equal(text.includes("private-test"), false);
    const notices = await fetch(service.origin + "/api/mail/notices?after=bad", { headers }); assert.equal(notices.status, 400);
    const cleared = await fetch(service.origin + "/api/mail/disconnect", { method: "POST", headers, body: "{}" }); assert.equal(cleared.status, 200); assert.equal((await cleared.json()).connected, false);
  } finally { await service?.close(); await rm(dir, { recursive: true, force: true }); }
});

test("Web 指定本地账号时，账号连接接口有鉴权和同源保护且不返回秘密", { timeout: 20000 }, async () => {
  const dir = await mkdtemp(join(tmpdir(), "pi-mail-account-http-")), file = join(dir, "account.json");
  const username = "synthetic@example.test", password = "synthetic-only-password";
  await writeFile(file, JSON.stringify({ account: { tenantId: settings.tenantId, clientId: settings.clientId, username, password } }), { mode: 0o600 });
  const config = { MAIL_ACCOUNT_FILE: file, DEMO_PASSWORD: "http-unit-password" };
  const headers = { authorization: "Basic " + Buffer.from("demo:" + config.DEMO_PASSWORD).toString("base64"), "content-type": "application/json" };
  const service = await launch(dir, config);
  try {
    const status = await fetch(service.origin + "/api/settings/mail", { headers });
    const text = await status.text();
    assert.ok(JSON.parse(text).savedAccountAvailable);
    for (const secret of [username, password, file]) assert.equal(text.includes(secret), false);
    const connect = service.origin + "/api/mail/login-account";
    assert.equal((await fetch(connect, { method: "POST", body: "{}" })).status, 401);
    assert.equal((await fetch(connect, { method: "POST", headers: { ...headers, origin: "https://evil.test" }, body: "{}" })).status, 403);
    const offline = await fetch(connect, { method: "POST", headers, body: "{}" });
    assert.equal(offline.status, 409);
    assert.match((await offline.json()).error, /离线/);
  } finally { await service.close(); await rm(dir, { recursive: true, force: true }); }
});
