//! Errors in the form the interface needs: a stable code, and words for a person.

use matrix_sdk::encryption::{
    secret_storage::{ImportError, SecretStorageError},
    symmetric_backup::BackupError,
};
use serde::Serialize;

use crate::vault::VaultError;

#[derive(Debug, Clone, Serialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new("bad_request", message)
    }
    /// The server didn't answer or was in trouble. A little later it may be different.
    pub(crate) fn is_for_now(&self) -> bool {
        ["offline", "server", "slow_down", "server_full", TRY_AGAIN].contains(&self.code)
    }
    /// Nobody knows whether the server did it. It can have, and only its answer got lost, or was held back.
    pub(crate) fn may_have_worked(&self) -> bool {
        ["offline", "server", "internal"].contains(&self.code)
    }
    pub fn not_found(what: &str) -> Self {
        Self::new("not_found", format!("That {what} isn’t here any more."))
    }
}

/// Who is in the chat, or with which devices, changed while something was being sent, and nobody had it yet.
const TRY_AGAIN: &str = matrix_sdk::send_queue::TRY_AGAIN;

/// What is written waits for that by itself. This is for what is sent at once, like a ring.
pub(crate) async fn until_it_settles<T, F>(send: impl Fn() -> F) -> Result<T>
where
    F: Future<Output = std::result::Result<T, matrix_sdk::Error>>,
{
    for wait in [300, 1_000, 2_500] {
        match send().await.map_err(Error::from) {
            Err(error) if error.code == TRY_AGAIN => (),
            done => return done,
        }
        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
    }
    Ok(send().await?)
}

/// For what is small and has someone waiting for it, like a new picture of a group. A file may take
/// as long as it needs instead.
pub(crate) async fn soon<T, E: Into<Error>>(
    work: impl IntoFuture<Output = std::result::Result<T, E>>,
) -> Result<T> {
    let limit = std::time::Duration::from_secs(45);
    match tokio::time::timeout(limit, work.into_future()).await {
        Ok(done) => done.map_err(Into::into),
        Err(_) => Err(Error::new("offline", "The server can’t be reached.")),
    }
}

/// For what this device keeps itself. Another part can hold it for a moment, or the disk has no room: what can't be read
/// isn't taken for nothing because of that.
pub(crate) async fn patiently<T, E, F>(ask: impl Fn() -> F) -> std::result::Result<T, E>
where
    F: Future<Output = std::result::Result<T, E>>,
{
    for wait in [50, 300, 1_500] {
        if let Ok(answer) = ask().await {
            return Ok(answer);
        }
        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
    }
    ask().await
}

/// Something that this device keeps. What can't be read right now is an error. What is damaged stays so, and counts as
/// nothing: otherwise nothing that asks for it would ever go on.
pub(crate) async fn kept(
    client: &matrix_sdk::Client,
    key: &[u8],
) -> std::result::Result<Option<Vec<u8>>, matrix_sdk_base::StoreError> {
    let store = client.state_store();
    let ask = async || match store.get_custom_value(key).await {
        Err(error) if !error.can_go_well_later() => {
            tracing::error!("Something that was kept is damaged: {error}");
            Ok(None)
        }
        answer => answer,
    };
    patiently(ask).await
}

