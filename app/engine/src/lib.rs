//! The app's engine. The interface sends it named commands with JSON arguments
//! and listens to its events; nothing else crosses the line between them.

#![recursion_limit = "512"]

// ML-KEM and ML-DSA are to run in libcrux's portable code only, so the rest of it stays out of the build.
// Cargo reads that from app/.cargo/config.toml, and only when it's started in app/ or below.
const _: () = assert!(
    option_env!("LIBCRUX_DISABLE_SIMD128").is_some()
        && option_env!("LIBCRUX_DISABLE_SIMD256").is_some(),
    "Run cargo inside app/, so that it finds .cargo/config.toml"
);

mod absence;
mod account;
mod aside;
mod blocked;
mod calls;
mod clock;
mod devices;
#[cfg(test)]
mod dice;
mod disappearing;
mod ended;
mod endings;
mod error;
mod files;
mod flips;
mod gone;
mod http;
mod keys;
mod let_in;
mod lists;
mod looks;
mod memory;
mod missing;
mod must_stay;
mod names;
mod new_name;
mod newest;
mod own;
mod reactions;
mod reads;
mod rooms;
mod senders;
mod sent;
mod sign_ins;
mod spent;
mod steady;
mod stored;
mod timeline;
mod timer;
mod trust;
pub mod vault;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::future::BoxFuture;
use matrix_sdk::{
    Client,
    ruma::{OwnedRoomId, OwnedUserId},
};
use matrix_sdk_ui::sync_service::SyncService;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, RwLock, broadcast},
    task::AbortHandle,
};

pub use error::{Error, Result};

/// How much room every thread has on which an engine works, in bytes.
pub const STACK: usize = 8 * 1024 * 1024;

use vault::{Secret, Vault};

/// Something the interface should know about.
#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub event: &'static str,
    pub data: Value,
}

#[derive(Clone)]
pub struct Engine(Arc<Inner>);

struct Inner {
    dir: PathBuf,
    vault: Vault,
    events: broadcast::Sender<Event>,
    /// Commands that change which account is open run one at a time.
    switching: Mutex<()>,
    key: RwLock<Option<Secret>>,
    active: RwLock<Option<Arc<Active>>>,
    /// The saved account is being opened. On a slow line that takes a while, and nobody is signed out.
    opening: AtomicBool,
    /// How often the account was closed since the app started.
    closed: AtomicU64,
    /// The account is being deleted. The app can be locked meanwhile.
    deleting: tokio::sync::Mutex<()>,
    short_passcode: AtomicBool,
    /// When the user last gave their password for something that only they may do.
    proven: std::sync::Mutex<Option<steady::Steady>>,
    /// The server has no identity of this account and doesn't take the one that this device holds.
    identity_refused: AtomicBool,
    /// The server has said whether this account has an identity.
    identity_asked: AtomicBool,
    /// The server didn't say in time what the first page goes by.
    page_unsure: AtomicBool,
    /// How often in a row the newest keys couldn't be put into the backup.
    backup_failed: AtomicUsize,
    /// The server is being asked whether an ended session is over for good.
    asking: AtomicU64,
    /// The server ended the session of this account, and that couldn't be saved: the disk is full.
    ended: std::sync::Mutex<Option<String>>,
    /// An account that may have been made, though no answer said so.
    unfinished: std::sync::Mutex<Option<account::Unfinished>>,
    code_kept: std::sync::Mutex<Option<account::Kept>>,
    /// Where somebody signs in and as whom, and the name of their device there.
    signing_in: std::sync::Mutex<Option<((String, String), matrix_sdk::ruma::OwnedDeviceId)>>,
}

