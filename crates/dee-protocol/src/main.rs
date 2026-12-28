use std::env;
use std::fs;
use std::io;
use std::path::Path;
use std::process::ExitCode;

fn main() -> io::Result<ExitCode> {
    let mut args = env::args_os().skip(1);
    let check = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == "--check" => true,
        _ => {
            eprintln!("Usage: cargo run -p dee-protocol [-- --check]");
            return Ok(ExitCode::from(2));
        }
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/contracts/src");
    let generated = dir.join("generated");
    if !check {
        fs::create_dir_all(&generated)?;
    }
    let files = dee_protocol::typescript();
    let mut drift = false;
    for (name, source) in &files {
        let path = dir.join(name);
        match fs::read(&path) {
            Ok(bytes) if bytes == source.as_bytes() => continue,
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        if check {
            eprintln!("Out of date or missing: packages/contracts/src/{name}");
            drift = true;
        } else {
            let temporary = path.with_extension(format!("ts.{}.tmp", std::process::id()));
            fs::write(&temporary, source)?;
            fs::rename(temporary, path)?;
            println!("Generated packages/contracts/src/{name}");
        }
    }

    // Flag stale generated modules after renames, without deleting user files.
    for folder in [&dir, &generated] {
        let entries = match fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound && check => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "ts")
                && !files.iter().any(|(name, _)| path == dir.join(name))
                && fs::read_to_string(&path)?.starts_with(dee_protocol::HEADER)
            {
                eprintln!("Obsolete generated module: {}", path.display());
                drift = true;
            }
        }
    }
    if drift {
        eprintln!("Run cargo run -p dee-protocol and remove any obsolete generated modules.");
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}
