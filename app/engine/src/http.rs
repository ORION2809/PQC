//! The connection to the server.

use std::{
    error::Error as StdError,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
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

/// The user said so, and a file of this name remembers it until they sign out.
static ALLOWED: AtomicBool = AtomicBool::new(false);
const ALLOWED_FILE: &str = "system-issuers";
/// The servers of the tests have issuers of their own.
static IN_TESTS: AtomicBool = AtomicBool::new(false);

/// Android would need a Java helper for that, and nobody is asked there.
const CAN_ASK_SYSTEM: bool = !cfg!(target_os = "android");

pub(crate) fn take_system_issuers_in_tests() {
    IN_TESTS.store(true, Ordering::Relaxed);
}

pub(crate) fn recall_choice(dir: &Path) {
    let allowed = CAN_ASK_SYSTEM && dir.join(ALLOWED_FILE).exists();
    ALLOWED.store(allowed, Ordering::Relaxed);
}

pub(crate) fn choose(dir: &Path, allowed: bool) -> std::io::Result<()> {
    let file = dir.join(ALLOWED_FILE);
    if allowed {
        std::fs::write(file, "")?;
    } else if let Err(error) = std::fs::remove_file(file)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error);
    }
    ALLOWED.store(allowed && CAN_ASK_SYSTEM, Ordering::Relaxed);
    Ok(())
}

/// Whether the user lets somebody on the way open the connection. What comes over it isn't the server's word for sure.
pub(crate) fn may_be_read_along() -> bool {
    ALLOWED.load(Ordering::Relaxed)
}

/// Whether something between here and this server opens the connection, and only the system thinks that it may.
pub(crate) async fn is_read_along(server: &Url) -> bool {
    if !CAN_ASK_SYSTEM || may_be_read_along() || server.scheme() != "https" {
        return false;
    }
    let Err(error) = client().get(server.clone()).send().await else {
        return false;
    };
    if !is_about_the_issuer(&error) {
        return false;
    }
    let system = builder(true).build().expect("the TLS library works");
    system.get(server.clone()).send().await.is_ok()
}

fn is_about_the_issuer(error: &dyn StdError) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        if error.to_string().contains("UnknownIssuer") {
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
    let system = ALLOWED.load(Ordering::Relaxed) || IN_TESTS.load(Ordering::Relaxed);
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