/// An account that is signed in and open.
pub(crate) struct Active {
    pub client: Client,
    pub sync: SyncService,
    pub timelines: Mutex<HashMap<String, Arc<timeline::OpenTimeline>>>,
    /// Chats that are being left right now.
    pub leaving: std::sync::Mutex<std::collections::BTreeSet<matrix_sdk::ruma::OwnedRoomId>>,
    /// The chat that was opened last to be looked at. It stays open.
    pub on_screen: std::sync::Mutex<Option<OwnedRoomId>>,
    pub verifications: Mutex<HashMap<String, trust::Flow>>,
    pub call: Mutex<Option<Arc<calls::OpenCall>>>,
    pub joining: calls::Joining,
    pub rings: calls::Lately,
    /// Those that came before the news of their chat.
    pub early_rings: calls::Lately,
    pub call_words: calls::Lately,
    pub comparisons: calls::Lately,
    /// One device that nobody knows yet is looked up after the other.
    pub strangers: Mutex<()>,
    pub news: timeline::News,
    /// When a check of people's keys last took too long.
    pub key_check: std::sync::Mutex<Option<Instant>>,
    /// A device of this user said that chats are gone.
    pub look_gone: Arc<tokio::sync::Notify>,
    pub endings: Arc<disappearing::Endings>,
    /// The chats in which something should have gone from here, and it didn't work.
    pub not_done: std::sync::Mutex<std::collections::BTreeSet<OwnedRoomId>>,
    /// Whoever changes the backup or uploads to it takes turns.
    pub backup: Mutex<()>,
    /// Something of the backup didn't work out, and `watch_trust` goes on with it.
    pub backup_behind: Arc<tokio::sync::Notify>,
    pub own_devices: Mutex<()>,
    /// How many removals of the user's other devices wait for the server's answer.
    pub removing: Arc<std::sync::atomic::AtomicUsize>,
    pub tries: Arc<devices::Tries>,
    /// The app was closed the last time that the user changed the password, and nobody knows whether it's
    /// changed.
    pub password_waits: AtomicBool,
    /// Whom the user is taking out of which chat right now.
    pub taking_out: std::sync::Mutex<Vec<(OwnedRoomId, OwnedUserId)>>,
    /// The other devices are being told what this one knows.
    pub telling: Mutex<()>,
    /// The chats in which somebody has to look at who belongs there.
    pub people_changed: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<OwnedRoomId>>,
    /// The user blocked somebody, or the server has another list of blocked people.
    pub blocked: Arc<tokio::sync::Notify>,
    /// Something was muted or archived here.
    pub aside: Arc<tokio::sync::Notify>,
    /// Or on another device.
    pub aside_is_new: AtomicBool,
    pub files: files::Files,
    pub gone: gone::GoneChats,
    pub missing: Arc<keys::Missing>,
    /// One reaction is given after the other. How often each was given.
    pub reacting: tokio::sync::Mutex<HashMap<String, u64>>,
    /// Whoever changes a draft that is kept takes turns.
    pub drafts: Mutex<()>,
    /// Whoever starts a chat for two takes turns. The last one that was made, and with whom: until
    /// the server has told about it, nothing else says so.
    pub starting: Mutex<Option<(OwnedUserId, OwnedRoomId, Instant)>>,
    /// How the chats stood in the list last.
    pub listed: std::sync::Mutex<rooms::Listed>,
    /// Held by whoever looks at all of them for the first time.
    pub first_look: tokio::sync::Mutex<()>,
    pub names: sent::Names,
    pub renamed: names::Renamed,
    /// Who may have the words of a message though they came after it, because the user said so.
    pub may_have: std::sync::Mutex<sent::MayHave>,
    /// When the user said that whoever joined meanwhile may have this message, too.
    pub agreed: std::sync::Mutex<sent::Agreed>,
    /// A chat was muted or not, and the server's rule doesn't say so yet.
    pub rules: Arc<tokio::sync::Notify>,
    /// Whether all that the server still has of the chats is on this device.
    pub has_history: std::sync::atomic::AtomicBool,
    pub reads: reads::Reads,
    pub flips: flips::Flips,
    tasks: std::sync::Mutex<Vec<AbortHandle>>,
}

