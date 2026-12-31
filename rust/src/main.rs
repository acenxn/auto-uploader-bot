mod config;
mod controls;
mod engine;
#[cfg(test)]
mod integration;
mod release;
mod telegram;

use anyhow::{Context, Result, bail, ensure};
use axum::{Router, http::StatusCode, routing::get};
use config::Config;
use futures_util::TryStreamExt;
use mongodb::{
    Collection, Database, IndexModel,
    bson::{self, Bson, Document, doc, oid::ObjectId},
    options::IndexOptions,
};
use release::Meta;
use serde_json::{Value, json};
use std::{
    env,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Notify, time::sleep};

#[derive(Clone)]
struct App {
    db: Database,
    http: reqwest::Client,
    user: grammers_client::Client,
    peers: telegram::Peers,
    owner: i64,
    #[cfg(test)]
    endpoint: Option<String>,
    token: String,
    username: String,
    wake: Arc<Notify>,
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn number(v: &Bson) -> Result<i64> {
    match v {
        Bson::Int32(v) => Ok(i64::from(*v)),
        Bson::Int64(v) => Ok(*v),
        _ => bail!("Expected integer"),
    }
}

fn int(d: &Document, key: &str) -> Result<i64> {
    number(d.get(key).context("Missing integer")?)
}

impl App {
    fn col(&self, name: &str) -> Collection<Document> {
        self.db.collection(name)
    }

    async fn init(&self) -> Result<()> {
        for (name, keys, unique) in [
            ("jobs", doc! {"source":1}, true),
            ("jobs", doc! {"state":1,"created":1}, false),
            ("posts", doc! {"key":1}, true),
            ("jobs", doc! {"token":1}, false),
            ("posts", doc! {"token":1}, false),
            ("expiry", doc! {"due":1}, false),
        ] {
            let mut model = IndexModel::builder().keys(keys).build();
            if unique {
                model.options = Some(IndexOptions::builder().unique(true).build());
            }
            self.col(name).create_index(model).await?;
        }
        self.col("jobs")
            .update_many(
                doc! {"state":"sending"},
                doc! {"$set":{
                    "state":"review","reason":"Interrupted send. Check Telegram before retry."
                }},
            )
            .await?;
        self.col("posts")
            .update_many(doc! {"sending":true}, doc! {"$set":{"uncertain":true}})
            .await?;
        Ok(())
    }

    async fn healthy(&self) -> bool {
        self.db.run_command(doc! {"ping":1}).await.is_ok()
            && self.user.get_me().await.is_ok()
            && self.api("getMe", json!({})).await.is_ok()
    }

    async fn status(&self, source: &str, ok: bool) -> Result<()> {
        let col = self.col("source_errors");
        if ok {
            col.delete_one(doc! {"_id":source}).await?;
        } else {
            col.update_one(doc! {"_id":source}, doc! {"$set":{"at":now()}})
                .upsert(true)
                .await?;
        }
        Ok(())
    }

    async fn feeds(&self) {
        loop {
            let mut interval = 30;
            if let Ok(c) = self.config(0).await {
                interval = c.interval as u64;
                if !c.paused {
                    for (site, base) in [("tmv", &c.tmv), ("tbl", &c.tbl)] {
                        let ok =
                            base.is_empty() || release::poll(self, &c, site, base).await.is_ok();
                        let _ = self.status(site, ok).await;
                    }
                }
            }
            tokio::select! {
                _ = sleep(Duration::from_secs(interval)) => {},
                _ = self.wake.notified() => {},
            }
        }
    }

    async fn worker(&self) {
        loop {
            let delay = match self.step().await {
                Ok(true) => 500,
                Ok(false) => 1000,
                Err(_) => {
                    eprintln!("Queue operation failed");
                    5000
                }
            };
            sleep(Duration::from_millis(delay)).await;
        }
    }

    async fn history(&self) {
        loop {
            if let Ok(c) = self.config(0).await {
                for chat in c.dumps {
                    let ok = self.catch_up(chat).await.is_ok();
                    let _ = self.status(&chat.to_string(), ok).await;
                }
            }
            if self.expire().await.is_err() {
                eprintln!("Expiry check failed");
            }
            sleep(Duration::from_secs(10)).await;
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    let login = env::args().nth(1).as_deref() == Some("login");
    let user = telegram::connect(login).await?;
    if login {
        return Ok(());
    }
    let mongo = mongodb::Client::with_uri_str(env::var("DATABASE_URL")?).await?;
    let mut app = App {
        #[cfg(test)]
        endpoint: None,
        db: mongo.database(&env::var("DATABASE_NAME").unwrap_or_else(|_| "autoposter".into())),
        http: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(35))
            .build()?,
        peers: Default::default(),
        user,
        owner: env::var("OWNER_ID")?.parse()?,
        token: env::var("BOT_TOKEN")?,
        username: String::new(),
        wake: Arc::new(Notify::new()),
    };
    ensure!(app.owner > 0);
    app.username = app.api("getMe", json!({})).await?["username"]
        .as_str()
        .context("Bot username")?
        .to_owned();
    let port: u16 = env::var("PORT").unwrap_or_else(|_| "3000".into()).parse()?;
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await?;
    app.config(0).await?;
    app.init().await?;
    let health = app.clone();
    let router = Router::new().route(
        "/health",
        get(move || {
            let app = health.clone();
            async move {
                let ok = tokio::time::timeout(Duration::from_secs(7), app.healthy())
                    .await
                    .unwrap_or(false);
                (
                    if ok {
                        StatusCode::OK
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    },
                    axum::Json(json!({"connected":ok})),
                )
            }
        }),
    );
    tokio::select! {
        res = axum::serve(listener,router).into_future() => res?,
        _ = app.feeds() => {},
        _ = app.history() => {},
        _ = app.worker() => {},
        _ = app.updates() => {},
        _ = tokio::signal::ctrl_c() => {},
    }
    Ok(())
}
