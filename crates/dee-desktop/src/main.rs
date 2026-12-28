#![forbid(unsafe_code)]

#[cfg(target_os = "macos")]
mod agent;
#[cfg(target_os = "macos")]
mod connection;
#[cfg(target_os = "macos")]
mod credentials;
mod local;
#[cfg(target_os = "macos")]
mod mail;
mod policy;

mod shell;
#[cfg(target_os = "macos")]
use shell::DesktopEvent;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "--peer-mcp")
    {
        return Ok(agent::mcp_stdio()?);
    }
    shell::run()
}