impl From<VaultError> for Error {
    fn from(error: VaultError) -> Self {
        match error {
            VaultError::WrongPasscode => Self::new("wrong_passcode", "That passcode isn’t right."),
            VaultError::Newer => Self::new(
                "storage",
                "A newer version of Nacre was used on this device. Your chats are all there. Install the newest version to open them.",
            ),
            VaultError::Damaged => Self::new(
                "damaged",
                "What Nacre keeps on this device can’t be opened.",
            ),
            VaultError::InUse => Self::new(
                "in_use",
                if cfg!(target_os = "macos") {
                    "Nacre is already open on this Mac, perhaps without a window. Click it in the Dock, or quit it there and try again."
                } else {
                    "Nacre is already open on this device, perhaps without a window. Close it there, and try again."
                },
            ),
            VaultError::Wait(left) => {
                let seconds = left.as_secs() + 1;
                let left = match seconds.div_ceil(60) {
                    1 if seconds == 1 => "a second".to_owned(),
                    1 if seconds < 60 => format!("{seconds} seconds"),
                    1 => "a minute".to_owned(),
                    minutes => format!("{minutes} minutes"),
                };
                Self::new(
                    "wait",
                    format!(
                        "Too many wrong passcodes. Try again in {left}, and leave the app open."
                    ),
                )
            }
            VaultError::Io(error) if of_a_full_disk(&error).is_some() => disk_full(),
            VaultError::Io(error)
                if [
                    std::io::ErrorKind::PermissionDenied,
                    std::io::ErrorKind::ReadOnlyFilesystem,
                ]
                .contains(&error.kind()) =>
            {
                Self::new(
                    "storage",
                    "Nacre may not write to the folder where it keeps your chats. Give your user account the rights to it, or start the device again.",
                )
            }
            other => {
                tracing::warn!("The vault can't be read or written: {other}");
                Self::new(
                    "storage",
                    "Nacre can’t read its files on this device right now. Start the device again, and try once more.",
                )
            }
        }
    }
}

