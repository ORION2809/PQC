//! Which version of the app is the newest one, as the person's own server says it.

use crate::{Active, Engine, Error, Result, disappearing::internal};

/// Three numbers and nothing else. Whatever a server writes there ends up on the screen.
fn version(text: &str) -> Option<String> {
    let text = text.trim();
    let parts: Vec<_> = text.split('.').collect();
    let number =
        |part: &&str| (1..=6).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
    (parts.len() == 3 && parts.iter().all(number)).then(|| text.to_owned())
}

impl Engine {
    /// The server learns it from where the app is published, see hosting/server/nacre-update.
    pub(crate) async fn newest_app(&self, active: &Active) -> Result<Option<String>> {
        let address = active.client.homeserver();
        let address = address.join("/.well-known/nacre/app").map_err(internal)?;
        let answer = crate::http::client().get(address).send().await;
        let mut answer = answer.map_err(|error| Error::new("offline", error.to_string()))?;
        if !answer.status().is_success() {
            return Ok(None);
        }
        // The first piece is enough. A server could send any amount.
        let text = answer.chunk().await.ok().flatten().unwrap_or_default();
        Ok(std::str::from_utf8(&text[..text.len().min(100)])
            .ok()
            .and_then(version))
    }
}

#[cfg(test)]
mod tests {
    use super::version;

    #[test]
    fn a_server_can_only_name_a_number() {
        assert_eq!(version("0.3.12\n").as_deref(), Some("0.3.12"));
        for wrong in [
            "",
            "0.3",
            "v0.3.1",
            "0.3.1.4",
            "0.3.1 or evil.example",
            "0..1",
            "1.2.1234567",
            "<b>1.2.3",
        ] {
            assert_eq!(version(wrong), None, "{wrong}");
        }
    }
}
