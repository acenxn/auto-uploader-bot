use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use grammers_client::{Client, SignInError, media::Media, sender::SenderPool};
use grammers_session::{storages::SqliteSession, types::PeerRef};

pub async fn connect(login: bool) -> Result<Client> {
    let file = env::var("SESSION_PATH").unwrap_or_else(|_| "user.sqlite".into());
    let session = Arc::new(SqliteSession::open(file).await?);
    let pool = SenderPool::new(session, env::var("API_ID")?.parse()?);
    let client = Client::new(pool.handle);
    tokio::spawn(pool.runner.run());
    if !client.is_authorized().await? {
        ensure!(login, "Run autoposter login first");
        let phone = rpassword::prompt_password("Phone including country code: ")?;
        let token = client
            .request_login_code(phone.trim(), &env::var("API_HASH")?)
            .await?;
        let code = rpassword::prompt_password("Telegram code: ")?;
        match client.sign_in(&token, code.trim()).await {
            Ok(_) => {}
            Err(SignInError::PasswordRequired(t)) => {
                client
                    .check_password(t, rpassword::prompt_password("Two-step password: ")?)
                    .await?;
            }
            Err(_) => bail!("Telegram sign-in failed"),
        }
    }
    ensure!(
        !client.get_me().await?.is_bot(),
        "Expected a Telegram user session"
    );
    Ok(client)
}

// WZGram document unique IDs encode the document type and little-endian ID
// with run-length encoded zero bytes and unpadded URL-safe base64.
fn document_key(id: i64) -> String {
    let mut bytes = vec![];
    let mut zeros = 0;
    for b in 2_i32.to_le_bytes().into_iter().chain(id.to_le_bytes()) {
        if b == 0 {
            zeros += 1;
            continue;
        }
        if zeros != 0 {
            bytes.extend([0, zeros]);
            zeros = 0;
        }
        bytes.push(b);
    }
    if zeros != 0 {
        bytes.extend([0, zeros]);
    }
    URL_SAFE_NO_PAD.encode(bytes)
}

type PeerCache = std::collections::HashMap<i64, (PeerRef, std::time::Instant)>;
#[derive(Clone, Default)]
pub struct Peers(Arc<tokio::sync::Mutex<PeerCache>>);

struct Upload<'a> {
    chat: i64,
    id: i64,
    unique: &'a str,
    name: &'a str,
    caption: &'a str,
    bytes: u64,
}

impl App {
    pub async fn channel_post(&self, msg: &Value) -> Result<()> {
        let Some(file) = msg.get("video").or_else(|| msg.get("document")) else {
            return Ok(());
        };
        let chat = msg["chat"]["id"].as_i64().context("Missing chat")?;
        if !self.config(0).await?.dumps.contains(&chat) {
            return Ok(());
        }
        self.ingest(Upload {
            chat,
            id: msg["message_id"].as_i64().context("Missing message")?,
            unique: file["file_unique_id"].as_str().context("Missing file ID")?,
            name: file["file_name"].as_str().unwrap_or(""),
            caption: msg["caption"].as_str().unwrap_or(""),
            bytes: file["file_size"].as_u64().unwrap_or(0),
        })
        .await
    }

    async fn ingest(&self, media: Upload<'_>) -> Result<()> {
        let name = if media.name.is_empty() {
            media.caption.lines().next().unwrap_or("")
        } else {
            media.name
        };
        let lower = name.to_lowercase();
        if [".torrent", ".jpg", ".png", ".srt", ".nfo"]
            .iter()
            .any(|e| lower.ends_with(e))
        {
            return Ok(());
        }
        let size = format!("{:.1} MiB", media.bytes as f64 / 1048576.0);
        let data = doc! {
            "kind": "file", "chat": media.chat, "message": media.id, "size": size,
            "name": name, "meta": bson::to_document(&Meta::parse(name, media.caption))?,
            "state": "ready",
        };
        let source = format!("{}/{}", media.chat, media.unique);
        self.enqueue(&source, data).await?;
        Ok(())
    }

