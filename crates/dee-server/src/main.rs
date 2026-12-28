#![forbid(unsafe_code)]

mod attachments;
mod business;
mod channels;
mod chat;
mod codex;
mod config;
mod execution;
mod history;
mod legacy;
mod materials;
mod notifications;
mod peers;
mod personal;
mod search;
mod tasks;
mod transport;
mod utility;
mod wechat;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if let [command, rest @ ..] = args.as_slice()
        && command.starts_with("--teams-self-chat-")
    {
        return channels::self_chat::cli(command, rest)
            .await
            .map_err(|e| e as Box<dyn std::error::Error>);
    }
    transport::serve().await
}
