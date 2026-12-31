// Copyright 2026 The PQC app contributors
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Exchanging the sealed notes about whose identity the user has compared with
//! their other devices, by way of the account's data. What's in them, and what
//! they are for, is in the crypto crate.

use std::time::Duration;

use matrix_sdk_base::crypto::CHECKED_NOTE_PREFIX;
use matrix_sdk_common::{executor::spawn, timeout::timeout};
use ruma::{
    UserId,
    events::{AnyGlobalAccountDataEvent, GlobalAccountDataEventType},
    serde::Raw,
};
use serde_json::Value;
use tracing::warn;

use crate::{Client, Error, Result};

/// The sync waits this long for what follows from the user's other devices'
/// notes.
const HOLDS_UP_THE_SYNC: Duration = Duration::from_secs(2);

impl Client {
    /// Some of the account's data came.
    pub(crate) async fn receive_checked_notes(&self, events: &[Raw<AnyGlobalAccountDataEvent>]) {
        let is_note = |event: &Raw<AnyGlobalAccountDataEvent>| {
            let event_type = event.get_field::<String>("type").ok().flatten();
            event_type.is_some_and(|event_type| event_type.starts_with(CHECKED_NOTE_PREFIX))
        };
        if !events.iter().any(is_note) {
            return;
        }

        if let Some(olm) = self.olm_machine().await.as_ref() {
            olm.look_at_checked_notes_again().await;
        }

        // The sync takes nothing new in until this is through, and the server may
        // not answer for a long time. Then it goes on beside it.
        let client = self.clone();
        let exchange = spawn(async move { client.exchange_checked_notes().await });
        let _ = timeout(exchange, HOLDS_UP_THE_SYNC).await;
    }

    /// Take in the notes of the user's other devices, and send them what this
    /// one knows. Does nothing if nothing has changed.
    pub(crate) async fn exchange_checked_notes(&self) {
        let people = match self.olm_machine().await.as_ref() {
            Some(olm) => olm.checked_notes_to_look_at().await,
            None => return,
        };

        match people {
            Ok(people) => {
                for (user, event_type) in people {
                    if let Err(error) = self.exchange_checked_note(&user, event_type.into()).await {
                        // The next sync tries again.
                        warn!(?error, "Couldn't exchange a note about an identity");
                        if let Some(olm) = self.olm_machine().await.as_ref() {
                            olm.checked_note_was_not_sent(&user).await;
                        }
                        return;
                    }
                }
            }
            Err(error) => warn!(?error, "Couldn't look for notes about identities"),
        }
    }

    async fn exchange_checked_note(
        &self,
        user: &UserId,
        event_type: GlobalAccountDataEventType,
    ) -> Result<()> {
        let stored = self.state_store().get_account_data_event(event_type.clone()).await?;
        let stored: Option<Raw<Value>> =
            stored.and_then(|event| event.get_field("content").ok().flatten());

        let ours = {
            let olm = self.olm_machine().await;
            let olm = olm.as_ref().ok_or(Error::NoOlmMachine)?;
            olm.exchange_checked_note(user, stored.as_ref()).await?
        };
        if let Some(content) = ours {
            self.account().set_account_data_raw(event_type, content.cast_unchecked()).await?;
        }

        Ok(())
    }
}
