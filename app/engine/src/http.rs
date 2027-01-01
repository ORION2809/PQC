//! The connection to the server.

use std::{
    error::Error as StdError,
    path::Path,
    sync::{
        RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use matrix_sdk::reqwest::{Certificate, Client, ClientBuilder, redirect, tls};
use url::Url;

/// The settings that the SDK would use, with two differences.
///
/// Whatever began with https doesn't go on without it.
///
/// The app brings the list of issuers that browsers use. With the system's own,
/// whoever put a certificate on the device could read along: an employer, a
/// virus scanner, a state. They'd get the password, and could sign the device
/// out, and then it deletes its chats. That needs the user's word, see
/// [`is_read_along`].
fn builder(system_issuers: bool) -> ClientBuilder {
    let builder = Client::builder()
        .user_agent("Nacre")
        .tls_version_min(tls::Version::TLS_1_2)
        .timeout(Duration::from_secs(30))
        // In a tunnel nothing answers at all, and when it ends, this one would still wait.
        .connect_timeout(Duration::from_secs(15))
        .redirect(redirect::Policy::custom(|to| {
            if to.previous().len() > 10 {
                to.error("too many redirects")
            } else if stays_safe(to.previous(), to.url()) {
                to.follow()
            } else {
                to.error("the server leads away from https")
            }
        }))
        // Notices a dead connection, for example after moving from Wi-Fi to
        // mobile data.
        .http2_keep_alive_interval(Duration::from_secs(10))
        .http2_keep_alive_timeout(Duration::from_secs(5))
        .http2_keep_alive_while_idle(true);
    if system_issuers {
        return builder;
    }
    builder.tls_certs_only(
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .filter_map(|der| Certificate::from_der(der).ok()),
    )
}

/// The server for which the user said so, as they typed it. A file of this name remembers it until they sign out.
static ALLOWED: RwLock<Option<String>> = RwLock::new(None);
const ALLOWED_FILE: &str = "system-issuers";
/// The servers of the tests have issuers of their own.
static IN_TESTS: AtomicBool = AtomicBool::new(false);

/// Android would need a Java helper for that, and nobody is asked there.
const CAN_ASK_SYSTEM: bool = !cfg!(target_os = "android");

pub(crate) fn take_system_issuers_in_tests() {
    IN_TESTS.store(true, Ordering::Relaxed);
}

pub(crate) fn recall_choice(dir: &Path) {
    let allowed = std::fs::read_to_string(dir.join(ALLOWED_FILE)).ok();
    *ALLOWED.write().expect("not poisoned") = allowed.filter(|_| CAN_ASK_SYSTEM);
}

pub(crate) fn choose(dir: &Path, server: Option<&str>) -> std::io::Result<()> {
    let file = dir.join(ALLOWED_FILE);
    let server = server.map(str::trim).filter(|_| CAN_ASK_SYSTEM);
    if let Some(server) = server {
        std::fs::write(file, server)?;
    } else if let Err(error) = std::fs::remove_file(file)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error);
    }
    *ALLOWED.write().expect("not poisoned") = server.map(ToOwned::to_owned);
    Ok(())
}

pub(crate) fn chosen() -> Option<String> {
    ALLOWED.read().expect("not poisoned").clone()
}

pub(crate) fn is_chosen(server: &str) -> bool {
    chosen().is_some_and(|chosen| chosen == server.trim())
}

/// Whether the user lets somebody on the way open the connection.
pub(crate) fn may_be_read_along() -> bool {
    chosen().is_some()
}

/// Whether something between here and this server opens the connection, and only the system thinks that it may.
pub(crate) async fn is_read_along(server: &Url) -> bool {
    if !CAN_ASK_SYSTEM || may_be_read_along() || server.scheme() != "https" {
        return false;
    }
    let Err(error) = strict_client().get(server.clone()).send().await else {
        return false;
    };
    if !is_about_the_certificate(&error) {
        return false;
    }
    let system = builder(true).build().expect("the TLS library works");
    system.get(server.clone()).send().await.is_ok()
}

/// The same for an address that somebody typed, and for the one where that leads.
pub(crate) async fn is_read_along_to(typed: &Url) -> bool {
    if is_read_along(typed).await {
        return true;
    }
    let Ok(page) = typed.join("/.well-known/matrix/client") else {
        return false;
    };
    let said = async { strict_client().get(page).send().await?.text().await };
    let said: serde_json::Value = match said.await {
        Ok(said) => serde_json::from_str(&said).unwrap_or_default(),
        Err(_) => return false,
    };
    let there = said["m.homeserver"]["base_url"].as_str();
    match there.and_then(|there| Url::parse(there).ok()) {
        Some(there) => is_read_along(&there).await,
        None => false,
    }
}

/// Whether the server's certificate is over or begins later, going by the date of this device. Mostly it's the
/// date that is wrong.
pub(crate) async fn is_out_of_date(server: &Url) -> bool {
    if server.scheme() != "https" {
        return false;
    }
    let Err(error) = strict_client().get(server.clone()).send().await else {
        return false;
    };
    let mut next: Option<&dyn StdError> = Some(&error);
    while let Some(error) = next {
        let words = error.to_string();
        if words.contains("certificate expired") || words.contains("certificate not valid yet") {
            return true;
        }
        next = error.source();
    }
    false
}

fn is_about_the_certificate(error: &dyn StdError) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        if error.to_string().contains("invalid peer certificate") {
            return true;
        }
        next = error.source();
    }
    false
}

fn stays_safe(before: &[Url], next: &Url) -> bool {
    next.scheme() == "https" || before.iter().all(|url| url.scheme() != "https")
}

/// Is this computer the server? Then there's no way to it that needs encryption.
pub(crate) fn is_local(server: &Url) -> bool {
    matches!(
        server.host_str(),
        Some("localhost" | "127.0.0.1" | "10.0.2.2")
    )
}

pub(crate) fn client() -> Client {
    let system = may_be_read_along() || IN_TESTS.load(Ordering::Relaxed);
    builder(system).build().expect("the TLS library works")
}

/// For what nobody on the way may decide, whatever the user said.
pub(crate) fn strict_client() -> Client {
    let system = IN_TESTS.load(Ordering::Relaxed);
    builder(system).build().expect("the TLS library works")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_is_never_left() {
        let url = |url: &str| Url::parse(url).unwrap();
        let safe = url("https://chat.example.org");
        let open = url("http://chat.example.org");
        let here = url("http://127.0.0.1:8008");
        assert!(stays_safe(std::slice::from_ref(&safe), &safe));
        assert!(!stays_safe(std::slice::from_ref(&safe), &open));
        assert!(!stays_safe(&[safe.clone(), safe.clone()], &here));
        assert!(!stays_safe(&[safe.clone(), open.clone()], &open));
        assert!(stays_safe(std::slice::from_ref(&here), &here));
    }
}
