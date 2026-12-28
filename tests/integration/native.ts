import { spawn, type ChildProcess } from "node:child_process";
import { createInterface } from "node:readline";
import { once } from "node:events";
import { resolve } from "node:path";
import { realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../", import.meta.url));

export function codexBinary() {
  const arch = process.arch === "arm64" ? "aarch64" : "x86_64";
  const os = process.platform === "darwin" ? "apple-darwin" : "unknown-linux-musl";
  const sdk = realpathSync(resolve(root, "node_modules/@openai/codex-sdk"));
  const cli = realpathSync(resolve(sdk, "../codex"));
  return realpathSync(resolve(cli, "../codex-" + process.platform + "-" + process.arch, "vendor", arch + "-" + os, "bin/codex"));
}

export async function stop(child: ChildProcess) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  child.kill("SIGTERM");
  const timer = setTimeout(() => child.kill("SIGKILL"), 2000);
  try { await exited; } finally { clearTimeout(timer); }
}

export async function native(binary: "dee-server" | "dee-web", env: NodeJS.ProcessEnv) {
  const target = resolve(process.env.CARGO_TARGET_DIR || resolve(root, "target"), "debug", binary);
  const child = spawn(target, [], {
    env: { PATH: process.env.PATH, ...env },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let logs = "";
  child.stderr.on("data", chunk => { logs += chunk.toString(); });
  const lines = createInterface({ input: child.stdout });
  const timer = setTimeout(() => child.kill("SIGKILL"), 10000);
  try {
    const [first] = await Promise.race([
      once(lines, "line"),
      once(child, "exit").then(() => { throw new Error(binary + " 启动失败 " + logs); }),
    ]);
    const port = /listening on http:\/\/(?:127\.0\.0\.1|0\.0\.0\.0):(\d+)$/.exec(first)?.[1];
    if (!port) throw new Error(binary + " 未报告监听端口");
    return { child, origin: "http://127.0.0.1:" + port, getLogs: () => logs, close: () => stop(child) };
  } catch (error) {
    if (child.pid) await stop(child);
    throw error;
  } finally {
    clearTimeout(timer);
    lines.close();
  }
}
