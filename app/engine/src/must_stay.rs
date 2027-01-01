//! Records that decide whom this device trusts, and what it must not show again.
//!
//! Without one of them the app would begin as on its first day: every device of the user would count as known, and a
//! contact whose pictures were different as one who was never compared. Whoever can write into the folder can't
//! change a record without the key, but could take one away. So what was there once is noted in the file with the
//! sign-in, which is bound to its name, and the app doesn't open without it.

use std::collections::BTreeSet;

use matrix_sdk::{Client, SqliteStoreConfig};

use crate::{Engine, Result, account::SavedSession, vault::VaultError};

/// None of these is ever removed while somebody is signed in.
const RECORDS: [&[u8]; 15] = [
    crate::devices::KNOWN,
    crate::devices::REMOVED,
    crate::devices::REMOVED_HERE,
    crate::devices::OUT_BY,
    crate::devices::DENIED,
    crate::devices::DOUBTED,
    crate::trust::DIFFERENT,
    crate::let_in::STARTED,
    crate::blocked::KEY,
    crate::gone::STORE_KEY,
    crate::gone::BEFORE_KEY,
    crate::own::KEY,
    crate::account::WAS_APPROVED,
    b"io.github.orion2809.symmetric_backup_distrusted",
    b"io.github.orion2809.symmetric_backup_over",
];

/// What is there now of all that must stay. Fails if something is gone that was there before.
async fn there(client: &Client, before: &BTreeSet<String>) -> Result<BTreeSet<String>> {
    let store = client.state_store();
    let mut there = BTreeSet::new();
    for record in RECORDS {
        let name = String::from_utf8_lossy(record).into_owned();
        // One that doesn't open isn't from this app, or not for this place.
        let value = store.get_custom_value(record).await;
        let value = value.map_err(|error| crate::error::of_a_store(&error))?;
        if value.is_some() {
            there.insert(name);
        } else if before.contains(&name) {
            tracing::warn!("{name} is gone, and this app never takes it away");
            return Err(VaultError::Damaged.into());
        }
    }
    Ok(there)
}

impl Engine {
    /// To be called before anything is done with what was opened.
    pub(crate) async fn look_what_is_gone(
        &self,
        client: &Client,
        saved: &SavedSession,
    ) -> Result<()> {
        let there = there(client, &saved.must_stay).await?;
        let stores = Some(SqliteStoreConfig::VERSIONS.to_vec());
        if there != saved.must_stay || stores != saved.stores {
            let key = self.key().await?;
            let noted = self.change_saved(&key, |saved| {
                (saved.must_stay, saved.stores) = (there, stores);
            });
            // On a full disk, for example. The app is of use all the same.
            if let Err(error) = noted {
                tracing::warn!("It isn't noted what has to stay here: {error}");
            }
        }
        Ok(())
    }

    /// Now and then while the app is open, and when it closes. Somebody can take away tonight what was written today.
    pub(crate) async fn note_what_must_stay(&self, client: &Client) {
        let Some(saved) = self.saved_session().await else {
            return;
        };
        if Some(saved.session.meta.user_id.as_ref()) != client.user_id() {
            return;
        }
        // If something went while the app was open, the next start says it.
        if let Err(error) = self.look_what_is_gone(client, &saved).await {
            tracing::warn!("Something that has to stay is gone: {error}");
        }
    }
}
