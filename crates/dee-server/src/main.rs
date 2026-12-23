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
    transport::serve().await
}
