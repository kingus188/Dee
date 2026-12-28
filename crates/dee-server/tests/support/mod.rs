use std::{env, path::Path};

// Prefer an explicit native CLI, then the same SDK binary used by the desktop build.
pub fn codex_bin() -> Option<std::path::PathBuf> {
    if let Some(bin) = env::var_os("DEE_CODEX_BIN") {
        return Some(bin.into());
    }
    let (platform, target) = match env::consts::OS {
        "macos" => ("darwin", "apple-darwin"),
        "linux" => ("linux", "unknown-linux-musl"),
        _ => return None,
    };
    let arch = env::consts::ARCH;
    let package = match arch {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => return None,
    };
    let bin = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../node_modules/@openai/codex-sdk/../codex/..")
        .join(format!(
            "codex-{platform}-{package}/vendor/{arch}-{target}/bin/codex"
        ));
    bin.canonicalize().ok()
}
