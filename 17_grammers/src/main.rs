use std::{env, fs, sync::Arc, time::Instant};

use anyhow::{Context, Result, bail, ensure};
use grammers_client::{
    Client, SenderPool,
    media::Media,
    message::InputMessage,
    session::{
        storages::MemorySession,
        types::{PeerId, PeerKind, PeerRef},
    },
};
use serde_json::json;

#[derive(Debug, PartialEq)]
enum Source<'a> {
    Username(&'a str),
    Channel(i64),
}

fn parse_link(link: &str) -> Result<(Source<'_>, i32)> {
    let url = link
        .strip_prefix("https://")
        .or_else(|| link.strip_prefix("http://"))
        .context("Expected an HTTP(S) message link")?;
    let (host, path) = url.split_once('/').context("Missing message path")?;
    ensure!(
        matches!(host, "t.me" | "telegram.me"),
        "Expected a Telegram message link"
    );
    let path = path.split(['?', '#']).next().unwrap().trim_end_matches('/');
    let (peer, id) = path.rsplit_once('/').context("Missing message ID")?;
    let id = id.parse::<i32>().context("Invalid message ID")?;
    ensure!(id > 0, "Invalid message ID");
    if let Some(raw) = peer.strip_prefix("c/") {
        let channel = raw.parse::<i64>().context("Invalid channel ID")?;
        ensure!(
            (1..=3_000_000_000_000).contains(&channel),
            "Invalid channel ID"
        );
        Ok((Source::Channel(channel), id))
    } else {
        ensure!(
            !peer.is_empty()
                && !matches!(peer, "c" | "joinchat" | "s")
                && peer.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "Expected /username/id or /c/channel/id"
        );
        Ok((Source::Username(peer), id))
    }
}

fn required(key: &str) -> Result<String> {
    env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .with_context(|| format!("{key} not set"))
}

async fn bot_peer(client: &Client, id: PeerId) -> Result<PeerRef> {
    let peer = id.to_ambient_ref();
    if id.kind() == PeerKind::Channel {
        return client
            .resolve_peer(peer)
            .await?
            .to_ref()
            .await
            .map_err(anyhow::Error::from_boxed)?
            .context("Channel unavailable");
    }
    Ok(peer)
}

async fn transfer(
    client: &Client,
    source: Source<'_>,
    id: i32,
    destination: PeerId,
) -> Result<(u64, [f64; 4])> {
    let peer = match source {
        Source::Username(name) => client
            .resolve_username(name)
            .await?
            .context("Username not found")?
            .to_ref()
            .await
            .map_err(anyhow::Error::from_boxed)?
            .context("Source unavailable")?,
        Source::Channel(channel) => {
            bot_peer(
                client,
                PeerId::channel(channel).context("Invalid channel ID")?,
            )
            .await?
        }
    };
    let destination = bot_peer(client, destination).await?;
    let message = client
        .get_messages_by_id(peer, &[id])
        .await?
        .pop()
        .flatten()
        .context("Message not found")?;
    let Some(Media::Document(document)) = message.media() else {
        bail!("Message must contain a document")
    };
    let size = document.size().context("Document size unavailable")? as u64;
    ensure!(size > 0, "Empty document");
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("file");

    let start = Instant::now();
    client.download_media(&document, &path).await?;
    let downloaded = start.elapsed().as_secs_f64();
    ensure!(fs::metadata(&path)?.len() == size, "Incomplete download");

    let uploading = start.elapsed().as_secs_f64();
    let file = client.upload_file(&path).await?;
    client
        .send_message(destination, InputMessage::new().document(file))
        .await?;
    let uploaded = start.elapsed().as_secs_f64();
    Ok((size, [0.0, downloaded, uploading, uploaded]))
}

#[tokio::main]
async fn main() -> Result<()> {
    let api_id = required("API_ID")?.parse::<i32>()?;
    ensure!(api_id > 0, "Invalid API_ID");
    let api_hash = required("API_HASH")?;
    let token = required("BOT_TOKEN")?;
    let link = required("MESSAGE_LINK")?;
    let (source, id) = parse_link(&link)?;
    let chat_id = required("CHAT_ID")?.parse::<i64>()?;
    ensure!(chat_id != 0, "Invalid CHAT_ID");
    let destination = PeerId::from_bot_api_dialog_id(chat_id).context("Invalid CHAT_ID")?;
    let SenderPool { runner, handle, .. } =
        SenderPool::new(Arc::new(MemorySession::default()), api_id);
    let client = Client::new(handle);
    let _runner = tokio::spawn(runner.run());
    client.bot_sign_in(&token, &api_hash).await?;

    let result = transfer(&client, source, id, destination).await;
    let logout = client.sign_out().await;
    client.disconnect();
    let (size, times) = result?;
    logout?;
    fs::write("results.json", json!([size, times, "0.12.0"]).to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_and_private_links() {
        assert_eq!(
            parse_link("https://t.me/bench_1/27?single").unwrap(),
            (Source::Username("bench_1"), 27)
        );
        assert_eq!(
            parse_link("http://telegram.me/c/2345678901/42/").unwrap(),
            (Source::Channel(2345678901), 42)
        );
    }

    #[test]
    fn invalid_links() {
        for link in [
            "https://example.org/foo/1",
            "https://t.me/c/123",
            "https://t.me/c/0/1",
            "https://t.me/c/9223372036854775807/1",
            "https://t.me/c/1/-2",
            "https://t.me/foo/0",
            "https://t.me/foo/1/2",
            "https://t.me/joinchat/invite",
        ] {
            assert!(parse_link(link).is_err());
        }
    }
}
