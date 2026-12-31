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
//!
//! It belongs behind a web server that writes the visitor's address into the header
//! `X-Forwarded-For`, in place of whatever the visitor says there.

use std::{
    collections::HashMap,
    net::Ipv6Addr,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;

/// How long a ticket opens the door. Someone who is in stays in.
const VALID_FOR: u64 = 60;

/// Who a visitor is as long as nobody knows their name. With IPv6 each one has a whole network of
/// addresses, which begin the same.
fn visitor(headers: &HeaderMap) -> String {
    let said = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    match said.parse::<Ipv6Addr>() {
        Ok(address) if address.to_ipv4_mapped().is_none() => {
            format!("{:x?}", &address.segments()[..4])
        }
        _ => said.to_owned(),
    }
}

/// Who may ask how often: so many times at once, and then again each time `every` has passed.
struct Limit {
    at_once: u32,
    every: Duration,
    /// From when on each one has all of it again.
    rested: Mutex<HashMap<String, Instant>>,
}

impl Limit {
    fn new(at_once: u32, every: Duration) -> Self {
        Self {
            at_once,
            every,
            rested: Mutex::default(),
        }
    }

    fn allows(&self, who: &str, now: Instant) -> bool {
        let mut rested = self.rested.lock().unwrap_or_else(PoisonError::into_inner);
        if rested.len() >= 10_000 {
            rested.retain(|_, at| *at > now);
        }
        let next = rested.get(who).map_or(now, |at| now.max(*at)) + self.every;
        if next > now + self.every * self.at_once {
            return false;
        }
        rested.insert(who.to_owned(), next);
        true
    }
}

struct Settings {
    server_name: String,
    matrix_url: String,
    livekit_url: String,
    key: String,
    secret: String,
    http: reqwest::Client,
    /// Many people can share an address, so it may ask more often than a person.
    by_address: Limit,
    by_person: Limit,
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

async fn ticket(
    State(settings): State<Arc<Settings>>,
    headers: HeaderMap,
    Json(ask): Json<Ask>,
) -> Answer {
    const TOO_MANY: (StatusCode, &str) = (StatusCode::TOO_MANY_REQUESTS, "too many tickets");
    // Before Synapse has to look anything up.
    if !settings
        .by_address
        .allows(&visitor(&headers), Instant::now())
    {
        return Err(TOO_MANY);
    }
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
        let error = error.without_url();
        // It said no, or it said nothing: that is over in a moment, and nothing is wrong with the proof.
        if error
            .status()
            .is_some_and(|status| status.is_client_error())
        {
            tracing::warn!("The proof wasn't accepted: {error}");
            return (StatusCode::UNAUTHORIZED, "proof not accepted");
        }
        tracing::warn!("The chat server didn't say who asks: {error}");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "the chat server doesn't answer",
        )
    })?;
    // The server may only speak for its own people.
    if person.sub.split_once(':').map(|(_, server)| server) != Some(&settings.server_name) {
        return Err((StatusCode::UNAUTHORIZED, "proof not accepted"));
    }

    if !settings.by_person.allows(&person.sub, Instant::now()) {
        return Err(TOO_MANY);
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
            // Less than the app waits for the ticket.
            .timeout(Duration::from_secs(6))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        by_address: Limit::new(120, Duration::from_millis(500)),
        by_person: Limit::new(20, Duration::from_secs(3)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyone_has_a_limit_of_their_own() {
        let limit = Limit::new(3, Duration::from_secs(10));
        let start = Instant::now();
        let later = |seconds| start + Duration::from_secs(seconds);

        assert!((0..3).all(|_| limit.allows("ann", start)));
        assert!(!limit.allows("ann", start));
        assert!(limit.allows("ben", start));

        // One more each ten seconds, and never more than three at once.
        assert!(!limit.allows("ann", later(9)));
        assert!(limit.allows("ann", later(10)));
        assert!(!limit.allows("ann", later(10)));
        assert!((0..3).all(|_| limit.allows("ann", later(3600))));
        assert!(!limit.allows("ann", later(3600)));
    }

    #[test]
    fn a_network_of_ones_own_counts_as_one_visitor() {
        let name = |address: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", address.parse().unwrap());
            visitor(&headers)
        };
        assert_eq!(name("2001:db8:0:7::1"), name("2001:db8:0:7:a:b:c:d"));
        assert_eq!(name("2001:db8::1"), name("2001:db8:0:0:a::"));
        assert_ne!(name("2001:db8:0:7::1"), name("2001:db8:0:8::1"));
        assert_ne!(name("192.0.2.1"), name("192.0.2.2"));
        assert_ne!(name("::ffff:192.0.2.1"), name("::ffff:192.0.2.2"));
    }

    #[test]
    fn it_forgets_who_has_rested() {
        let limit = Limit::new(2, Duration::from_secs(1));
        let start = Instant::now();
        for one in 0..10_000 {
            assert!(limit.allows(&one.to_string(), start));
        }
        assert!(limit.allows("ann", start + Duration::from_secs(2)));
        assert_eq!(limit.rested.lock().unwrap().len(), 1);
    }
}
