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

//! Not part of the upstream SDK: a name for a message that the server can't
//! give to another one.
//!
//! The server hands out the event IDs. It can give the same message different
//! ones for different people, and then what one of them says about it, like a
//! reaction or a change, belongs to another message for the others. The session
//! and the index in it are the same for everyone who can open the message.

use ruma::serde::Raw;
use serde::Deserialize;
use vodozemac::megolm::MegolmMessage;

/// Where the name is in a decrypted event. Nothing that was encrypted gets
/// there.
pub const PLACE: &str = "io.github.orion2809.place";
/// Where the sender says, inside the encryption, which message this one belongs
/// to. More than one if it went out more than once.
pub const BELONGS_TO: &str = "io.github.orion2809.belongs_to";

/// The same in what this device keeps of an own message that went out more than
/// once: nobody knows which one the others got.
pub const PLACES: &str = "io.github.orion2809.places";

/// Where a device says, inside the encryption, which message it sent before this
/// one. A server that leaves that one out can be told by it.
pub const AFTER: &str = "io.github.orion2809.after";
/// Where a device says, inside the encryption, when it wrote this, in
/// milliseconds since 1970 by the server's clock. The server could pass it on
/// hours later, as the answer to something else.
pub const WRITTEN: &str = "io.github.orion2809.written";

/// What a device says about a message, inside the encryption and next to its
/// content.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Marks<'a> {
    /// Whether a deletion of it is going to be signed.
    pub signed_deletions: bool,
    /// The message that this device sent before it.
    pub after: Option<&'a str>,
    pub written: Option<ruma::MilliSecondsSinceUnixEpoch>,
}

/// The name of a message that was encrypted just now.
pub fn place_of<T>(content: &Raw<T>) -> Option<String> {
    #[derive(Deserialize)]
    struct Content {
        session_id: String,
        ciphertext: String,
    }
    let Content { session_id, ciphertext } = content.deserialize_as_unchecked().ok()?;
    let index = MegolmMessage::from_base64(&ciphertext).ok()?.message_index();
    Some(format!("{session_id}:{index}"))
}
