#![forbid(unsafe_code)]

mod api;
mod auth;
mod bootstrap;
mod business;
mod channels;
mod clock;
mod config;
mod conversations;
mod history;
mod legacy;
mod materials;
mod notifications;
mod peers;
mod personal;
mod runtime;
mod state;
mod tasks;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if let [command, rest @ ..] = args.as_slice()
        && command.starts_with("--teams-self-chat-")
    {
        return channels::teams::self_chat::cli(command, rest)
            .await
            .map_err(|e| e as Box<dyn std::error::Error>);
    }
    bootstrap::serve(&args).await
}
