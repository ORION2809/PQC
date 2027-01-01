//! Lets the interface run in a normal browser, for development and tests.
//!
//! In the real app the interface talks to the engine inside one process. Here
//! they talk over a WebSocket on this computer only. Every profile name
//! (`?profile=alice`) is a separate device with a folder of its own, and its
//! device secret is a plain file. **Never use this for real chats.**
//!
//!     nacre-bridge <folder for profiles> <folder with the built interface> [address]

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use anyhow::Context;
use axum::{
    Router,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use nacre_engine::{Engine, vault::random_secret};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast::error::RecvError, mpsc};

struct Bridge {
    profiles: PathBuf,
    address: String,
    engines: Mutex<HashMap<String, Engine>>,
}

#[derive(Deserialize)]
struct Which {
    profile: String,
}

#[derive(Deserialize)]
struct Call {
    id: u64,
    command: String,
    #[serde(default)]
    args: Value,
}

impl Bridge {
    async fn engine(&self, profile: &str) -> anyhow::Result<Engine> {
        let mut engines = self.engines.lock().await;
        if let Some(engine) = engines.get(profile) {
            return Ok(engine.clone());
        }
        let dir = self.profiles.join(profile);
        std::fs::create_dir_all(&dir)?;
        let file = dir.join("device-secret.dev");
        if !file.exists() {
            std::fs::write(&file, *random_secret())?;
        }
        let mut secret = random_secret();
        secret.copy_from_slice(&std::fs::read(&file)?);
        let engine = Engine::new(&dir, secret)?;
        engines.insert(profile.to_owned(), engine.clone());
        Ok(engine)
    }
}

async fn connect(
    State(bridge): State<Arc<Bridge>>,
    Query(Which { profile }): Query<Which>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    // A page from elsewhere in the same browser must not reach the engine.
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|origin| origin.to_str().ok());
    let allowed = [
        format!("http://{}", bridge.address),
        "http://127.0.0.1:5173".to_owned(),
    ];
    if !origin.is_some_and(|origin| allowed.iter().any(|one| one == origin)) {
        return (StatusCode::FORBIDDEN, "only from this computer's own page").into_response();
    }
    if profile.is_empty()
        || !profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return (StatusCode::BAD_REQUEST, "bad profile name").into_response();
    }
    match bridge.engine(&profile).await {
        Ok(engine) => upgrade
            .max_message_size(256 << 20)
            .max_frame_size(256 << 20)
            .on_upgrade(move |socket| serve(socket, engine)),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

/// If a test stands still, this says at what.
async fn late<T>(what: &str, work: impl Future<Output = T>) -> T {
    let mut work = std::pin::pin!(work);
    for seconds in [20, 60] {
        let wait = std::time::Duration::from_secs(seconds);
        if let Ok(done) = tokio::time::timeout(wait, &mut work).await {
            return done;
        }
        tracing::warn!("No answer yet: {what}");
    }
    work.await
}

async fn serve(socket: WebSocket, engine: Engine) {
    let (mut out, mut incoming) = socket.split();
    let (answers, mut queue) = mpsc::unbounded_channel::<Value>();
    let mut events = engine.events();

    let writer = tokio::spawn(async move {
        loop {
            let value = tokio::select! {
                answer = queue.recv() => match answer {
                    Some(answer) => answer,
                    None => return,
                },
                event = events.recv() => match event {
                    Ok(event) => json!(event),
                    // The interface loads everything again.
                    Err(RecvError::Lagged(_)) => json!({ "event": "app.missed_events", "data": {} }),
                    Err(RecvError::Closed) => return,
                },
            };
            let sent = out.send(Message::text(value.to_string()));
            if late("The page takes nothing", sent).await.is_err() {
                return;
            }
        }
    });

    while let Some(Ok(message)) = incoming.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(Call { id, command, args }) = serde_json::from_str(&text) else {
            continue;
        };
        let (engine, answers) = (engine.clone(), answers.clone());
        tokio::spawn(async move {
            let answer = late(&command, engine.dispatch(&command, args)).await;
            let answer = match answer {
                Ok(value) => json!({ "id": id, "ok": value }),
                Err(error) => json!({ "id": id, "error": error }),
            };
            let _ = answers.send(answer);
        });
    }
    writer.abort();
}

fn main() -> anyhow::Result<()> {
    // As much room as in the app itself.
    let work = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(nacre_engine::STACK)
        .build()?;
    work.block_on(listen())
}

async fn listen() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "warn,matrix_sdk::http_client=off,matrix_sdk::latest_events=off".into()
            }),
        )
        .init();
    let mut args = std::env::args().skip(1);
    let usage = "usage: nacre-bridge <profiles> <interface> [address]";
    let profiles = PathBuf::from(args.next().context(usage)?);
    let interface = PathBuf::from(args.next().context(usage)?);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:4173".to_owned());
    anyhow::ensure!(
        address.starts_with("127.0.0.1:"),
        "the bridge only listens on this computer"
    );

    // To see what the app does where somebody opens the connection on the way.
    if std::env::var_os("NACRE_ONLY_KNOWN_ISSUERS").is_none() {
        Engine::take_system_issuers_in_tests();
    }
    let bridge = Arc::new(Bridge {
        profiles,
        address: address.clone(),
        engines: Default::default(),
    });
    let app = Router::new()
        .route("/engine", get(connect))
        .with_state(bridge)
        .fallback_service(tower_http::services::ServeDir::new(interface));
    let listener = tokio::net::TcpListener::bind(&address).await?;
    println!("Development bridge on http://{address}/?profile=alice");
    axum::serve(listener, app).await?;
    Ok(())
}
