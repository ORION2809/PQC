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

//! Not part of the upstream SDK: which edit of an event counts. The list of
//! rooms, the threads and the search all ask here.

use matrix_sdk_base::{check_validity_of_replacement_events, event_cache::Event};

/// The last edit that its sender made, and that is valid. The edits are given in
/// the order of the timeline.
pub(crate) fn latest_valid_edit(
    original: &Event,
    edits: impl IntoIterator<Item = Event>,
) -> Option<Event> {
    // One that comes late would bring the words of a deleted message back.
    #[cfg(feature = "post-quantum")]
    if super::known_events::redacted_by(original).is_some() {
        return None;
    }
    let mut valid: Vec<Event> =
        edits.into_iter().filter(|edit| is_valid_edit(original, edit)).collect();

    #[cfg(feature = "post-quantum")]
    let latest = matrix_sdk_base::crypto::olm::newest_of(valid.iter().map(Event::raw));
    #[cfg(not(feature = "post-quantum"))]
    let latest = valid.len().checked_sub(1);

    latest.map(|latest| valid.swap_remove(latest))
}

fn is_valid_edit(original: &Event, edit: &Event) -> bool {
    #[cfg(feature = "post-quantum")]
    if original.encryption_info().is_some()
        && !matrix_sdk_base::crypto::olm::is_meant_for(edit.raw(), original.raw())
    {
        return false;
    }
    check_validity_of_replacement_events(
        original.raw(),
        original.encryption_info().map(|info| &**info),
        edit.raw(),
        edit.encryption_info().map(|info| &**info),
    )
    .is_ok()
}

#[cfg(all(test, feature = "post-quantum", not(target_family = "wasm")))]
mod tests {
    use matrix_sdk_base::crypto::olm::{BELONGS_TO, PLACE, WRITTEN};
    use matrix_sdk_test::User;
    use ruma::{EventId, OwnedUserId, event_id, serde::Raw};
    use serde_json::{Value, json};

    use super::{super::known_events::tests::decrypted, Event, latest_valid_edit};

    const MESSAGE: &str = "$message";

    fn event(id: &EventId, sender: User, place: &str, content: Value) -> Event {
        let event = json!({
            "type": "m.room.message", "event_id": id, "sender": OwnedUserId::from(sender),
            "content": content, "origin_server_ts": 1, PLACE: place, WRITTEN: 1,
        });
        decrypted(Raw::from_json_string(event.to_string()).unwrap(), sender)
    }

    fn edit(id: &EventId, sender: User, place: &str, belongs_to: &str) -> Event {
        let content = json!({
            "msgtype": "m.text", "body": "* new", BELONGS_TO: belongs_to,
            "m.new_content": { "msgtype": "m.text", "body": "new" },
            "m.relates_to": { "rel_type": "m.replace", "event_id": MESSAGE },
        });
        event(id, sender, place, content)
    }

    #[test]
    fn neither_the_server_nor_somebody_else_picks_the_edit() {
        let content = json!({ "msgtype": "m.text", "body": "old" });
        let message = event(event_id!("$message"), User::Alice, "a:1", content);
        let first = || edit(event_id!("$first"), User::Alice, "a:2", "a:1");
        let second = || edit(event_id!("$second"), User::Alice, "a:3", "a:1");
        let of_another = || edit(event_id!("$another"), User::Alice, "a:9", "a:5");
        let by_bob = || edit(event_id!("$bob"), User::Bob, "b:9", "a:1");

        for edits in [
            vec![first(), second()],
            vec![second(), first()],
            vec![second(), first(), by_bob()],
            vec![second(), of_another(), first()],
        ] {
            let latest = latest_valid_edit(&message, edits).unwrap();
            assert_eq!(latest.event_id(), Some(event_id!("$second")));
        }
        assert!(latest_valid_edit(&message, [by_bob(), of_another()]).is_none());
    }
}