impl From<matrix_sdk::Error> for Error {
    fn from(error: matrix_sdk::Error) -> Self {
        if let matrix_sdk::Error::Http(http) = &error {
            return from_http(http);
        }
        // Two asked for the same thing at once, and the one that went out got no answer.
        if let matrix_sdk::Error::ConcurrentRequestFailed = &error {
            return Self::new("offline", "The server can’t be reached.");
        }
        if let matrix_sdk::Error::SendQueueWedgeError(why) = &error
            && let matrix_sdk::QueueWedgeError::GenericApiError { msg } = &**why
            && msg == TRY_AGAIN
        {
            return Self::new(TRY_AGAIN, "That didn’t work. Try again.");
        }
        let chain = std::iter::successors(
            std::error::Error::source(&error),
            |error: &&(dyn std::error::Error + 'static)| error.source(),
        );
        let words: String = chain.map(|error| format!("; {error}")).collect();
        let damaged = DAMAGED.iter().any(|one| words.contains(one));
        of_a_full_disk(&error).unwrap_or_else(|| match damaged {
            true => internal(&words),
            false => internal(&error),
        })
    }
}

impl From<matrix_sdk::HttpError> for Error {
    fn from(error: matrix_sdk::HttpError) -> Self {
        from_http(&error)
    }
}

fn signed_out() -> Error {
    Error::new("signed_out", "The server has signed this device out.")
}

fn from_http(error: &matrix_sdk::HttpError) -> Error {
    use matrix_sdk::ruma::api::error::ErrorKind;
    if error.as_uiaa_response().is_some() {
        return Error::new("wrong_password", "That password isn’t right.");
    }
    // The sign-in couldn't be renewed first. Did the server refuse, or was there no answer?
    if let matrix_sdk::HttpError::RefreshToken(matrix_sdk::RefreshTokenError::MatrixAuth(why)) =
        error
    {
        return match why.client_api_error_kind() {
            Some(ErrorKind::LimitExceeded { .. }) | None => from_http(why),
            Some(_) => signed_out(),
        };
    }
    match error.client_api_error_kind() {
        Some(ErrorKind::Forbidden) => Error::new("forbidden", "The server didn’t allow that."),
        Some(kind) if kind.errcode().as_str() == NOT_APPROVED => not_approved(),
        Some(ErrorKind::UnknownToken { .. }) => signed_out(),
        Some(ErrorKind::UserInUse) => Error::new("name_taken", "That username is taken."),
        Some(ErrorKind::InvalidUsername) => Error::new(
            "bad_name",
            "Use lowercase letters, digits, dots, dashes and underscores, with a letter at the start.",
        ),
        Some(ErrorKind::WeakPassword) => {
            Error::new("weak_password", "The server wants a stronger password.")
        }
        Some(ErrorKind::LimitExceeded { .. }) => {
            Error::new("slow_down", "Too many tries. Wait a little and try again.")
        }
        Some(ErrorKind::ResourceLimitExceeded { .. } | ErrorKind::UserLimitExceeded { .. }) => {
            // What one person keeps there takes weeks to get less, and isn't for now.
            let words = error.to_string();
            if words.contains("server has no room") {
                let code = if words.contains("for files") {
                    "no_room"
                } else {
                    "server_full"
                };
                Error::new(code, "The server has no room for this right now.")
            } else {
                Error::new("no_room", "The server takes no more from you for now.")
            }
        }
        Some(ErrorKind::NotFound) => Error::new("not_found", "The server doesn’t know that."),
        Some(_) if is_in_trouble(error) => trouble(),
        Some(kind) => match kind.errcode().as_str() {
            code if code.starts_with("M_PASSWORD_") => weak(code),
            code => answered(code),
        },
        // The server is started again, or down, and what stands before it says so.
        None if error.is_from_the_gate() => Error::new("offline", "The server can’t be reached."),
        // An answer that isn't Matrix isn't a lost connection: something in
        // between, or the server itself, refuses to help.
        None if is_in_trouble(error) => trouble(),
        None if matches!(error, matrix_sdk::HttpError::Api(_)) => {
            Error::new("server", "The server gave an answer that makes no sense.")
        }
        None => Error::new("offline", "The server can’t be reached."),
    }
}

/// See nacre_events.py. Not "forbidden", which would be the last word on a deletion or a goodbye: once this device is
/// approved, the server takes the same again.
const NOT_APPROVED: &str = "M_NACRE_NOT_APPROVED";

fn not_approved() -> Error {
    Error::new("device_not_approved", "Approve this device first.")
}

/// Synapse says "M_UNKNOWN" then, which tells nobody anything.
fn is_in_trouble(error: &matrix_sdk::HttpError) -> bool {
    let answer = error.as_client_api_error();
    answer.is_some_and(|answer| answer.status_code.is_server_error())
}

fn trouble() -> Error {
    Error::new(
        "server",
        "The server has a problem right now. Try again later.",
    )
}

fn says_full(words: &str) -> bool {
    words.contains("disk is full") || words.contains("No space left")
}

/// The server can write anything there, also a sentence that the app would then seem to say.
/// What a server with rules of its own for passwords wants.
fn weak(code: &str) -> Error {
    let words = match code {
        "M_PASSWORD_TOO_SHORT" => "The server wants a longer password.",
        "M_PASSWORD_NO_DIGIT" => "The server wants a digit in the password.",
        "M_PASSWORD_NO_UPPERCASE" => "The server wants a capital letter in the password.",
        "M_PASSWORD_NO_LOWERCASE" => "The server wants a small letter in the password.",
        "M_PASSWORD_NO_SYMBOL" => "The server wants a sign like ! or ? in the password.",
        "M_PASSWORD_IN_DICTIONARY" => {
            "Too many people use that password. The server wants another one."
        }
        _ => "The server wants a stronger password.",
    };
    Error::new("weak_password", words)
}

fn answered(code: &str) -> Error {
    let plain = |one: char| one.is_ascii_uppercase() || one.is_ascii_digit() || one == '_';
    let words = if code.len() <= 40 && code.chars().all(plain) {
        format!("The server answered: {code}")
    } else {
        "The server gave an answer that makes no sense.".to_owned()
    };
    Error::new("server", words)
}

fn disk_full() -> Error {
    Error::new(
        "disk_full",
        "This device has no space left. Free some and try again.",
    )
}

/// Windows says it in the language of the system.
fn is_full(error: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind::{QuotaExceeded, StorageFull};
    let error = error.downcast_ref::<std::io::Error>();
    error.is_some_and(|error| [StorageFull, QuotaExceeded].contains(&error.kind()))
}

/// If this error, or one that led to it, says that there's no space left.
pub(crate) fn of_a_full_disk(error: &(dyn std::error::Error + 'static)) -> Option<Error> {
    std::iter::successors(Some(error), |error| error.source())
        .any(|error| says_full(&error.to_string()) || is_full(error))
        .then(disk_full)
}

/// What the databases say when a part of their file isn't what it was. That can come to light only when that
/// part is read.
const DAMAGED: [&str; 2] = ["file is not a database", "database disk image is malformed"];

/// Why what's on this device can't be opened. Only with a wrong key, or in a file that isn't what it was, is it
/// lost. Another program can hold a file, or a disk can be slow to wake up: then the next try finds all.
pub(crate) fn of_a_store(error: &(dyn std::error::Error + 'static)) -> Error {
    const LOST: [&str; 8] = [
        DAMAGED[0],
        DAMAGED[1],
        "Missing database version",
        "Invalid database version",
        // Or it isn't there any more.
        ", and the last time it had ",
        "Error encrypting or decrypting a value",
        "Unsupported ciphertext version",
        "Failed to initialize the store cipher",
    ];
    let lost = std::iter::successors(Some(error), |error| error.source()).any(|error| {
        let words = error.to_string();
        LOST.iter().any(|one| words.contains(one))
    });
    if lost {
        return VaultError::Damaged.into();
    }
    let newer = std::iter::successors(Some(error), |error| error.source())
        .any(|error| error.to_string().contains("from a newer version"));
    if newer {
        tracing::warn!("{error}");
        return VaultError::Newer.into();
    }
    tracing::warn!("The databases don't open right now: {error}");
    Error::new(
        "storage",
        "Your chats can’t be opened right now. Perhaps another program holds them.",
    )
}

/// What a part of the library or the system says about itself helps nobody who reads it on the screen.
pub(crate) fn unforeseen(words: impl std::fmt::Display) -> Error {
    tracing::warn!("Nobody has written words for this: {words}");
    Error::new("internal", "That didn’t work. Try again.")
}

fn internal(error: &impl std::fmt::Display) -> Error {
    let words = error.to_string();
    if says_full(&words) {
        return disk_full();
    }
    if DAMAGED.iter().any(|one| words.contains(one)) {
        tracing::warn!("A database is damaged: {words}");
        return VaultError::Damaged.into();
    }
    // Some parts of the library only hand on the words of a lost connection, with the address in
    // it, or say that a rule for notifications couldn't be changed. Nobody can do much with those.
    if words.contains("error sending request") || words.starts_with("Unable to ") {
        return Error::new("offline", "The server can’t be reached.");
    }
    // Neither with an answer of the server that came the same way: “… [403 / M_FORBIDDEN] User …”.
    let code = words
        .split_once("the server returned an error: [")
        .and_then(|(_, rest)| rest.split_once(']'))
        .and_then(|(code, _)| code.split_once(" / "));
    match code {
        Some((_, "M_FORBIDDEN")) => Error::new("forbidden", "The server didn’t allow that."),
        Some((_, NOT_APPROVED)) => not_approved(),
        Some((_, "M_LIMIT_EXCEEDED")) => {
            Error::new("slow_down", "Too many tries. Wait a little and try again.")
        }
        Some((_, "M_NOT_FOUND")) => Error::new("not_found", "The server doesn’t know that."),
        Some((_, "M_UNKNOWN_TOKEN")) => signed_out(),
        Some((_, code)) => answered(code),
        None => unforeseen(words),
    }
}

impl From<BackupError> for Error {
    fn from(error: BackupError) -> Self {
        match error {
            BackupError::Sdk(error)
            | BackupError::SecretStorage(
                SecretStorageError::Sdk(error)
                | SecretStorageError::ImportError {
                    error: ImportError::Sdk(error),
                    ..
                },
            ) => error.into(),
            other => internal(&other),
        }
    }
}

macro_rules! internal {
    ($($source:ty),* $(,)?) => {$(
        impl From<$source> for Error {
            fn from(error: $source) -> Self { internal(&error) }
        }
    )*};
}
internal!(
    matrix_sdk_base::StoreError,
    matrix_sdk_base::crypto::CryptoStoreError,
    matrix_sdk_ui::sync_service::Error,
    matrix_sdk::encryption::identities::RequestVerificationError,
    matrix_sdk::NotificationSettingsError,
    std::io::Error,
);

impl From<matrix_sdk_ui::timeline::Error> for Error {
    fn from(error: matrix_sdk_ui::timeline::Error) -> Self {
        use matrix_sdk::send_queue::RoomSendQueueError as Queue;
        use matrix_sdk_ui::timeline::Error as Chat;
        match error {
            // It was deleted, or it isn't loaded any more.
            Chat::EventNotInTimeline(_) | Chat::FailedToToggleReaction => {
                Self::not_found("message")
            }
            // It's still there, without its words.
            Chat::EditError(matrix_sdk_ui::timeline::EditError::RoomError(
                matrix_sdk::room::edit::EditError::IncompatibleEditType { .. },
            )) => Self::not_found("message"),
            Chat::SendQueueError(Queue::RoomNotJoined | Queue::RoomDisappeared) => {
                Self::new("forbidden", "You aren’t in this chat any more.")
            }
            Chat::Sdk(error) => error.into(),
            other => of_a_full_disk(&other).unwrap_or_else(|| internal(&other)),
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        tracing::warn!("It doesn't have the form it should have: {error}");
        Self::bad_request("That didn’t work. Try again.")
    }
}

impl From<matrix_sdk::IdParseError> for Error {
    fn from(_: matrix_sdk::IdParseError) -> Self {
        Self::new(
            "bad_id",
            "That isn’t a full address. It looks like @name:server.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("The store couldn't be opened")]
    struct Outside(#[source] std::io::Error);

    #[test]
    fn a_full_disk_is_found_behind_other_errors() {
        let full = Outside(std::io::Error::other("database or disk is full"));
        assert_eq!(of_a_full_disk(&full).unwrap().code, "disk_full");
        assert!(of_a_full_disk(&Outside(std::io::Error::other("no answer"))).is_none());
        // In whatever language the system says it.
        let full = || std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert_eq!(of_a_full_disk(&full()).unwrap().code, "disk_full");
        assert_eq!(Error::from(VaultError::Io(full())).code, "disk_full");
    }

    #[test]
    fn only_what_cant_be_opened_any_more_is_lost() {
        let why = |words: &'static str| of_a_store(&Outside(std::io::Error::other(words))).code;
        assert_eq!(why("file is not a database"), "damaged");
        assert_eq!(why("database disk image is malformed"), "damaged");
        assert_eq!(why("disk I/O error"), "storage");
        assert_eq!(why("unable to open database file"), "storage");
        let newer = std::io::Error::other(
            "The database is from a newer version: 30, and this one knows 22",
        );
        assert!(
            of_a_store(&Outside(newer))
                .message
                .starts_with("A newer version")
        );
    }

    #[test]
    fn an_answer_of_the_server_is_understood_from_its_words() {
        let said = |code| {
            internal(&format!(
                "the server returned an error: [{code}] User @a:x not in room !b"
            ))
        };
        assert_eq!(said("403 / M_FORBIDDEN").code, "forbidden");
        let code = said("403 / M_NACRE_NOT_APPROVED").code;
        assert_eq!(code, "device_not_approved");
        assert_eq!(said("401 / M_UNKNOWN_TOKEN").code, "signed_out");
        assert_eq!(said("400 / M_ODD").message, "The server answered: M_ODD");
        assert!(!said("400 / Go to evil.example").message.contains("evil"));
        assert_eq!(internal(&"something else").code, "internal");
    }
}
