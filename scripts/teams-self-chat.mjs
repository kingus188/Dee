// Compatibility entry points for existing launchd jobs and operator commands.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

export function run(mode) {
  const root = fileURLToPath(new URL("../", import.meta.url));
  const target = resolve(root, process.env.CARGO_TARGET_DIR || "target");
  const binary = process.env.DEE_SERVER_BIN || ["debug", "release"]
    .map(profile => resolve(target, profile, "dee-server")).find(path => existsSync(path));
  if (!binary) throw new Error("请先运行 cargo build --locked -p dee-server 或指定 DEE_SERVER_BIN");
  const child = spawn(binary, ["--teams-self-chat-" + mode, ...process.argv.slice(2)], { stdio: "inherit" });
  for (const signal of ["SIGTERM", "SIGINT"]) process.once(signal, () => child.kill(signal));
  child.once("error", error => {
    console.error("无法启动 dee-server", error.code);
    process.exitCode = 1;
  });
  child.once("exit", (code, signal) => {
    process.exitCode = code ?? (signal === "SIGTERM" ? 0 : 1);
  });
}
