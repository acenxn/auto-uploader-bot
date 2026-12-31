use super::*;
use axum::{Json, extract::Path, routing::post};
use grammers_client::{Client, sender::SenderPool};
use grammers_session::storages::MemorySession;
use std::sync::Mutex;

#[tokio::test]
#[ignore = "requires TEST_MONGO"]
async fn pipeline() -> Result<()> {
    let db = mongodb::Client::with_uri_str(env::var("TEST_MONGO")?)
        .await?
        .database(&format!("test_{}", token()));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    let api = Router::new().route(
        "/botfixture/{method}",
        post(move |Path(method): Path<String>, Json(body): Json<Value>| {
            let log = log.clone();
            async move {
                log.lock().unwrap().push((method, body));
                Json(json!({"ok":true,"result":{"message_id":99}}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, api).await.unwrap();
    });
    let pool = SenderPool::new(Arc::new(MemorySession::default()), 1);
    let app = App {
        db: db.clone(),
        http: reqwest::Client::new(),
        user: Client::new(pool.handle),
        owner: 42,
        token: "fixture".into(),
        username: "fixture".into(),
        wake: Arc::new(Notify::new()),
        endpoint: Some(endpoint),
        peers: Default::default(),
    };
    let result = exercise(&app).await;
    db.drop().await?;
    server.abort();
    result?;
    let log = calls.lock().unwrap();
    assert_eq!(
        log.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
        ["sendMessage", "editMessageText", "copyMessage"]
    );
    assert_eq!(log.last().unwrap().1["chat_id"], 55);
    Ok(())
}

async fn exercise(app: &App) -> Result<()> {
    app.init().await?;
    app.set("global", "dumps", "-2").await?;
    app.set("global", "posters", "-3").await?;
    app.set("global", "tmdb", "false").await?;
    app.set("global", "paused", "true").await?;
    assert!(app.set("-2", "backup", "-2").await.is_err());
    app.enqueue(
        "interrupted",
        doc! {"kind":"release","state":"sending","name":"check"},
    )
    .await?;
    app.init().await?;
    assert_eq!(
        app.col("jobs")
            .count_documents(doc! {"state":"review"})
            .await?,
        1
    );
    let mut first = String::new();
    for (n, q) in ["720p", "1080p"].iter().enumerate() {
        let name = format!("River 2026 Tamil {q}.mkv");
        let update = json!({
            "chat":{"id":-2},"message_id":n+1,
            "video":{"file_name":name,"file_size":1048576,"file_unique_id":q}
        });
        app.channel_post(&update).await?;
        app.channel_post(&update).await?;
        let filter = doc! {"source":format!("-2/{q}")};
        assert_eq!(app.col("jobs").count_documents(filter.clone()).await?, 1);
        if n == 0 {
            assert!(!app.step().await?);
            app.set("global", "paused", "false").await?;
        }
        assert!(app.step().await?);
        let j = app.col("jobs").find_one(filter).await?.unwrap();
        assert_eq!(j.get_str("state")?, "published");
        if n == 0 {
            first = j.get_str("token")?.to_owned();
        }
    }
    assert_eq!(app.col("posts").count_documents(doc! {}).await?, 1);
    let post = app.col("posts").find_one(doc! {}).await?.unwrap();
    assert_eq!(post.get_array("items")?.len(), 2);
    app.command(55, &format!("/start {first}")).await?;
    Ok(())
}
