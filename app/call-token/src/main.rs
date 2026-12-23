//! Gives people who are signed in on one Matrix server a ticket for a call.
//!
//! The app sends a proof that its server made for it (an OpenID token). This
//! service asks that server who the proof belongs to, and answers with a short
//! ticket for one LiveKit room. It keeps nothing and never sees a media key.
//!
//! Settings, all from the environment:
//! - `MATRIX_SERVER_NAME`, `MATRIX_URL`: the chat server, and where to reach it
//! - `LIVEKIT_URL`: where the app reaches LiveKit, starting with `wss://`
//! - `LIVEKIT_KEY`, `LIVEKIT_SECRET`: LiveKit's key pair
//! - `LISTEN`: default `127.0.0.1:8090`

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;

/// How long a ticket opens the door. Someone who is in stays in.
const VALID_FOR: u64 = 120;

struct Settings {
    server_name: String,
    matrix_url: String,
    livekit_url: String,
    key: String,
    secret: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct Proof {
    access_token: String,
    server: String,
}

#[derive(Deserialize)]
struct Ask {
    proof: Proof,
    device: String,
    call: String,
}

#[derive(Deserialize)]
struct Person {
    sub: String,
}

type Answer = Result<Json<Value>, (StatusCode, &'static str)>;

async fn ticket(State(settings): State<Arc<Settings>>, Json(ask): Json<Ask>) -> Answer {
    if ask.proof.server != settings.server_name {
        return Err((StatusCode::FORBIDDEN, "another server's account"));
    }
    let word = |text: &str| {
        text.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-+/=.".contains(&b))
    };
    if ask.call.len() != 43
        || !word(&ask.call)
        || ask.device.is_empty()
        || ask.device.len() > 255
        || !word(&ask.device)
    {
        return Err((StatusCode::BAD_REQUEST, "malformed"));
    }

    let person: Person = async {
        settings
            .http
            .get(format!(
                "{}/_matrix/federation/v1/openid/userinfo",
                settings.matrix_url
            ))
            .query(&[("access_token", &ask.proof.access_token)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }
    .await
    .map_err(|error: reqwest::Error| {
        // Without the address: it holds the proof.
        tracing::warn!("The proof wasn't accepted: {}", error.without_url());
        (StatusCode::UNAUTHORIZED, "proof not accepted")
    })?;
    // The server may only speak for its own people.
    if person.sub.split_once(':').map(|(_, server)| server) != Some(&settings.server_name) {
        return Err((StatusCode::UNAUTHORIZED, "proof not accepted"));
    }

    let identity = format!("{}|{}", person.sub, ask.device);
    let token = sign(&settings, &identity, &ask.call);
    Ok(Json(json!({ "url": settings.livekit_url, "token": token })))
}

fn sign(settings: &Settings, identity: &str, room: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let header = json!({ "alg": "HS256", "typ": "JWT" });
    let claims = json!({
        "iss": settings.key,
        "sub": identity,
        "nbf": now.saturating_sub(10),
        "exp": now + VALID_FOR,
        "video": {
            "room": room,
            "roomJoin": true,
            "canPublish": true,
            "canSubscribe": true,
            "canPublishData": false,
        },
    });
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let body = format!("{}.{}", part(&header), part(&claims));
    let mut mac = Hmac::<Sha256>::new_from_slice(settings.secret.as_bytes()).expect("any length");
    mac.update(body.as_bytes());
    format!(
        "{body}.{}",
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let setting = |name: &str| std::env::var(name).with_context(|| format!("{name} isn't set"));
    let settings = Settings {
        server_name: setting("MATRIX_SERVER_NAME")?,
        matrix_url: setting("MATRIX_URL")?.trim_end_matches('/').to_owned(),
        livekit_url: setting("LIVEKIT_URL")?,
        key: setting("LIVEKIT_KEY")?,
        secret: setting("LIVEKIT_SECRET")?,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
    };
    anyhow::ensure!(
        settings.secret.len() >= 32,
        "LIVEKIT_SECRET is shorter than 32 characters"
    );

    let app = Router::new()
        .route("/_nacre/call/ticket", post(ticket))
        .route("/healthz", get(|| async { "ok" }))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(Arc::new(settings));
    let address = std::env::var("LISTEN").unwrap_or_else(|_| "127.0.0.1:8090".to_owned());
    let listener = tokio::net::TcpListener::bind(&address).await?;
    tracing::info!("Listening on {address}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
