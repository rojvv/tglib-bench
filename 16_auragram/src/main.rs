use std::{env, fs, sync::Arc, time::Instant};

use anyhow::{Context, Result, bail, ensure};
use auragram::{
    Client, ClientParams, TransferOptions, account, channels, contacts, messages,
    storage::Storage,
    transfers,
    types::{self, InputPeer, ctor},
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

async fn channel_peer(client: &Arc<Client>, channel_id: i64) -> Result<InputPeer> {
    let input = types::InputChannel::InputChannel(ctor::InputChannel {
        channel_id,
        access_hash: 0,
    });
    channels::get_channels(client.clone(), vec![input]).await?;
    client
        .input_peer(-1_000_000_000_000 - channel_id)
        .context("Channel unavailable")
}

async fn destination(client: &Arc<Client>, id: i64) -> Result<InputPeer> {
    match id {
        1.. => Ok(InputPeer::InputPeerUser(ctor::InputPeerUser {
            user_id: id,
            access_hash: 0,
        })),
        -999_999_999_999..=-1 => Ok(InputPeer::InputPeerChat(ctor::InputPeerChat {
            chat_id: -id,
        })),
        ..=-1_000_000_000_001 => channel_peer(client, -1_000_000_000_000 - id).await,
        _ => bail!("Invalid CHAT_ID"),
    }
}

async fn transfer(
    client: &Arc<Client>,
    source: Source<'_>,
    id: i32,
    chat_id: i64,
) -> Result<(u64, [f64; 4])> {
    let peer = match source {
        Source::Username(name) => contacts::resolve_username(client.clone(), name)
            .await?
            .context("Username not found")?,
        Source::Channel(channel) => channel_peer(client, channel).await?,
    };
    let destination = destination(client, chat_id).await?;
    let messages = messages::get_messages_for_peer(client.clone(), peer, vec![id]).await?;
    let document = messages
        .iter()
        .filter_map(transfers::document_from_message)
        .find(|d| d.message_id == Some(id) && d.photo_thumb_size.is_none())
        .context("Message must contain a document")?;
    ensure!(document.size > 0, "Empty document");
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("file");

    let start = Instant::now();
    let file = transfers::download_sent_document(
        client.clone(),
        &document,
        &path,
        TransferOptions::default(),
    )
    .await?;
    let downloaded = start.elapsed().as_secs_f64();
    ensure!(
        file.size == document.size && fs::metadata(&path)?.len() == document.size,
        "Incomplete download"
    );

    let uploading = start.elapsed().as_secs_f64();
    let sent = transfers::send_document_to(
        client.clone(),
        &path,
        destination,
        "application/octet-stream".into(),
        String::new(),
        TransferOptions::default(),
    )
    .await?;
    let uploaded = start.elapsed().as_secs_f64();
    ensure!(sent.size == document.size, "Incomplete upload");
    Ok((document.size, [0.0, downloaded, uploading, uploaded]))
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
    let params = ClientParams::default();
    let version = params.app_version.clone();
    let client = Client::connect_bot(
        Arc::new(Storage::in_memory()?),
        api_id,
        api_hash,
        token,
        2,
        params,
    )
    .await?;

    let result = transfer(&client, source, id, chat_id).await;
    let logout = account::log_out(client).await;
    let (size, times) = result?;
    logout?;
    fs::write("results.json", json!([size, times, version]).to_string())?;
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