impl Active {
    /// Run something for as long as the account is open.
    pub fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock().expect("not poisoned");
        tasks.retain(|task| !task.is_finished());
        tasks.push(tokio::spawn(future).abort_handle());
    }

    /// End all of that, also when a command still holds the account.
    pub fn stop(&self) {
        for task in self.tasks.lock().expect("not poisoned").drain(..) {
            task.abort();
        }
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Engine {
    /// Start the engine on a folder of its own. `device_secret` comes from the
    /// platform's key store.
    pub fn new(dir: &Path, device_secret: Secret) -> Result<Self> {
        Self::with_storage(dir, vec![device_secret], None)
    }

    /// For tests, whose servers have certificates from nobody that browsers know.
    pub fn take_system_issuers_in_tests() {
        http::take_system_issuers_in_tests();
    }

    /// The same, with a key storage that takes a new secret when the passcode changes, see [`vault`].
    pub fn with_storage(
        dir: &Path,
        secrets: Vec<Secret>,
        storage: Option<Box<dyn vault::KeyStorage>>,
    ) -> Result<Self> {
        memory::give_back();
        http::recall_choice(dir);
        let vault = Vault::with_storage(dir, secrets, storage)?;
        Ok(Self(Arc::new(Inner {
            dir: dir.to_owned(),
            vault,
            events: broadcast::channel(4096).0,
            switching: Mutex::new(()),
            key: RwLock::new(None),
            active: RwLock::new(None),
            opening: AtomicBool::new(false),
            closed: AtomicU64::new(0),
            deleting: tokio::sync::Mutex::new(()),
            short_passcode: AtomicBool::new(false),
            proven: std::sync::Mutex::new(None),
            identity_refused: AtomicBool::new(false),
            identity_asked: AtomicBool::new(false),
            page_unsure: AtomicBool::new(false),
            backup_failed: AtomicUsize::new(0),
            asking: AtomicU64::new(0),
            ended: Default::default(),
            unfinished: Default::default(),
            code_kept: Default::default(),
            signing_in: Default::default(),
        })))
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.0.events.subscribe()
    }

    pub(crate) fn emit(&self, event: &'static str, data: impl Serialize) {
        let data = serde_json::to_value(data).expect("events are valid JSON");
        // Nobody listening is fine: the interface asks for the state on start.
        let _ = self.0.events.send(Event { event, data });
    }

    pub(crate) async fn active(&self) -> Result<Arc<Active>> {
        self.0
            .active
            .read()
            .await
            .clone()
            .ok_or_else(|| Error::new("signed_out", "Sign in first."))
    }

    /// Run a command.
    ///
    /// The future is boxed, so that whoever calls this doesn't have to compute
    /// the layout of everything behind it.
    pub fn dispatch<'a>(&'a self, command: &'a str, args: Value) -> BoxFuture<'a, Result<Value>> {
        Box::pin(self.answer(command, args))
    }

    async fn answer(&self, command: &str, args: Value) -> Result<Value> {
        let closed = self.0.closed.load(Ordering::SeqCst);
        let area = command.split_once('.').map_or(command, |(area, _)| area);
        let mut tries = 0;
        // A file that is sent is a big one, and nothing is sent twice.
        let more_than_once = HARMLESS_TWICE.contains(&command);
        let mut args = Some(args);
        let answer = loop {
            let these = if more_than_once {
                args.clone()
            } else {
                args.take()
            };
            let these = these.expect("only what is harmless twice comes here again");
            let from = Instant::now();
            let answer = tokio::select! {
                answer = self.carry_out(area, command, these) => answer,
                full = self.waits_for_space(area) => Err(full),
            };
            let brief = |error: &Error| {
                ["offline", "slow_down"].contains(&error.code)
                    && from.elapsed() < Duration::from_secs(2)
            };
            tries += 1;
            if tries == 3
                || !more_than_once
                || !answer.as_ref().is_err_and(brief)
                || closed != self.0.closed.load(Ordering::SeqCst)
            {
                break answer;
            }
            tokio::time::sleep(tries * Duration::from_millis(600)).await;
        };
        if answer
            .as_ref()
            .is_err_and(|error| error.code == "bad_request")
        {
            tracing::warn!("{command} was called in a way that it can't be");
        }
        // Two commands can wait for the same answer of the server. If it can't be saved, only the first
        // one hears why, and for the other one it looks as if the server had said nothing.
        let answer = match answer {
            Err(error) if error.code == "offline" && ["rooms", "people"].contains(&area) => {
                Err(self.full_disk().await.unwrap_or(error))
            }
            answer => answer,
        };
        // Someone locked the app or signed out meanwhile. What this found, or why it broke off, is no
        // longer for the screen. That something is done says nothing, and whoever hears that a
        // message wasn't taken sends it again.
        let only_done = matches!(&answer, Ok(Some(Value::Object(all))) if all.is_empty());
        if closed != self.0.closed.load(Ordering::SeqCst)
            && !["account", "app"].contains(&area)
            && !only_done
        {
            return Err(Error::new("locked", "Unlock the app first."));
        }
        answer?.ok_or_else(|| Error::bad_request(format!("Unknown command {command}")))
    }

    /// What arrives while the disk is full is held until there's space, and with it the keys. Some
    /// commands need those, and wait with it. Whoever gave one hears why, instead of nothing.
    /// Making an account or keys is never broken off in the middle.
    async fn waits_for_space(&self, area: &str) -> Error {
        if !["rooms", "people", "timeline"].contains(&area) {
            return std::future::pending().await;
        }
        loop {
            tokio::time::sleep(Duration::from_secs(7)).await;
            if let Some(full) = self.full_disk().await {
                return full;
            }
        }
    }

    async fn full_disk(&self) -> Option<Error> {
        let file = self.0.dir.join("space.tmp");
        let written = tokio::fs::write(&file, vec![0; 256 * 1024]).await;
        let _ = tokio::fs::remove_file(&file).await;
        let error = written.err()?;
        error::of_a_full_disk(&error)
    }

    async fn carry_out(&self, area: &str, command: &str, args: Value) -> Result<Option<Value>> {
        // On the heap: these futures are too big for a phone thread's stack.
        Ok(match area {
            "account" | "app" => Box::pin(self.account_command(command, args)).await?,
            // Nor does it lie on top of all that the others need.
            "rooms" if command == "rooms.leave" => Box::pin(self.leave_room(args)).await?,
            "rooms" | "people" => Box::pin(self.rooms_command(command, args)).await?,
            "timeline" | "media" => Box::pin(self.timeline_command(command, args)).await?,
            "calls" => Box::pin(self.calls_command(command, args)).await?,
            "trust" => Box::pin(self.trust_command(command, args)).await?,
            _ => None,
        })
    }
}

/// What only asks, or sets something to what it already may be. When the connection breaks for a
/// moment, the app tries these again by itself before it bothers anyone.
const HARMLESS_TWICE: [&str; 19] = [
    "account.profile",
    "account.server_keeps",
    "account.set_profile",
    "people.block",
    "people.blocked",
    "people.search",
    "rooms.accept",
    "rooms.archive",
    "rooms.change",
    "rooms.info",
    "rooms.leave",
    "rooms.mark_unread",
    "rooms.mute",
    "rooms.pin",
    "rooms.set_role",
    "timeline.delete",
    "trust.contact",
    "trust.devices",
    "trust.rename_device",
];

/// When this engine began, and a number that goes up. Something that tells how things stand takes
/// one before it looks. Some looks take seconds, on a slow line, and one that was begun later can
/// be ready before them: whoever hears of both knows which one is newer.
pub(crate) fn order() -> [u64; 2] {
    static BEGAN: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        now.map_or(0, |since| since.as_millis().try_into().unwrap_or_default())
    });
    static LOOKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    [
        *BEGAN,
        LOOKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
    ]
}

/// Does the work, and writes down what it is when it doesn't come to its end. Otherwise nobody
/// could tell why nothing new shows.
pub(crate) async fn long<T>(what: &'static str, work: impl Future<Output = T>) -> T {
    let mut work = std::pin::pin!(work);
    let mut takes = 0;
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(10), &mut work).await {
            Ok(done) => {
                if takes > 0 {
                    tracing::warn!("Done after more than {takes} s: {what}");
                }
                return done;
            }
            Err(_) => {
                takes += 10;
                tracing::warn!("Takes more than {takes} s: {what}");
            }
        }
    }
}

pub(crate) fn parse<T: DeserializeOwned>(args: Value) -> Result<T> {
    Ok(serde_json::from_value(args)?)
}

pub(crate) fn done() -> Option<Value> {
    Some(json!({}))
}
