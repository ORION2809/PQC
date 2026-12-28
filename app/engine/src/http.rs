//! The connection to the server.

use std::time::Duration;

use matrix_sdk::reqwest::{Client, ClientBuilder, redirect, tls};
use url::Url;

/// The settings that the SDK would use, with two differences.
///
/// Whatever began with https doesn't go on without it.
///
/// On Android, asking the system about certificates needs a Java helper, and lets
/// anyone who installs a certificate on the phone read what the server sees.
/// So the app brings the list that browsers use. Other systems decide
/// themselves.
pub(crate) fn builder() -> ClientBuilder {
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
    #[cfg(target_os = "android")]
    let builder = builder.tls_certs_only(
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .filter_map(|der| matrix_sdk::reqwest::Certificate::from_der(der).ok()),
    );
    builder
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
    builder().build().expect("the TLS library works")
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
