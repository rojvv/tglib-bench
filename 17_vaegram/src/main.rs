//! With API_ID, API_HASH and BOT_TOKEN set, `EXPORT_AUTH_STRING=1 cargo run --release --locked` prints AUTH_STRING_17.
//! The benchmark reads API_ID, API_HASH, AUTH_STRING, MESSAGE_LINK and CHAT_ID.

use std::path::Path;
use std::time::Instant;

use serde_json::json;
use vaegram::types::Message;
use vaegram::{Client, Result};

fn env(key: &str) -> String {
    std::env::var(key).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| panic!("{key} not set"))
}

/// The message behind `https://t.me/<username>/<id>` or `https://t.me/c/<channel>/<id>`.
async fn source(app: &Client, link: &str) -> Result<Message> {
    let (chat, id) = link.trim_end_matches('/').rsplit_once('/').expect("Invalid MESSAGE_LINK");
    let ids = [id.parse().expect("Invalid message ID")];
    let messages = match chat.rsplit_once("/c/") {
        Some((_, channel)) => {
            let channel: i64 = channel.parse().expect("Invalid channel ID");
            app.get_messages(-1_000_000_000_000 - channel, &ids).await?
        }
        None => app.get_messages(chat.rsplit('/').next().expect("Invalid MESSAGE_LINK"), &ids).await?,
    };
    Ok(messages.into_iter().flatten().next().expect("Message not found"))
}

#[tokio::main]
async fn main() -> Result<()> {
    let api_id = env("API_ID").parse().expect("Invalid API_ID");
    let client = Client::builder("bench", api_id, env("API_HASH")).in_memory().no_updates();
    if std::env::var("EXPORT_AUTH_STRING").is_ok_and(|v| v == "1") {
        let app = client.bot_token(env("BOT_TOKEN")).start().await?;
        println!("{}", app.export_session_string());
        return Ok(());
    }

    let app = client.session_string(env("AUTH_STRING")).start().await?;
    let message = source(&app, &env("MESSAGE_LINK")).await?;
    let size = message.document().expect("The message has no document").file_size;
    let chat_id: i64 = env("CHAT_ID").parse().expect("Invalid CHAT_ID");
    let path = Path::new("downloads/file");

    let start = Instant::now();
    message.download().save(path).await?;
    let downloaded = start.elapsed().as_secs_f64();
    assert_eq!(std::fs::metadata(path)?.len(), size as u64, "Incomplete download");

    let uploading = start.elapsed().as_secs_f64();
    app.send_document(chat_id, path).await?;
    let uploaded = start.elapsed().as_secs_f64();

    std::fs::write("results.json", json!([size, [0.0, downloaded, uploading, uploaded], "0.5.1"]).to_string())?;
    Ok(())
}
