//! The connection to the server.

use std::time::Duration;

use matrix_sdk::reqwest::{Client, ClientBuilder, tls};

/// The settings that the SDK would use, with one difference on Android.
///
/// There, asking the system about certificates needs a Java helper, and lets
/// anyone who installs a certificate on the phone read what the server sees.
/// So the app brings the list that browsers use. Other systems decide
/// themselves.
pub(crate) fn builder() -> ClientBuilder {
    let builder = Client::builder()
        .user_agent("Nacre")
        .tls_version_min(tls::Version::TLS_1_2)
        .timeout(Duration::from_secs(30))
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

pub(crate) fn client() -> Client {
    builder().build().expect("the TLS library works")
}
