//! Workspace commands. The installed services run independently of this build tool.
#![forbid(unsafe_code)]

use std::{
    env,
    ffi::OsString,
    path::Path,
    process::{Command, ExitCode},
};

const HELP: &str = "\
cargo dee <command> [arguments]
  build                Build web assets, API, backup tool and gateway
  check                Check Rust, generated contracts and frontend boundaries
  test                 Run Rust and web tests
  protocol [--check]   Generate or check TypeScript contracts
  start | web | dev    Build assets and start the API, gateway or restarting API
  api [args]           Run dee-server (including imports and Teams commands)
  desktop [--local]    Launch the native client
  package              Build and sign Dee.app on macOS
  wechat [args]        Run wx-bot
  backup [args]        Run dee-backup (backup, verify, restore-runtime)";

fn cargo(args: &[&str]) -> Command {
    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.args(args);
    command
}

fn pnpm(args: &[&str]) -> Command {
    let mut command = Command::new(if cfg!(windows) { "pnpm.cmd" } else { "pnpm" });
    command.args(args);
    command
}

fn run(package: &str) -> Command {
    cargo(&["run", "--quiet", "--locked", "-p", package, "--"])
}

fn step(command: &mut Command) -> Result<(), String> {
    let status = command.status().map_err(|e| format!("{command:?}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{command:?}: {status}"))
    }
}

fn assets() -> Result<(), String> {
    step(&mut pnpm(&["--filter", "@assistant/web", "run", "build"]))
}

fn build() -> Result<(), String> {
    assets()?;
    step(&mut cargo(&[
        "build",
        "--locked",
        "-p",
        "dee-server",
        "-p",
        "dee-web",
    ]))
}

fn main() -> ExitCode {
    match dispatch() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch() -> Result<ExitCode, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    env::set_current_dir(root).map_err(|e| e.to_string())?;
    let mut args = env::args_os().skip(1);
    let action = args.next().unwrap_or_else(|| "--help".into());
    let args: Vec<OsString> = args.collect();
    let name = action.to_str().ok_or(HELP)?;
    if !args.is_empty()
        && !matches!(
            name,
            "api" | "wechat" | "backup" | "protocol" | "desktop" | "start" | "web"
        )
    {
        return Err(HELP.into());
    }
    let mut command = match name {
        "-h" | "--help" | "help" => {
            println!("{HELP}");
            return Ok(ExitCode::SUCCESS);
        }
        "check" => {
            step(&mut cargo(&[
                "check",
                "--locked",
                "--workspace",
                "--all-targets",
            ]))?;
            step(run("dee-protocol").arg("--check"))?;
            step(&mut pnpm(&["exec", "tsc", "-b"]))?;
            let mut check = Command::new("node");
            check.arg(".build/scripts/check-boundaries.js");
            check
        }
        "test" => {
            step(&mut cargo(&["test", "--locked", "--workspace"]))?;
            step(Command::new("node").args([
                "--test",
                "crates/dee-desktop/src/agent/bridge/bridge.test.cjs",
            ]))?;
            let mut web = pnpm(&["--filter", "@assistant/web", "run", "test"]);
            web.env("NODE_ENV", "test");
            web
        }
        "build" => {
            build()?;
            return Ok(ExitCode::SUCCESS);
        }
        "dev" => {
            build()?;
            let mut shell = Command::new("sh");
            shell.arg("scripts/dev.sh");
            shell
        }
        "desktop" => {
            assets()?;
            step(&mut cargo(&["build", "--locked", "-p", "dee-server"]))?;
            run("dee-desktop")
        }
        "package" => {
            assets()?;
            step(&mut cargo(&[
                "build",
                "--release",
                "--locked",
                "-p",
                "dee-desktop",
                "-p",
                "dee-server",
            ]))?;
            let mut shell = Command::new("sh");
            shell.arg("scripts/package-native.sh");
            shell
        }
        "start" | "web" => {
            assets()?;
            run(if name == "web" {
                "dee-web"
            } else {
                "dee-server"
            })
        }
        "api" => run("dee-server"),
        "wechat" => run("dee-wechat"),
        "backup" => cargo(&[
            "run",
            "--quiet",
            "--locked",
            "-p",
            "dee-server",
            "--bin",
            "dee-backup",
            "--",
        ]),
        "protocol" => run("dee-protocol"),
        _ => return Err(HELP.into()),
    };
    command.args(args);
    // Keep signals and exit codes on the foreground command.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec().to_string())
    }
    #[cfg(not(unix))]
    {
        let status = command.status().map_err(|e| e.to_string())?;
        Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
    }
}