    pub async fn api(&self, method: &str, data: Value) -> Result<Value> {
        let base = "https://api.telegram.org";
        #[cfg(test)]
        let base = self.endpoint.as_deref().unwrap_or(base);
        let url = format!("{base}/bot{}/{method}", self.token);
        let response: Value = self
            .http
            .post(url)
            .json(&data)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .json()
            .await
            .map_err(reqwest::Error::without_url)?;
        if response["ok"] != true {
            if method.starts_with("editMessage")
                && response["description"]
                    .as_str()
                    .is_some_and(|s| s.contains("message is not modified"))
            {
                return Ok(Value::Null);
            }
            if let Some(wait) = response["parameters"]["retry_after"].as_i64() {
                return Err(anyhow::Error::new(Retry(wait)));
            }
            bail!("Telegram rejected {method}");
        }
        Ok(response["result"].clone())
    }

    pub async fn send(&self, chat: i64, text: &str) -> Result<()> {
        self.api(
            "sendMessage",
            json!({"chat_id":chat,"text":text.chars().take(3800).collect::<String>(),
            "disable_web_page_preview":true}),
        )
        .await?;
        Ok(())
    }

    pub async fn notify(&self, text: &str) {
        if self.send(self.owner, text).await.is_err() {
            eprintln!("Owner notification failed");
        }
    }

    pub async fn copy(&self, dest: i64, chat: i64, mid: i64, caption: &str) -> Result<i64> {
        self.api(
            "copyMessage",
            json!({"chat_id":dest,"from_chat_id":chat,"message_id":mid,
            "caption":caption}),
        )
        .await?["message_id"]
            .as_i64()
            .context("Missing copy ID")
    }

    async fn peer(&self, chat: i64) -> Result<PeerRef> {
        let mut peers = self.peers.0.lock().await;
        peers.retain(|_, (_, seen)| seen.elapsed() < Duration::from_secs(900));
        if let Some((peer, _)) = peers.get(&chat) {
            return Ok(*peer);
        }
        let mut dialogs = self.user.iter_dialogs();
        while let Some(dialog) = dialogs.next().await? {
            if let Some(id) = dialog.peer_id().bot_api_dialog_id() {
                peers.insert(id, (dialog.peer_ref(), std::time::Instant::now()));
                if id == chat {
                    return Ok(dialog.peer_ref());
                }
            }
        }
        bail!("Chat unavailable")
    }

    pub async fn dispatch(&self, group: i64, command: &str) -> Result<i32> {
        let peer = self.peer(group).await?;
        Ok(self.user.send_message(peer, command).await?.id())
    }

    pub async fn catch_up(&self, chat: i64) -> Result<()> {
        let offsets = self.col("offsets");
        let cursor = offsets.find_one(doc! {"_id":chat}).await?;
        let last = cursor
            .as_ref()
            .map(|c| int(c, "last"))
            .transpose()?
            .unwrap_or(0);
        let mut high = last;
        let mut history = self.user.iter_messages(self.peer(chat).await?);
        let mut left = if cursor.is_none() { 25 } else { usize::MAX };
        while left > 0 {
            let Some(msg) = history.next().await? else {
                break;
            };
            let id = i64::from(msg.id());
            if id <= last {
                break;
            }
            high = high.max(id);
            left -= 1;
            let Some(Media::Document(file)) = msg.media() else {
                continue;
            };
            let media = Upload {
                chat,
                id,
                unique: &document_key(file.id()),
                name: file.name().unwrap_or(""),
                caption: msg.text(),
                bytes: file.size().unwrap_or(0) as u64,
            };
            self.ingest(media).await?;
        }
        offsets
            .update_one(doc! {"_id":chat}, doc! {"$max":{"last":high}})
            .upsert(true)
            .await?;
        Ok(())
    }

    pub async fn expire(&self) -> Result<()> {
        let col = self.col("expiry");
        let mut cursor = col.find(doc! {"due":{"$lte":now()}}).limit(50).await?;
        while let Some(d) = cursor.try_next().await? {
            let key = doc! {"_id":d.get_object_id("_id")?};
            if self
                .api(
                    "deleteMessage",
                    json!({"chat_id":int(&d,"chat")?,"message_id":int(&d,"message")?}),
                )
                .await
                .is_ok()
            {
                col.delete_one(key).await?;
            } else {
                col.update_one(key, doc! {"$set":{"due":now()+300.0}})
                    .await?;
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Retry(pub i64);
impl std::fmt::Display for Retry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rate limited")
    }
}
impl std::error::Error for Retry {}
