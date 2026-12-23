use std::{env, io, path::PathBuf};
use tokio::{net::TcpListener, signal};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let host = env::var("WEB_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = env::var("WEB_PORT")
        .unwrap_or_else(|_| "8080".into())
        .parse::<u16>()
        .map_err(|_| "Invalid WEB_PORT")?;
    let origin = env::var("API_ORIGIN").unwrap_or_else(|_| "http://127.0.0.1:3000".into());
    let root = env::var_os("DEE_WEB_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("apps/web/dist"))
        .canonicalize()?;
    if !root.is_dir() {
        return Err("Invalid Web directory".into());
    }
    let app = dee_web::gateway(root, &origin)?;
    let listener = TcpListener::bind((host.as_str(), port)).await?;
    println!("Web listening on http://{}", listener.local_addr()?);
    tokio::select! {
        result = axum::serve(listener, app) => result?,
        result = shutdown() => result?,
    }
    Ok(())
}

#[cfg(unix)]
async fn shutdown() -> io::Result<()> {
    use signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn shutdown() -> io::Result<()> {
    signal::ctrl_c().await
}
