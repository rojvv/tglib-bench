//! With API_ID, API_HASH and BOT_TOKEN set, run EXPORT_AUTH_STRING=1 cargo run --release --locked once locally
//! Save the single output line as AUTH_STRING_16 in GitHub Actions and keep it out of logs
//! Benchmark runs use API_ID, AUTH_STRING, MESSAGE_LINK and CHAT_ID

use std::{env, fs, sync::Arc, time::Instant};

use anyhow::{Context, Result, bail, ensure};
use grammers_client::{
    Client, SenderPool,
    media::Media,
    message::InputMessage,
    session::{
        Session, SessionData,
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

// Keep only the authorized home DC and its key, using grammers' built-in server addresses
fn import_session(value: &str) -> Result<MemorySession> {
    let (dc, encoded) = value
        .trim()
        .split_once(':')
        .context("Invalid AUTH_STRING")?;
    let home_dc = dc.parse().context("Invalid AUTH_STRING DC")?;
    let mut data = SessionData {
        home_dc,
        ..Default::default()
    };
    let dc = data
        .dc_options
        .get_mut(&home_dc)
        .context("Unknown AUTH_STRING DC")?;
    let mut key = [0; 256];
    hex::decode_to_slice(encoded, &mut key)
        .map_err(|_| anyhow::anyhow!("Invalid AUTH_STRING key"))?;
    dc.auth_key = Some(key);
    Ok(data.into())
}

fn export_session(session: &MemorySession) -> Result<String> {
    let home_dc = session.home_dc_id()?;
    let key = session
        .dc_option(home_dc)?
        .and_then(|dc| dc.auth_key)
        .context("Missing home DC auth key")?;
    Ok(format!("{home_dc}:{}", hex::encode(key)))
}

fn connect(session: Arc<MemorySession>, api_id: i32) -> Client {
    let SenderPool { runner, handle, .. } = SenderPool::new(session, api_id);
    tokio::spawn(runner.run());
    Client::new(handle)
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
    if env::var("EXPORT_AUTH_STRING").as_deref() == Ok("1") {
        let token = required("BOT_TOKEN")?;
        let api_hash = required("API_HASH")?;
        let session = Arc::new(MemorySession::default());
        let client = connect(session.clone(), api_id);
        client.bot_sign_in(&token, &api_hash).await?;
        println!("{}", export_session(&session)?);
        client.disconnect();
        return Ok(());
    }

    let session = import_session(&required("AUTH_STRING")?)?;
    let link = required("MESSAGE_LINK")?;
    let (source, id) = parse_link(&link)?;
    let chat_id = required("CHAT_ID")?.parse::<i64>()?;
    ensure!(chat_id != 0, "Invalid CHAT_ID");
    let destination = PeerId::from_bot_api_dialog_id(chat_id).context("Invalid CHAT_ID")?;
    let client = connect(Arc::new(session), api_id);
    ensure!(
        client.get_me().await?.is_bot(),
        "AUTH_STRING must belong to a bot"
    );

    let result = transfer(&client, source, id, destination).await;
    client.disconnect();
    let (size, times) = result?;
    fs::write("results.json", json!([size, times, "0.12.0"]).to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_string_restores_the_authorized_dc_after_migration() -> Result<()> {
        let mut data = SessionData {
            home_dc: 4,
            ..Default::default()
        };
        data.dc_options.get_mut(&2).unwrap().auth_key = Some([1; 256]);
        let key = std::array::from_fn(|i| i as u8);
        data.dc_options.get_mut(&4).unwrap().auth_key = Some(key);

        let exported = export_session(&MemorySession::from(data))?;
        let session = import_session(&exported)?;
        assert_eq!(session.home_dc_id()?, 4);
        assert_eq!(session.dc_option(4)?.unwrap().auth_key, Some(key));
        assert!(session.dc_option(2)?.unwrap().auth_key.is_none());
        Ok(())
    }

    #[test]
    fn invalid_sessions_are_rejected() {
        assert!(export_session(&MemorySession::default()).is_err());
        for value in [
            "".into(),
            "4:00".into(),
            format!("4:{}", "xx".repeat(256)),
            format!("99:{}", "ab".repeat(256)),
        ] {
            assert!(import_session(&value).is_err());
        }
    }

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
