//! Creating accounts, signing in and out, and app lock.

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client, ClientBuildError, SessionChange, SqliteStoreConfig,
    authentication::{SessionTokens, matrix::MatrixSession},
    cross_process_lock::CrossProcessLockConfig,
    encryption::CrossSigningResetAuthType,
    encryption::EncryptionSettings,
    ruma::{
        OwnedDeviceId,
        api::client::{
            account::{change_password, register},
            session::login,
            uiaa::{AuthData, Dummy, Password, RegistrationToken, UserIdentifier},
        },
        assign,
        events::GlobalAccountDataEventType,
    },
    search_index::SearchIndexStoreKind,
};
use matrix_sdk_base::crypto::{CollectStrategy, DecryptionSettings, TrustRequirement};
use matrix_sdk_ui::{
    encryption_sync_service::EncryptionSyncService,
    sync_service::{State as SyncState, SyncService},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use zeroize::Zeroizing;

use crate::{
    Active, Engine, Error, Result,
    disappearing::{millis, now},
    done,
    names::Picture,
    parse,
    vault::{Secret, VaultError},
};

/// How long the lock waits until the other side knows that a check with pictures is over.
const CHECKS_END: Duration = Duration::from_secs(2);
pub(crate) const WAS_APPROVED: &[u8] = b"nacre.was_approved";
/// The user changes the password and signs the others out, which are two steps.
const PASSWORD_BEGUN: &[u8] = b"nacre.password_begun";
/// And so long the goodbye of a call may take then.
const CALL_ENDS: Duration = Duration::from_secs(5);
/// How long the server may take to hear of a sign-out that nobody waits for any more.
const LEAVES_IN: Duration = Duration::from_secs(8);
/// The copies of a server are made at night, and the one before last can be the one that is put back.
const COPY_IS_FROM: u64 = 2 * 24 * 60 * 60 * 1000;
/// So many of the newest events the server tells of each chat. With one alone, Synapse leaves a chat out if that one
/// is from somebody blocked, and what others wrote before it never comes. Fewer than for an open chat, so that
/// opening one still brings the newest once more.
const NEWEST_TOLD: u32 = 10;
/// How long signing out waits for keys that are on their way.
const KEYS_ON_THE_WAY: Duration = Duration::from_secs(5);

/// What someone asked for when the connection broke off.
#[derive(PartialEq)]
pub(crate) struct Unfinished {
    server: String,
    username: String,
    password: Zeroizing<String>,
}

impl Unfinished {
    fn of(args: &Register) -> Self {
        Self {
            server: args.server.trim().to_owned(),
            username: new_name(&args.username),
            password: Zeroizing::new(args.password.clone()),
        }
    }
}

/// The server keeps one use of an invite code for whoever gave it, and knows them by their session.
/// Asked in another one, it says that the code is used up.
pub(crate) struct Kept {
    server: String,
    code: String,
    session: Option<String>,
}

/// On a bad line, a few times before giving up. Only for what may be done twice.
/// Somebody signed in again, and the server hasn't heard everything yet that it has to then.
const GOES_ON: &[u8] = b"nacre.goes_on_after_login";

macro_rules! patiently {
    ($work:expr) => {{
        let mut pauses = [500, 1500, 4000].into_iter();
        let from = Instant::now();
        loop {
            let result: Result<_> = $work.await.map_err(Error::from);
            let offline = result.as_ref().is_err_and(|error| error.code == "offline");
            // On a line that swallows answers one try takes long enough.
            let again = offline && from.elapsed() < Duration::from_secs(15);
            match pauses.next().filter(|_| again) {
                Some(pause) => tokio::time::sleep(Duration::from_millis(pause)).await,
                None => break result,
            }
        }
    }};
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedSession {
    /// The address as it was typed. The server's own page can say where its chats are.
    server: String,
    /// Where that led. With it the app opens without a connection.
    homeserver: Option<url::Url>,
    pub(crate) session: MatrixSession,
    /// The server ended the session. What's on the device stays closed until
    /// the user gives the password again.
    #[serde(default)]
    ended: bool,
    /// The server still has this device, so somebody else used its sign-in: a second copy of this folder, or this
    /// one was put back to an older state.
    #[serde(default)]
    copied: bool,
    /// The user gave the password here, and it isn't known what the server made of it. It ends the older sign-in of
    /// this device then, and nobody else did.
    #[serde(default)]
    again: bool,
    /// When the server last gave this device tokens, in milliseconds since 1970 by this device's
    /// clock. It does so every few minutes.
    #[serde(default)]
    seen: u64,
    /// The same by the server's clock, if that was known. This device's clock can be set in between.
    #[serde(default)]
    seen_there: Option<u64>,
    /// The versions that the databases had the last time.
    #[serde(default)]
    pub(crate) stores: Option<Vec<u8>>,
    /// For which server the user lets somebody on the way read along, if for any. The file about that lies there for
    /// anybody to write, and is only for the time before the sign-in. Nothing from a version that didn't note it here.
    #[serde(default)]
    read_along: Option<Option<String>>,
    /// See `must_stay.rs`.
    #[serde(default)]
    pub(crate) must_stay: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Register {
    server: String,
    username: String,
    password: String,
    name: Option<String>,
    device: Option<String>,
    invite_code: Option<String>,
}

/// The last try can have made the account although its answer got lost, and the server goes by that one: asked once
/// more it would sign them in there, whatever they typed since. Then the account gets the new password, and is signed
/// in to. With another name they hear of it.
async fn made_before(client: &Client, before: &Unfinished, args: &Register) -> Result<bool> {
    let id = matrix_sdk::ruma::DeviceId::new();
    let device = args.device.clone().unwrap_or_else(default_device_name);
    let login = client
        .matrix_auth()
        .login_username(&before.username, &before.password)
        .device_id(id.as_str())
        .initial_device_display_name(&device)
        .request_refresh_token()
        .send();
    if let Err(refused) = login.await.map_err(Error::from) {
        return if refused.is_for_now() {
            Err(refused)
        } else {
            Ok(false)
        };
    }
    if before.username != new_name(&args.username) {
        if let Err(error) = client.logout().await {
            tracing::info!("A device of an account that was made before stays: {error}");
        }
        let name = &before.username;
        return Err(Error::new(
            "name_taken",
            format!(
                "Your last try did make an account: “{name}”, with the password that you typed then. Sign in with these."
            ),
        ));
    }
    let request = assign!(change_password::v3::Request::new(args.password.clone()), {
        auth: Some(password_auth(client, &before.password, None)),
        logout_devices: false,
    });
    client.send(request).await?;
    Ok(true)
}

#[derive(Deserialize)]
struct Login {
    server: String,
    username: String,
    password: String,
    device: Option<String>,
}

#[derive(Deserialize)]
struct Passcode {
    passcode: Option<String>,
}

#[derive(Deserialize)]
struct NewPasscode {
    /// Nothing turns app lock off.
    passcode: Option<String>,
    /// The one in use, when app lock is on.
    current: Option<String>,
}

/// What shows that the owner holds the device, and not someone who found it open. Not the passcode,
/// which belongs to this device alone and can be changed on it.
#[derive(Deserialize)]
struct Prove {
    password: Option<String>,
}

/// How long the owner has after that.
const PROOF_LASTS: Duration = Duration::from_secs(5 * 60);

fn is_fresh(age: Duration) -> bool {
    age < PROOF_LASTS
}
/// How long the logs of the databases may keep what was deleted.
const LOGS_LAST: Duration = Duration::from_secs(60);

async fn empty_logs(store: std::path::PathBuf) {
    let emptied = tokio::task::spawn_blocking(move || matrix_sdk::empty_logs(&store)).await;
    if let Ok(Err(error)) = emptied {
        tracing::debug!("A log couldn't be emptied, so later: {error}");
    }
}

#[derive(Deserialize)]
struct ChangePassword {
    old: String,
    new: String,
    /// The user's other devices clear themselves then.
    #[serde(default)]
    sign_out_others: bool,
}

#[derive(Deserialize)]
struct WithPassword {
    password: String,
}

#[derive(Deserialize)]
struct Profile {
    name: Option<String>,
    /// Base64 of a picture, or an empty string to remove it.
    picture: Option<String>,
    mime: Option<String>,
}

impl Engine {
    pub(crate) async fn account_command(
        &self,
        command: &str,
        args: Value,
    ) -> Result<Option<Value>> {
        Ok(match command {
            "app.start" => {
                #[derive(Default, Deserialize)]
                struct Start {
                    /// Nothing stood on the screen before.
                    #[serde(default)]
                    new_page: bool,
                }
                let Start { new_page } = parse(args)?;
                // The system can end the page of an app that nobody looks at, and load it anew when
                // somebody opens the app. This part goes on meanwhile, and nobody says how long that was.
                if new_page && self.0.key.read().await.is_some() {
                    Box::pin(self.lock(None)).await?;
                }
                Some(Box::pin(self.start()).await?)
            }
            "app.unlock" => {
                let Passcode { passcode } = parse(args)?;
                Box::pin(self.unlock(passcode.as_deref())).await?;
                self.tell_who_tried();
                Some(Box::pin(self.state()).await?)
            }
            // What's on the device can't be opened any more. The user gives it up.
            "app.clear" => {
                match Box::pin(self.start()).await? {
                    state if state["phase"] == "damaged" => (),
                    _ => return Err(Error::bad_request("Nothing is damaged")),
                }
                let _guard = self.0.switching.lock().await;
                Box::pin(self.wipe()).await?;
                Some(Box::pin(self.state()).await?)
            }
            // The device slept, or is in another network. The old connection can be dead by now, and
            // nothing would come over it until it's given up.
            "app.wake" => {
                // On a phone that comes back the app lock can close the account at this very moment.
                // Started after that, the old account would go on for ever behind the lock.
                let _guard = self.0.switching.lock().await;
                let active = self.active().await?;
                // First: what is being sent right now mustn't take the old news for new ones.
                active.news.missed();
                active.client.use_new_connections(crate::http::client());
                active.sync.stop().await;
                active.news.missed();
                active.look_at_endings();
                active.sync.start().await;
                active.client.send_queue().set_enabled(true).await;
                // The interface compares the times of messages with when it slept.
                Some(json!({ "ahead": crate::clock::ahead() }))
            }
            // A phone lets an app run on only for a moment once it isn't shown.
            "account.heard_it_went_back" => {
                let active = self.active().await?;
                self.heard_it_went_back(&active).await?;
                done()
            }
            "app.rest" => {
                empty_logs(self.store_dir()).await;
                if let Ok(active) = self.active().await {
                    active.write_what_waits().await;
                    // An iPhone gives half a minute, in which news still come and go. After that nothing empties them
                    // until somebody opens the app again.
                    let store = self.store_dir();
                    active.spawn(async move {
                        tokio::time::sleep(Duration::from_secs(20)).await;
                        empty_logs(store).await;
                    });
                }
                done()
            }
            "app.lock" => {
                #[derive(Deserialize)]
                struct Lock {
                    /// The last words that aren't saved yet. A phone can stop the page between two
                    /// commands, and then the app would stay open.
                    draft: Option<Value>,
                }
                let Lock { draft } = parse(args)?;
                Box::pin(self.lock(draft)).await?;
                done()
            }
            "app.set_passcode" => {
                let NewPasscode { passcode, current } = parse(args)?;
                if passcode.as_deref().is_some_and(is_short) {
                    return Err(Error::new("weak_passcode", "Use at least 6 characters."));
                }
                // Clearing this device makes a new key. The old one mustn't take its place again.
                let _guard = self.0.switching.lock().await;
                let key = self.key().await?;
                if self.0.vault.has_passcode()? {
                    self.check_passcode(current).await?;
                    self.tell_who_tried();
                }
                let vault_engine = self.clone();
                tokio::task::spawn_blocking(move || {
                    vault_engine.0.vault.set_passcode(&key, passcode.as_deref())
                })
                .await
                .expect("no panic")?;
                self.0.short_passcode.store(false, Ordering::SeqCst);
                self.emit("app.state", Box::pin(self.state()).await?);
                done()
            }
            // Before something that makes the app lock weaker. Whoever holds the open app for a moment could
            // keep it open for later.
            "app.check_passcode" => {
                let Passcode { passcode } = parse(args)?;
                if self.0.vault.has_passcode()? {
                    self.key().await?;
                    self.check_passcode(passcode).await?;
                    self.tell_who_tried();
                }
                done()
            }
            // Someone forgot their passcode. Everything on this device goes, unread.
            "app.forget" => {
                let _guard = self.0.switching.lock().await;
                if self.0.key.read().await.is_some() {
                    return Err(Error::bad_request("The app isn’t locked"));
                }
                Box::pin(self.wipe()).await?;
                done()
            }
            "app.state" => Some(Box::pin(self.state()).await?),
            // The user lets somebody on the way to the server read along, or not any more.
            "app.let_read_along" => {
                #[derive(Deserialize)]
                struct Allow {
                    on: bool,
                    /// Before somebody is signed in: where they want to.
                    server: Option<String>,
                    passcode: Option<String>,
                }
                let Allow {
                    on,
                    server,
                    passcode,
                } = parse(args)?;
                let _guard = self.0.switching.lock().await;
                // Nobody decides that on the lock screen.
                self.key().await?;
                // It lasts, and the next password would be read, too.
                if on && self.0.vault.has_passcode()? {
                    self.check_passcode(passcode).await?;
                    self.tell_who_tried();
                }
                let saved = self.saved_session().await.map(|saved| saved.server);
                let server = saved.or(server).unwrap_or_default();
                crate::http::choose(&self.0.dir, Some(&*server).filter(|_| on))?;
                let key = self.key().await?;
                self.change_saved(&key, |saved| saved.read_along = Some(crate::http::chosen()))?;
                if let Ok(active) = self.active().await {
                    active.client.use_new_connections(crate::http::client());
                    active.sync.stop().await;
                    active.news.missed();
                    active.sync.start().await;
                }
                let state = Box::pin(self.state()).await?;
                self.emit("app.state", &state);
                Some(state)
            }
            "account.register" => {
                Box::pin(self.register(parse(args)?)).await?;
                Some(Box::pin(self.state()).await?)
            }
            "account.login" => {
                Box::pin(self.login(parse(args)?)).await?;
                Some(Box::pin(self.state()).await?)
            }
            // For how many days the server keeps messages, if it says so.
            "account.server_keeps" => {
                let active = self.active().await?;
                let days = Box::pin(self.server_kept(&active)).await;
                Some(json!({ "days": days, "now": crate::clock::there() }))
            }
            // The newest version of the app that people can get, if the server says so.
            "app.newest" => {
                let active = self.active().await?;
                Some(json!({ "version": self.newest_app(&active).await? }))
            }
            // Whether others see what this person has read. It's the same on all of their devices.
            "account.receipts" => {
                let active = self.active().await?;
                let on = crate::aside::receipts(&active.client).await?;
                Some(json!({ "on": on }))
            }
            "account.set_receipts" => {
                #[derive(serde::Deserialize)]
                struct Choice {
                    on: bool,
                }
                let Choice { on } = parse(args)?;
                let active = self.active().await?;
                Box::pin(crate::aside::set_receipts(&active, on)).await?;
                done()
            }
            "account.absences" => {
                let active = self.active().await?;
                Some(json!(Box::pin(self.absences(&active)).await))
            }
            "account.logout" => {
                let _guard = self.0.switching.lock().await;
                let Ok(active) = self.active().await else {
                    // The server ended the session before. What's left goes.
                    self.key().await?;
                    let was_there = self.has_session().await.unwrap_or(true);
                    Box::pin(self.wipe()).await?;
                    // Pressed once more, while signing out took long: it's done by now.
                    if !was_there {
                        return Ok(Some(json!({ "still_listed": false, "asked": false })));
                    }
                    // Nobody has told the server, and it may still have the device in the list.
                    return Ok(Some(json!({ "still_listed": true, "asked": false })));
                };
                // From here on it counts, also if the app is closed in the middle.
                self.note_leaving();
                let _ = tokio::time::timeout(CALL_ENDS, Box::pin(self.leave_call(&active))).await;
                active.sync.stop().await;
                let _ = tokio::time::timeout(KEYS_ON_THE_WAY, Box::pin(last_keys(&active))).await;
                // The newest keys may not be in the backup yet, and this is the
                // last chance.
                let last = async {
                    let _turn = active.backup.lock().await;
                    let backup = active.client.encryption().symmetric_backup();
                    backup.upload().await.is_ok()
                };
                let _ = tokio::time::timeout(Duration::from_secs(15), last).await;
                // Signing out goes on when the server can't be reached. The
                // keys leave this device either way.
                let saved = self.saved_session().await;
                let last = tokio::time::timeout(
                    Duration::from_secs(8),
                    // Not kept under a name of its own: it holds the account, which ends below.
                    active.client.matrix_auth().logout(),
                )
                .await;
                // It's in the list of devices until the server hears of it.
                let still_listed = match last {
                    Ok(Ok(_)) => false,
                    Ok(Err(error)) => match Error::from(error) {
                        // The sign-in is over, but the device can still be there.
                        error if error.code == "signed_out" => is_still_listed(saved).await,
                        error => error.is_for_now(),
                    },
                    Err(_) => true,
                };
                drop(active);
                Box::pin(self.wipe()).await?;
                Some(json!({ "still_listed": still_listed }))
            }
            // What someone wrote and what hasn't been sent goes with the account.
            "account.unsent" => {
                let active = self.active().await?;
                let store = active.client.state_store();
                let mut unsent = 0;
                for room in store.load_rooms_with_unsent_requests().await? {
                    unsent += store.load_send_queue_requests(&room).await?.len();
                }
                // What only this device can open goes as well, unless the server has the keys by now.
                let keys = async {
                    let _turn = active.backup.lock().await;
                    let backup = active.client.encryption().symmetric_backup();
                    // A device that was never approved has nothing that only it can open.
                    let own = active.client.encryption().get_own_device().await;
                    let is_approved =
                        matches!(own, Ok(Some(own)) if own.is_cross_signed_by_owner());
                    if !is_approved && backup.version().await?.is_none() {
                        return Ok(false);
                    }
                    // The server can also say that there's no backup any more.
                    Ok::<_, Error>(!backup.is_enabled().await? || backup.upload().await.is_err())
                };
                let keys = tokio::time::timeout(Duration::from_secs(5), keys).await;
                let keys_behind = keys.map_or(Ok(true), |behind| behind)?;
                let others = crate::trust::own_other_devices(&active.client).await?;
                let own = active.client.encryption().get_own_device().await?;
                let is_approved = own.is_some_and(|own| own.is_cross_signed_by_owner());
                let only_device = is_approved && others.is_empty();
                Some(json!({
                    "unsent": unsent, "keys_behind": keys_behind, "only_device": only_device,
                }))
            }
            "account.change_password" => {
                let ChangePassword {
                    old,
                    new,
                    sign_out_others,
                } = parse(args)?;
                let client = self.active().await?.client.clone();
                if old == new {
                    return Err(Error::new("same", "That’s the one you have already."));
                }
                let change = async |known: &str| {
                    let request = assign!(change_password::v3::Request::new(new.clone()), {
                        auth: Some(password_auth(&client, known, None)),
                        // It would forget how this device renews its sign-in too, and that would
                        // be signed out a few minutes later.
                        logout_devices: false,
                    });
                    client.send(request).await.map(drop).map_err(wrong_password)
                };
                let is_wrong = |error: &Error| error.code == "wrong_password";
                // The server says whether it takes the new password before it asks for the old one. The
                // other devices clear themselves when they're signed out, and that would be for nothing.
                let mut is_changed = false;
                if sign_out_others {
                    let request = assign!(change_password::v3::Request::new(new.clone()), {
                        logout_devices: false,
                    });
                    match client.send(request).await {
                        Ok(_) => is_changed = true,
                        Err(error) if error.as_uiaa_response().is_some() => (),
                        Err(error) => return Err(error.into()),
                    }
                }
                let mut old = if is_changed { new.clone() } else { old };
                // First, because the app can be closed between the two, and then nobody would hear
                // that whoever knew the old password is still in.
                if sign_out_others {
                    let store = client.state_store();
                    let before = store.set_custom_value(PASSWORD_BEGUN, vec![1]).await?;
                    let mut gone = Box::pin(self.sign_out_others_of(&client, &old)).await;
                    // An earlier try can have worked without an answer.
                    if let Err(error) = gone {
                        let error = wrong_password(error);
                        gone = Err(error);
                        if gone.as_ref().is_err_and(is_wrong) {
                            match Box::pin(self.sign_out_others_of(&client, &new)).await {
                                Ok(()) => {
                                    gone = Ok(());
                                    old.clone_from(&new);
                                }
                                Err(error) if error.may_have_worked() => gone = Err(error),
                                Err(_) => (),
                            }
                        }
                    }
                    if let Err(error) = gone {
                        // An earlier try can still be unclear.
                        if before.is_none() {
                            if error.may_have_worked() {
                                return Err(Error::new(
                                    "others_unclear",
                                    "Your password is still the old one. The server didn’t say whether your other devices are signed out. Try again.",
                                ));
                            }
                            store.remove_custom_value(PASSWORD_BEGUN).await?;
                        }
                        return Err(error);
                    }
                }
                let mut result = change(&old).await;
                if result.as_ref().is_err_and(is_wrong) && change(&new).await.is_ok() {
                    result = Ok(());
                }
                // Without an answer nobody knows which password counts now. The server takes the
                // new one from whoever shows the new one, so that is how it says. The first try can
                // still be on its way there: too late for this question, and in time to make the old
                // password wrong. So the new one is shown once more.
                if result.as_ref().is_err_and(|error| error.code == "offline") {
                    for known in [&new, &old, &new] {
                        result = patiently!(change(known));
                        if !result.as_ref().is_err_and(is_wrong) {
                            break;
                        }
                    }
                }
                if sign_out_others
                    && let Err(error) = &result
                    && !["locked", "signed_out"].contains(&error.code)
                    && !error.may_have_worked()
                {
                    // Or they'd think that nothing has happened yet.
                    return Err(Error::new(
                        "others_out",
                        format!(
                            "Your other devices are signed out, but your password is still the old one. {}",
                            error.message
                        ),
                    ));
                }
                result?;
                // It's changed, whatever goes wrong from here on. The app can have locked at this moment.
                let noted = client.state_store();
                if let Err(error) = noted.remove_custom_value(PASSWORD_BEGUN).await {
                    tracing::warn!("It isn't noted that the password is changed: {error}");
                }
                if let Err(error) = Box::pin(self.password_is_settled()).await {
                    tracing::info!("The account was closed meanwhile: {error}");
                }
                // Whoever has signed in meanwhile, with the old one.
                if sign_out_others
                    && let Err(error) = Box::pin(self.sign_out_others_of(&client, &new)).await
                {
                    tracing::warn!("Nobody knows who signed in meanwhile: {error}");
                    return Err(Error::new(
                        "others_stay",
                        "Your password is changed, and your other devices are signed out. Nacre couldn’t check whether one signed in just then, so look under Devices.",
                    ));
                }
                done()
            }
            // The user knows, and leaves it as it is.
            "account.leave_password" => {
                Box::pin(self.password_is_settled()).await?;
                done()
            }
            // The server ended the session, and what this device holds is still here.
            "account.sign_in_again" => {
                let WithPassword { password } = parse(args)?;
                Box::pin(self.sign_in_again(&password)).await?;
                Some(Box::pin(self.state()).await?)
            }
            // Before something that only the owner may do.
            "account.prove" => {
                let Prove { password } = parse(args)?;
                let password = password.ok_or_else(not_proven)?;
                let begins = self.closed_so_far();
                let client = self.active().await?.client.clone();
                check_password(&client, &password).await?;
                self.was_proven(begins);
                done()
            }
            "account.delete" => {
                let WithPassword { password } = parse(args)?;
                let _deleting = self.0.deleting.lock().await;
                // Pressed once more, while it took long: the account is gone by now.
                if self.active().await.is_err() && !self.has_session().await? {
                    return Ok(done());
                }
                let begins = self.closed_so_far();
                let active = self.active().await?;
                let told = Box::pin(crate::rooms::hand_all_over(&active.client, &password)).await?;
                let auth = password_auth(&active.client, &password, None);
                self.note_deleting();
                // Not kept under a name of its own: it holds the account, which ends below.
                let deleted = active
                    .client
                    .account()
                    .deactivate(None, Some(auth), true)
                    .await;
                if let Err(error) = deleted.map_err(wrong_password) {
                    // The app was locked, or the server ended this session while it was still at it. That ended the
                    // question, and there's nobody left to ask another one for.
                    if self.closed_so_far() != begins {
                        drop(active);
                        let is_gone = !self.has_session().await.unwrap_or(true);
                        return if is_gone { Ok(done()) } else { Err(error) };
                    }
                    // The answer can get lost. With the account, its session is gone too.
                    let known = patiently!(active.client.whoami());
                    if error.code != "offline"
                        || !known.is_err_and(|error| error.code == "signed_out")
                    {
                        // The server said no. Without an answer the next one says what became of it.
                        if !error.may_have_worked() {
                            self.isnt_deleted();
                            active.spawn(async move {
                                for room in told {
                                    crate::rooms::stay_after_all(&room).await;
                                }
                            });
                        }
                        return Err(error);
                    }
                }
                // Not before: the server can take its time, and the app has to be able to lock.
                let _guard = self.0.switching.lock().await;
                let is_same = self
                    .active()
                    .await
                    .is_ok_and(|now| Arc::ptr_eq(&now, &active));
                if is_same {
                    self.note_leaving();
                    active.sync.stop().await;
                    drop(active);
                    Box::pin(self.wipe()).await?;
                }
                // Once it's unlocked it hears that the account is gone, see `note_deleting`.
                done()
            }
            "account.profile" => Some(self.own_profile(&self.active().await?.client).await?),
            "account.set_profile" => {
                use base64::{Engine as _, engine::general_purpose::STANDARD};
                let Profile {
                    name,
                    picture,
                    mime,
                } = parse(args)?;
                let client = self.active().await?.client.clone();
                let account = client.account();
                let mut is_news = false;
                if let Some(name) = name {
                    if !name.is_empty() && crate::timeline::says_nothing(&name) {
                        return Err(Error::bad_request("That name can’t be seen."));
                    }
                    let wish = Wish {
                        name: Some(name.trim().to_owned()),
                        ..Default::default()
                    };
                    let change = account.set_display_name(Some(name.trim()));
                    wish.come_true(&client, change).await?;
                    is_news = true;
                }
                match picture.as_deref() {
                    Some("") => {
                        let wish = Wish {
                            picture: Some(Picture::none()),
                            ..Default::default()
                        };
                        let change = account.set_avatar_url(None);
                        wish.come_true(&client, change).await?;
                        is_news = true;
                    }
                    Some(picture) => {
                        let mime = mime.as_deref().unwrap_or("image/jpeg").parse();
                        let mime = mime.map_err(|_| Error::bad_request("Unknown picture type"))?;
                        let bytes = STANDARD
                            .decode(picture)
                            .map_err(|_| Error::bad_request("The picture is damaged"))?;
                        let said = Picture::of("", &bytes);
                        let upload = client.media().upload(&mime, bytes, None);
                        let address = crate::error::soon(upload).await?.content_uri;
                        let url = address.to_string();
                        let wish = Wish {
                            picture: Some(Picture { url, ..said }),
                            ..Default::default()
                        };
                        let change = account.set_avatar_url(Some(&address));
                        wish.come_true(&client, change).await?;
                        is_news = true;
                    }
                    None => (),
                }
                if is_news {
                    // From here on it's the server that knows. If this failed, what was there before still holds.
                    let _ = client.state_store().remove_custom_value(OWN_PROFILE).await;
                    crate::names::tell(&client);
                }
                done()
            }
            _ => None,
        })
    }

    pub(crate) async fn key(&self) -> Result<Secret> {
        self.0
            .key
            .read()
            .await
            .clone()
            .ok_or_else(|| Error::new("locked", "Unlock the app first."))
    }

    async fn check_passcode(&self, passcode: Option<String>) -> Result<()> {
        let engine = self.clone();
        tokio::task::spawn_blocking(move || engine.0.vault.open(passcode.as_deref()))
            .await
            .expect("no panic")?;
        Ok(())
    }

    fn tell_who_tried(&self) {
        if let Some(tried) = self.0.vault.take_tried() {
            self.emit("app.passcodes_tried", tried);
        }
    }

    /// For something that only the owner may do, and only a while after they showed who they are.
    pub(crate) fn must_be_proven(&self) -> Result<()> {
        let proven = *self.0.proven.lock().expect("not poisoned");
        match proven {
            Some(at) if is_fresh(at.elapsed()) => Ok(()),
            _ => Err(not_proven()),
        }
    }

    pub(crate) fn not_proven_any_more(&self) {
        *self.0.proven.lock().expect("not poisoned") = None;
    }

    /// How often the app was closed or locked. For [`Self::was_proven`], before the server is asked.
    pub(crate) fn closed_so_far(&self) -> u64 {
        self.0.closed.load(Ordering::SeqCst)
    }

    /// The password was right. If the app was locked while the server answered, that counts for nothing any more.
    pub(crate) fn was_proven(&self, begins: u64) {
        let mut proven = self.0.proven.lock().expect("not poisoned");
        if self.closed_so_far() == begins {
            *proven = Some(crate::steady::Steady::now());
        }
    }

    /// Nothing happens without a passcode.
    async fn lock(&self, draft: Option<Value>) -> Result<()> {
        let _guard = self.0.switching.lock().await;
        // The page asks only when there is one. If that can't be read right now, the app doesn't stay
        // open for it.
        if self.0.vault.has_passcode().unwrap_or(true) {
            if let Some(draft) = draft {
                let saved = Box::pin(self.save_draft(draft));
                let _ = tokio::time::timeout(Duration::from_secs(2), saved).await;
            }
            self.close().await;
            *self.0.key.write().await = None;
            self.emit("app.state", self.state().await?);
        }
        Ok(())
    }

    async fn start(&self) -> Result<Value> {
        let start = async {
            // A page that is loaded again starts the app once more, also while somebody signs out.
            let leaving = self.0.switching.lock().await;
            if self.leaving().exists() && self.0.active.read().await.is_none() {
                // The user signed out, and the app was closed before that was done.
                let mut knows = false;
                if !self.0.vault.has_passcode().unwrap_or(true) {
                    // The key storage can be asked for something, and that can wait for the person.
                    let engine = self.clone();
                    let key = tokio::task::spawn_blocking(move || engine.0.vault.open(None));
                    *self.0.key.write().await = key.await.expect("no panic").ok();
                    knows = self.tell_that_its_left().await;
                }
                self.wipe().await?;
                if !knows {
                    self.emit("account.still_listed", json!({}));
                }
            }
            drop(leaving);
            if !self.0.vault.has_passcode()? {
                Box::pin(self.unlock(None)).await?;
            }
            self.state().await
        };
        match start.await {
            Err(error) if error.code == "damaged" => {
                Ok(json!({ "phase": "damaged", "has_passcode": false }))
            }
            started => started,
        }
    }

    async fn unlock(&self, passcode: Option<&str>) -> Result<()> {
        let _guard = self.0.switching.lock().await;
        // Also if it's open already, for example because only the answer to the last try failed.
        let is_locked = self.0.key.read().await.is_none();
        if is_locked || self.0.vault.has_passcode().unwrap_or(true) {
            let engine = self.clone();
            let short = passcode.is_some_and(is_short);
            let passcode = passcode.map(ToOwned::to_owned);
            let key = tokio::task::spawn_blocking(move || engine.0.vault.open(passcode.as_deref()))
                .await
                .expect("no panic")?;
            *self.0.key.write().await = Some(key);
            self.0.short_passcode.store(short, Ordering::SeqCst);
        }
        if self.0.active.read().await.is_none()
            && let Err(error) = self.open_saved().await
        {
            // Not half open: the next try asks for the passcode again. Nor does the account run on behind it.
            if self.0.vault.has_passcode().unwrap_or(true) {
                self.close().await;
                *self.0.key.write().await = None;
                let locked = || json!({ "phase": "locked", "has_passcode": true });
                let state = self.state().await.unwrap_or_else(|_| locked());
                self.emit("app.state", state);
            }
            return Err(error);
        }
        Ok(())
    }

    async fn open_saved(&self) -> Result<()> {
        let key = self.key().await?;
        let Some(saved) = self.0.vault.load::<SavedSession>(&key, "session")? else {
            // The app may have ended while it cleared this device.
            // Nobody cleared it, if there's still the mark that somebody was signed in. Then that one file went by
            // something else, and the chats mustn't go for that.
            if self.signed_in().exists() {
                return Err(VaultError::Damaged.into());
            }
            if self.store_dir().exists() || self.0.dir.join("search").exists() {
                self.wipe().await?;
            }
            return Ok(());
        };
        self.note_signed_in();
        if saved.ended {
            self.watch_end(saved);
            return Ok(());
        }
        let _opening = Opening::new(&self.0.opening);
        if saved.read_along.is_none() {
            let allowed = crate::http::chosen();
            self.change_saved(&key, |saved| saved.read_along = Some(allowed))?;
        }
        let known = saved.homeserver.is_some();
        let client = self
            .client(&saved.server, saved.homeserver.as_ref())
            .await?;
        self.look_what_is_gone(&client, &saved).await?;
        Box::pin(client.restore_session(saved.session)).await?;
        let goes_on = client.state_store().get_custom_value(GOES_ON).await;
        if matches!(goes_on, Ok(Some(_))) {
            // Nobody waits long for that at every start.
            let goes_on = Box::pin(Self::go_on_after_login(&client));
            let _ = tokio::time::timeout(Duration::from_secs(10), goes_on).await;
        }
        if let Err(error) = Box::pin(self.open(client.clone())).await {
            // The next try opens another one on the same files.
            if self.0.active.read().await.is_none() {
                client.end().await;
            }
            return Err(error);
        }
        if known {
            self.watch_address(&saved.server).await;
        } else {
            let found = client.homeserver();
            self.change_saved(&key, |saved| saved.homeserver = Some(found))?;
        }
        Ok(())
    }

    /// What the interface should show.
    /// It says when it was begun, like the list of chats: what waited for the disk in between can
    /// come after what is newer.
    pub(crate) async fn state(&self) -> Result<Value> {
        let order = crate::order();
        let mut state = self.state_now().await?;
        state["order"] = json!(order);
        Ok(state)
    }

    async fn state_now(&self) -> Result<Value> {
        let has_passcode = self.0.vault.has_passcode()?;
        if self.0.key.read().await.is_none() {
            return Ok(json!({ "phase": "locked", "has_passcode": has_passcode }));
        }
        let Ok(active) = self.active().await else {
            if self.0.opening.load(Ordering::Relaxed) {
                return Ok(json!({ "phase": "starting", "has_passcode": has_passcode }));
            }
            return Ok(match self.session_for_sure().await? {
                Some(saved) if saved.ended || self.has_ended(&saved) => json!({
                    "phase": "needs_password",
                    "has_passcode": has_passcode,
                    "account": saved.session.meta.user_id,
                    "copied": saved.copied,
                    "read_along": saved.read_along.clone().unwrap_or_else(crate::http::chosen).is_some(),
                }),
                // An account that is saved but couldn't be opened isn't gone. The page tries again.
                Some(_) => json!({ "phase": "starting", "has_passcode": has_passcode }),
                None => json!({ "phase": "signed_out", "has_passcode": has_passcode }),
            });
        };
        let client = &active.client;
        let identity = crate::trust::own_fingerprint(client).await?;
        let protection = self.protection(client).await?;
        let replaced = self
            .is_replaced(client, protection.phase(), identity)
            .await?;
        Ok(json!({
            "phase": protection.phase(),
            "replaced": replaced,
            "has_passcode": has_passcode,
            // From before six characters were asked for.
            "short_passcode": has_passcode && self.0.short_passcode.load(Ordering::SeqCst),
            "user_id": client.user_id(),
            "device_id": client.device_id(),
            "server": client.homeserver(),
            "recovery_made": protection.phase() == "needs_recovery" && self.made_recovery(client).await,
            "protection": protection,
            "new_devices": crate::devices::to_ask_about(client).await?,
            "sign_ins": crate::sign_ins::to_ask_about(client).await?,
            "blocked_before": crate::blocked::unclear(client).await?,
            "password_waits": active.password_waits.load(Ordering::Relaxed),
            "connection": connection_name(&active.sync.state().get()),
            "read_along": crate::http::may_be_read_along(),
        }))
    }

    /// Whether this device was approved once, and the user has another identity now: somebody has started over. With the
    /// same identity only this device lost its keys. The server can do that by showing another one for a moment.
    async fn is_replaced(
        &self,
        client: &Client,
        phase: &str,
        // Before it was looked whether this device is approved.
        looked_at: Option<String>,
    ) -> Result<bool> {
        let store = client.state_store();
        let before = store.get_custom_value(WAS_APPROVED).await?;
        let now = crate::trust::own_fingerprint(client).await?;
        if now != looked_at {
            // It came in between. The next look knows more.
            return Ok(false);
        }
        let now = now.map(String::into_bytes);
        if phase != "needs_approval" {
            if let Some(now) = now.filter(|now| before.as_ref() != Some(now)) {
                if before.is_some_and(|before| before != [1]) {
                    crate::trust::note_other_identity(client).await?;
                }
                store.set_custom_value(WAS_APPROVED, now).await?;
            }
            return Ok(false);
        }
        // An earlier version only noted that it was.
        Ok(before.is_some_and(|before| before == [1] || now.is_some_and(|now| now != before)))
    }

    /// What couldn't be written down says so until the app is closed.
    fn has_ended(&self, saved: &SavedSession) -> bool {
        let ended = self.0.ended.lock().expect("not poisoned");
        ended.as_deref() == Some(saved.session.meta.user_id.as_str())
    }

    pub(crate) fn store_dir(&self) -> std::path::PathBuf {
        self.0.dir.join("store")
    }

    /// `known` is where the chats of this server were the last time.
    async fn client(&self, server: &str, known: Option<&url::Url>) -> Result<Client> {
        let key = self.key().await?;
        let server = server.trim();
        let url = if server.contains("://") {
            server.to_owned()
        } else {
            format!("https://{server}")
        };
        let url = url::Url::parse(&url)
            .map_err(|_| Error::new("bad_server", "That isn’t a server address."))?;
        let local = crate::http::is_local(&url);
        if url.scheme() != "https" && !local {
            return Err(Error::new("bad_server", "The server has to use https."));
        }
        let saved = self.saved_session().await;
        // What the user said while signed in counts, and not the open file.
        if let Some(allowed) = saved.as_ref().and_then(|saved| saved.read_along.as_ref())
            && *allowed != crate::http::chosen()
        {
            crate::http::choose(&self.0.dir, allowed.as_deref())?;
        }
        // The user said yes to something else.
        if crate::http::may_be_read_along() && !crate::http::is_chosen(server) {
            crate::http::choose(&self.0.dir, None)?;
        }

        use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
        // Four connections for each of the four databases. The usual number grows with the
        // processor, and an iPhone allows an app only 256 open files.
        let store = SqliteStoreConfig::new(self.store_dir())
            .key(Some(&*key))
            .at_least(&saved.and_then(|saved| saved.stores).unwrap_or_default())
            .pool_max_size(4);
        let index_key = STANDARD_NO_PAD.encode(*key);
        let builder = Client::builder();
        let builder = match known {
            Some(known) => builder.homeserver_url(known),
            None if local => builder.homeserver_url(&url),
            None => builder.server_name_or_homeserver_url(url.as_str()),
        };
        let client = builder
            .http_client(crate::http::client())
            // No other program opens these databases. Otherwise each small thing would write a lock
            // into them first, and again and again for as long as it takes.
            .cross_process_store_config(CrossProcessLockConfig::SingleProcess)
            .sqlite_store_with_config_and_cache_path(store, None::<&std::path::Path>)
            .search_index_store(SearchIndexStoreKind::EncryptedDirectory(
                self.0.dir.join("search"),
                index_key,
            ))
            .handle_refresh_tokens()
            // Only the address found below is used, not one that comes with the sign-in.
            .respect_login_well_known(false)
            // After a long time away the server shows only the newest message of each chat. The
            // others are fetched until the last one that was read, or nobody could count them.
            .with_enable_automatic_back_pagination(true)
            // Whoever is invited doesn't get the keys of what was said before.
            .with_enable_share_history_on_invite(false)
            .with_encryption_settings(EncryptionSettings {
                auto_enable_cross_signing: false,
                auto_enable_backups: false,
                ..Default::default()
            })
            // Only devices that their owner has approved get keys, and only
            // messages from such devices are shown.
            .with_room_key_recipient_strategy(CollectStrategy::IdentityBasedStrategy)
            .with_decryption_settings(DecryptionSettings {
                sender_device_trust_requirement: TrustRequirement::CrossSigned,
            })
            .build();
        // Nothing answers at a wrong address, and that took four minutes.
        let limit = if known.is_some() { 600 } else { 40 };
        let client = async {
            let client = Box::pin(client).await;
            // An address that was typed in full is only asked with the first question.
            if known.is_none()
                && let Ok(client) = &client
                && let Err(error) = client.server_versions().await
                && is_timeout(&error)
            {
                return Err(ClientBuildError::Http(error));
            }
            client
        };
        let client = tokio::time::timeout(Duration::from_secs(limit), Box::pin(client)).await;
        let client = client.map_err(|_| {
            Error::new(
                "bad_server",
                "Nothing answers there. Check the address and your connection.",
            )
        })?;
        // Whoever reads along answers, and the two questions about it would wait as long again.
        let silent = matches!(&client, Err(ClientBuildError::Http(error)) if is_timeout(error));
        if client.is_err() && !silent && crate::http::is_read_along_to(&url).await {
            return Err(Error::new(
                "read_along",
                "Something between this device and the server opens the encrypted connection, so Nacre doesn’t connect.",
            ));
        }
        let client = client.map_err(|error| {
            tracing::warn!("Couldn't reach the server: {error}");
            // The databases are opened here as well.
            crate::error::of_a_full_disk(&error).unwrap_or_else(|| match error {
                ClientBuildError::SqliteStore(error) => crate::error::of_a_store(&error),
                ClientBuildError::Http(_) => Error::new(
                    "bad_server",
                    "Nothing answers there. Check the address, your connection and the clock of this device.",
                ),
                _ => Error::new("bad_server", "No chat server answers at that address."),
            })
        })?;
        // The address that was typed may lead to another one. Nothing secret
        // was sent yet.
        if client.homeserver().scheme() != "https" && !local {
            return Err(Error::new(
                "bad_server",
                "That server wants to be reached without https, so nothing is sent to it.",
            ));
        }
        let engine = self.clone();
        client.set_keep_tokens_callback(Box::new(move |tokens| {
            engine
                .keep_tokens(tokens)
                .map_err(|error| error.message.into())
        }))?;
        Ok(client)
    }

    async fn register(&self, args: Register) -> Result<()> {
        let _guard = self.0.switching.lock().await;
        let left = self.half_done(&args.server, &args.username).await;
        self.must_be_signed_out().await?;
        // The server says the same, but only after it has taken the invite code.
        if crate::looks::sounds_official(&args.username) {
            return Err(Error::new("name_taken", "That username is taken."));
        }
        let this = Unfinished::of(&args);
        // Without a connection this ends here, and what is known about the last try stays.
        let client = self.client(&args.server, None).await?;
        let before = self.0.unfinished.lock().expect("not poisoned").take();
        let made = match &before {
            Some(before) if before.server == this.server && *before != this => {
                Box::pin(made_before(&client, before, &args)).await
            }
            _ => Ok(false),
        };
        let made = match made {
            Ok(made) => made,
            Err(error) => {
                if error.code != "name_taken" {
                    *self.0.unfinished.lock().expect("not poisoned") = before;
                }
                return Err(error);
            }
        };
        let tried = before.as_ref() == Some(&this);
        let result = Box::pin(self.make_account(client, &args, tried, made, left));
        let result = result.await;
        // The server can have made the account although its answer got lost. The next try would
        // hear that the name is taken, by nobody else than the one who asks. The same goes for a step
        // after that which fails. Only the right password shows that it's theirs.
        if result
            .as_ref()
            .is_err_and(|error| error.code != "name_taken")
        {
            *self.0.unfinished.lock().expect("not poisoned") = Some(this);
        }
        result
    }

    /// `left`: the device of a try that got further, and that nobody will use again.
    async fn make_account(
        &self,
        client: Client,
        args: &Register,
        tried: bool,
        made: bool,
        left: Option<OwnedDeviceId>,
    ) -> Result<()> {
        let asked = match made {
            true => Ok(()),
            false => self.ask_for_account(&client, args).await,
        };
        let there = match asked {
            Err(error) if tried && error.code == "name_taken" => {
                let device = args.device.clone().unwrap_or_else(default_device_name);
                // The server notes each sign-in by that, and the user's other devices ask about it.
                let id = matrix_sdk::ruma::DeviceId::new();
                let login = client
                    .matrix_auth()
                    .login_username(new_name(&args.username), &args.password)
                    .device_id(id.as_str())
                    .initial_device_display_name(&device)
                    .request_refresh_token()
                    .send();
                if let Err(refused) = login.await.map_err(Error::from) {
                    return Err(if refused.is_for_now() { refused } else { error });
                }
                true
            }
            result => result.map(|()| made)?,
        };

        self.save_session(&client, &args.server).await?;
        // The app can be closed before the server has heard it, and nobody would type it once more.
        let typed = args.name.as_deref().map(str::trim);
        if let Some(name) = typed.filter(|name| !name.is_empty()) {
            let store = client.state_store();
            if let Err(error) = store.set_custom_value(FIRST_NAME, name.into()).await {
                tracing::warn!("The name isn't kept: {error}");
            }
        }
        let user = client.user_id().expect("signed in").to_owned();
        let encryption = client.encryption();
        if !there {
            patiently!(self.approve_first_device(&client, &args.password))?;
        } else if patiently!(self.never_used(&client))? {
            // The keys of the first try are gone, and nobody was ever told a recovery key for them.
            if patiently!(encryption.request_user_identity(&user))?.is_some() {
                patiently!(self.new_identity(&client, &args.password))?;
            } else {
                patiently!(self.approve_first_device(&client, &args.password))?;
            }
        } else {
            // It was their own account from before, so this is a sign-in like any other.
            return Box::pin(self.open(client)).await;
        }
        // Not before: the server takes that only from an approved device.
        if there && let Some(left) = left {
            let (left, auth) = ([left], || {
                Some(password_auth(&client, &args.password, None))
            });
            if let Err(error) = patiently!(client.delete_devices(&left, auth())) {
                tracing::warn!("The device of the last try stays on the account: {error}");
            }
        }
        // Whoever leaves it open is called like their account, whatever they typed to get there.
        let account = new_name(&args.username);
        let name = args.name.as_deref().map(str::trim);
        let name = name.filter(|name| !name.is_empty()).unwrap_or(&account);
        if !name.is_empty() {
            let account = client.account();
            // It can be set again in the settings. The account is worth more.
            if let Err(error) = patiently!(account.set_display_name(Some(name))) {
                tracing::warn!("The name wasn't set: {}", error.message);
            } else if let Err(error) = crate::names::call_oneself(&client, name, true).await {
                tracing::warn!("The own name wasn't noted: {error}");
            } else if let Err(error) = client.state_store().remove_custom_value(FIRST_NAME).await {
                tracing::warn!("The name is set once more: {error}");
            }
        }
        Box::pin(self.open(client)).await
    }

    /// Whether an account is as empty as one whose making was cut short: no recovery key, and no
    /// device but the lost first one and this.
    async fn never_used(&self, client: &Client) -> Result<bool> {
        let kind = GlobalAccountDataEventType::SecretStorageDefaultKey;
        let recovery = client.account().fetch_account_data(kind).await?;
        Ok(recovery.is_none() && client.devices().await?.devices.len() <= 2)
    }

    async fn ask_for_account(&self, client: &Client, args: &Register) -> Result<()> {
        let mut request = assign!(register::v3::Request::new(), {
            username: Some(new_name(&args.username)),
            password: Some(args.password.clone()),
            initial_device_display_name: Some(args.device.clone().unwrap_or_else(default_device_name)),
            refresh_token: true,
        });

        let auth = client.matrix_auth();
        let code = args
            .invite_code
            .as_deref()
            .map(str::trim)
            .filter(|code| !code.is_empty());
        let with_code = |code: &str, session| {
            AuthData::RegistrationToken(assign!(RegistrationToken::new(code.to_owned()), {
                session
            }))
        };
        let keep = |kept| *self.0.code_kept.lock().expect("not poisoned") = kept;
        // Also for another name or password: nobody has an account with that code yet.
        let kept = self.0.code_kept.lock().expect("not poisoned").take();
        let server = args.server.trim();
        let kept = kept.filter(|kept| kept.server == server && Some(&*kept.code) == code);
        let mut goes_on = kept.is_some();
        request.auth = kept
            .as_ref()
            .map(|kept| with_code(&kept.code, kept.session.clone()));
        keep(kept);
        let mut code_given = false;
        // A server may ask for several steps one after another. More than these two kinds it can't.
        for last in [false, false, false, false, true] {
            let error = match auth.register(request.clone()).await {
                Ok(_) => {
                    keep(None);
                    break;
                }
                Err(error) => error,
            };
            let refused = (error
                .as_client_api_error()
                .map(|error| error.status_code.as_u16()))
            .is_some_and(|status| (400..500).contains(&status) && status != 429)
                || (error.as_uiaa_response()).is_some_and(|info| info.auth_error.is_some());
            if std::mem::take(&mut goes_on) && refused {
                // It has forgotten that session.
                keep(None);
                request.auth = None;
                continue;
            }
            let info = match error.as_uiaa_response() {
                Some(info) if !last => info,
                _ => {
                    // It looks at the code once more at the last step.
                    let is_over = code.is_some()
                        && error
                            .as_client_api_error()
                            .is_some_and(|error| error.status_code.as_u16() == 401);
                    if is_over {
                        keep(None);
                        return Err(code_is_no_good());
                    }
                    return Err(match Error::from(error) {
                        error if error.code == "forbidden" => Error::new(
                            "no_new_accounts",
                            "This server doesn’t let people make accounts. Ask whoever runs it for one.",
                        ),
                        error if error.code == "name_taken" => Error::new(
                            "name_taken",
                            "That username is taken. If it’s yours, sign in instead.",
                        ),
                        error => error,
                    });
                }
            };
            if code_given && info.auth_error.is_some() {
                keep(None);
                return Err(code_is_no_good());
            }
            let flows: Vec<Vec<&str>> = info
                .flows
                .iter()
                .map(|flow| flow.stages.iter().map(|stage| stage.as_ref()).collect())
                .collect();
            let done: Vec<&str> = info.completed.iter().map(|stage| stage.as_ref()).collect();
            let session = info.session.clone();
            request.auth = Some(match next_step(&flows, &done, code)? {
                Step::Code(code) => {
                    code_given = true;
                    keep(Some(Kept {
                        server: server.to_owned(),
                        code: code.to_owned(),
                        session: session.clone(),
                    }));
                    with_code(code, session)
                }
                Step::Nothing => AuthData::Dummy(assign!(Dummy::new(), { session })),
            });
        }

        Ok(())
    }

    async fn login(&self, args: Login) -> Result<()> {
        let _guard = self.0.switching.lock().await;
        if self.half_done(&args.server, &args.username).await.is_some() {
            match Box::pin(self.sign_in_once_more(&args.password)).await {
                // Without a connection the server can't be found, and that sounds like a wrong address.
                Err(error)
                    if error.is_for_now()
                        || ["wrong_password", "bad_server"].contains(&error.code) =>
                {
                    return Err(error);
                }
                Err(error) => tracing::warn!("The last sign-in can't go on: {error}"),
                Ok(()) => return Ok(()),
            }
        }
        self.must_be_signed_out().await?;
        let client = self.client(&args.server, None).await?;
        let device = args.device.unwrap_or_else(default_device_name);
        // If the answer gets lost, the next try is for the same device. Otherwise each of them would
        // leave one on the account that nobody knows.
        let id = {
            let who = (
                args.server.trim().to_owned(),
                known_name(&args.username).to_owned(),
            );
            let mut tried = self.0.signing_in.lock().expect("not poisoned");
            let before = tried.take().filter(|(before, _)| *before == who);
            let id = before.map_or_else(matrix_sdk::ruma::DeviceId::new, |(_, id)| id);
            *tried = Some((who, id.clone()));
            id
        };
        client
            .matrix_auth()
            .login_username(known_name(&args.username), &args.password)
            .device_id(id.as_str())
            .initial_device_display_name(&device)
            .request_refresh_token()
            .send()
            .await
            .map_err(wrong_password)?;
        self.save_session(&client, &args.server).await?;
        self.0.signing_in.lock().expect("not poisoned").take();

        // An account gets its identity where it's registered. When the server
        // shows none here, it may be hiding it, and a new one would shut out
        // the user's other devices. So that waits for the user to choose it.
        client
            .encryption()
            .wait_for_e2ee_initialization_tasks()
            .await;
        let user = client.user_id().expect("signed in").to_owned();
        patiently!(client.encryption().request_user_identity(&user))?;
        // The password and the code of somebody who wanted to register here before.
        self.0.unfinished.lock().expect("not poisoned").take();
        self.0.code_kept.lock().expect("not poisoned").take();
        Box::pin(self.open(client)).await
    }

    /// Whether this sign-in was cut short after the server took the password. Begun anew it would
    /// leave a device on the account that nobody knows.
    async fn half_done(&self, server: &str, username: &str) -> Option<OwnedDeviceId> {
        if self.0.active.read().await.is_some() {
            return None;
        }
        let saved = self.saved_session().await?;
        let meta = saved.session.meta;
        let name = known_name(username);
        let same = !saved.ended
            && saved.server == server.trim()
            && (name == meta.user_id.as_str() || name.to_lowercase() == meta.user_id.localpart());
        same.then_some(meta.device_id)
    }

    /// Go on with the same device and everything it holds.
    async fn sign_in_again(&self, password: &str) -> Result<()> {
        let _guard = self.0.switching.lock().await;
        self.sign_in_once_more(password).await
    }

    async fn sign_in_once_more(&self, password: &str) -> Result<()> {
        if self.0.active.read().await.is_some() {
            return Ok(());
        }
        let Some(mut saved) = self.saved_session().await else {
            return Err(Error::new("signed_out", "Sign in first."));
        };
        // It may have moved since. The address was right, and nobody could change it here.
        let client = self.client(&saved.server, None).await;
        let client = client.map_err(|error| match error.code {
            "bad_server" => Error::new("offline", "The server can’t be reached."),
            _ => error,
        })?;
        self.look_what_is_gone(&client, &saved).await?;
        // The server takes the password alone only for a device that it doesn't know.
        let proof = self.proof_of_this_device(&saved, None).await?;
        let meta = saved.session.meta.clone();
        let request = |proof: String| {
            let who = UserIdentifier::Matrix(meta.user_id.clone().into());
            let password = login::v3::Password::new(who, password.to_owned());
            assign!(login::v3::Request::new(login::v3::LoginInfo::Password(password)), {
                device_id: Some(meta.device_id.clone()),
                initial_device_display_name: Some(proof),
                refresh_token: true,
            })
        };
        let knew = saved.again;
        if !knew {
            self.change_saved(&self.key().await?, |saved| saved.again = true)?;
        }
        let mut answer = client.send(request(proof)).await;
        // The clock here is off. What it signs is worth something only on that server, whatever time that says.
        if let Err(error) = &answer
            && let Some(there) = time_of_the_server(error)
        {
            let proof = self.proof_of_this_device(&saved, Some(there)).await?;
            answer = client.send(request(proof)).await;
        }
        // See `only_one` in nacre_events.py.
        let refused = |error: matrix_sdk::HttpError| {
            if code_of(&error) == "M_NACRE_OTHER_DEVICE" {
                return Error::new(
                    "other_device",
                    "The server knows this device by another key. Remove it under Devices on another device of yours, and sign in here again. If you have no other one, sign out here. What the server still has comes back with your recovery key.",
                );
            }
            wrong_password(error)
        };
        let answer = match answer.map_err(refused) {
            Ok(answer) => answer,
            Err(error) => {
                // An earlier one may have worked all the same.
                if !error.may_have_worked() && !knew {
                    self.change_saved(&self.key().await?, |saved| saved.again = false)?;
                }
                return Err(error);
            }
        };
        let meta = &saved.session.meta;
        if answer.user_id != meta.user_id || answer.device_id != meta.device_id {
            return Err(Error::new(
                "server",
                "The server answered for another account or device.",
            ));
        }
        let seen = saved.seen;
        saved.session.tokens.access_token = answer.access_token;
        saved.session.tokens.refresh_token = answer.refresh_token;
        (saved.ended, saved.copied, saved.again) = (false, false, false);
        Box::pin(client.restore_session(saved.session)).await?;
        let encryption = client.encryption();
        // Before the new session is saved. If the app ends in between, it asks for the password
        // once more. The other way round nobody would do this any more.
        encryption.write_with_new_keys().await?;
        // If the server was put back to a copy, what others said and deleted since then is gone from there.
        // The user's other devices may have it.
        crate::own::note_absence(&client, seen.saturating_sub(COPY_IS_FROM)).await?;
        crate::trust::note_to_look_for_recovery(&client, seen).await?;
        let store = client.state_store();
        store.set_custom_value(GOES_ON, vec![1]).await?;
        self.save_session(&client, &saved.server).await?;
        Self::go_on_after_login(&client).await;
        if let Err(error) = patiently!(crate::trust::look_for_lost_recovery(&client)) {
            tracing::warn!(
                "Whether the recovery key still opens anything is looked at later: {error}"
            );
        }
        // Not before: the server lets only an approved device do that, and goes by its keys.
        Self::call_it_by_its_name(&client).await;
        // If the first try was cut short before this, the app would say that the account has none.
        let user = client.user_id().expect("signed in").to_owned();
        if encryption.get_user_identity(&user).await?.is_none() {
            patiently!(encryption.request_user_identity(&user))?;
        }
        // What was written while the session ended says “Not sent.”
        if let Err(error) = patiently!(client.send_queue().try_again_as_signed_in()) {
            tracing::warn!("What wasn't sent at the end of the session goes on waiting: {error}");
        }
        Box::pin(self.open(client)).await
    }

    /// The app can end in the middle of that, and then the next start goes on with it.
    async fn go_on_after_login(client: &Client) {
        match patiently!(client.encryption().continue_after_login()) {
            Ok(()) => {
                let _ = client.state_store().remove_custom_value(GOES_ON).await;
            }
            Err(error) => {
                tracing::warn!("The server may not know this device's keys: {error}");
            }
        }
    }

    /// A server that was put back to a copy doesn't know this device, and calls it by what only proves which one it is.
    pub(crate) async fn call_it_by_its_name(client: &Client) {
        let own = client.device_id().expect("signed in").to_owned();
        let all = crate::error::soon(client.devices()).await;
        let named = all.is_ok_and(|all| {
            let mut all = all.devices.into_iter();
            let name = all
                .find(|one| one.device_id == own)
                .and_then(|one| one.display_name);
            name.is_some_and(|name| is_proof(&name))
        });
        if named {
            let name = default_device_name();
            if let Err(error) = crate::error::soon(client.rename_device(&own, &name)).await {
                tracing::warn!("This device has an odd name: {error}");
            }
        }
    }

    /// Everybody knows what a device is called, and its name isn't enough to sign in as that one. So the app signs it
    /// with the key of the device, see nacre_events.py.
    async fn proof_of_this_device(&self, saved: &SavedSession, at: Option<u64>) -> Result<String> {
        let client = self
            .client(&saved.server, saved.homeserver.as_ref())
            .await?;
        let sign = async {
            client.restore_session(saved.session.clone()).await?;
            let meta = &saved.session.meta;
            // The server looks at it at once, and nobody else does.
            let at = at.unwrap_or_else(|| crate::clock::in_calls() / 1000);
            let words = [
                "nacre sign-in",
                meta.user_id.server_name().as_str(),
                meta.user_id.as_str(),
                meta.device_id.as_str(),
                &at.to_string(),
            ];
            let signature = client
                .encryption()
                .sign_as_this_device(&words.join("\n"))
                .await?;
            Ok::<_, Error>(format!("{at}:{signature}"))
        };
        let proof = Box::pin(sign).await;
        // Or it would hold what the next one opens.
        client.end().await;
        proof
    }

    /// Give the account a new identity that approves this device.
    async fn approve_first_device(&self, client: &Client, password: &str) -> Result<()> {
        let encryption = client.encryption();
        encryption.wait_for_e2ee_initialization_tasks().await;
        if let Err(error) = encryption.bootstrap_cross_signing(None).await {
            let Some(info) = error.as_uiaa_response() else {
                return Err(error.into());
            };
            let auth = password_auth(client, password, info.session.clone());
            encryption.bootstrap_cross_signing(Some(auth)).await?;
        }
        Ok(())
    }

    /// Give the account a new identity, whatever it had before.
    pub(crate) async fn new_identity(&self, client: &Client, password: &str) -> Result<()> {
        let encryption = client.encryption();
        encryption.wait_for_e2ee_initialization_tasks().await;
        let Some(reset) = encryption.reset_cross_signing().await? else {
            return Ok(());
        };
        let CrossSigningResetAuthType::Uiaa(info) = reset.auth_type() else {
            return Err(Error::new(
                "server",
                "This server only lets its own website do that.",
            ));
        };
        let auth = password_auth(client, password, Some(info.session().to_owned()));
        reset.auth(auth).await?;
        Ok(())
    }

    async fn must_be_signed_out(&self) -> Result<()> {
        if self.0.active.read().await.is_some() {
            return Err(Error::new(
                "signed_in",
                "Sign out of the current account first.",
            ));
        }
        if self
            .session_for_sure()
            .await?
            .is_some_and(|saved| saved.ended)
        {
            return Err(Error::new(
                "signed_in",
                "Sign in again with the account on this device, or sign out first.",
            ));
        }
        // Left over from a sign-in that didn't finish. Its device doesn't stay in the list of that account.
        self.tell_that_its_left().await;
        // The user may just have said that they sign in all the same.
        let chosen = crate::http::chosen();
        self.wipe().await?;
        Ok(crate::http::choose(&self.0.dir, chosen.as_deref())?)
    }

    /// It's there from the moment somebody signs out until nothing of the account is left.
    fn leaving(&self) -> std::path::PathBuf {
        self.0.dir.join("leaving")
    }

    /// It's there from the moment somebody deletes their account until the server has said what became of that.
    fn deleting(&self) -> std::path::PathBuf {
        self.0.dir.join("deleting")
    }

    fn note_deleting(&self) {
        if let Err(error) = std::fs::write(self.deleting(), "") {
            tracing::warn!(
                "If no answer comes, it won't be said that the account is gone: {error}"
            );
        }
    }

    fn isnt_deleted(&self) {
        let _ = std::fs::remove_file(self.deleting());
    }

    fn note_leaving(&self) {
        if let Err(error) = std::fs::write(self.leaving(), "") {
            tracing::warn!("A sign-out that is cut short won't be noticed: {error}");
        }
    }

    /// The server takes a device that nobody will use again from the list, if it can be reached. Says whether
    /// it isn't there any more.
    async fn tell_that_its_left(&self) -> bool {
        // If the key to it can't be had, or the sign-in was over already, the server may still have it in the list.
        let Ok(key) = self.key().await else {
            return false;
        };
        let saved = match self.0.vault.load::<SavedSession>(&key, "session") {
            Ok(Some(saved)) if !saved.ended => saved,
            Ok(None) => return true,
            _ => return false,
        };
        let client = self.client(&saved.server, saved.homeserver.as_ref());
        let client = match tokio::time::timeout(LEAVES_IN, Box::pin(client)).await {
            Ok(Ok(client)) => client,
            Ok(Err(error)) => {
                tracing::info!("The device stays in the list: {error}");
                return false;
            }
            Err(_) => {
                tracing::info!("The device stays in the list: no answer");
                return false;
            }
        };
        let leave = async {
            Box::pin(client.restore_session(saved.session)).await?;
            let left = client.matrix_auth().logout().await;
            left.map(drop).map_err(Error::from)
        };
        let left = tokio::time::timeout(LEAVES_IN, Box::pin(leave)).await;
        // Also without an answer, or it would go on to hold what is cleared next.
        client.end().await;
        match left {
            Ok(Ok(())) => return true,
            // The server had heard it the first time.
            Ok(Err(error)) if error.code == "signed_out" => {
                return !is_still_listed(self.saved_session().await).await;
            }
            Ok(Err(error)) => tracing::info!("The device stays in the list: {error}"),
            Err(_) => tracing::info!("The device stays in the list: no answer"),
        }
        false
    }

    async fn save_session(&self, client: &Client, server: &str) -> Result<()> {
        let session = client.matrix_auth().session().expect("signed in");
        let saved = SavedSession {
            server: server.trim().to_owned(),
            homeserver: Some(client.homeserver()),
            session,
            ended: false,
            copied: false,
            again: false,
            seen: now(),
            seen_there: crate::clock::there_for_sure(),
            stores: Some(SqliteStoreConfig::VERSIONS.to_vec()),
            read_along: Some(crate::http::chosen()),
            // The same device can sign in anew.
            must_stay: (self.saved_session().await)
                .map_or_else(BTreeSet::new, |saved| saved.must_stay),
        };
        self.0.vault.save(&self.key().await?, "session", &saved)?;
        self.note_signed_in();
        Ok(())
    }

    /// Without it the app goes on as well, and takes a missing session for a clearing that was cut short.
    fn note_signed_in(&self) {
        let mark = self.signed_in();
        if !mark.exists()
            && let Err(error) = std::fs::write(mark, "")
        {
            tracing::warn!("It isn't noted that somebody is signed in: {error}");
        }
    }

    fn signed_in(&self) -> std::path::PathBuf {
        self.0.dir.join("signed-in")
    }

    /// The server hands out new tokens every few minutes and forgets the old ones once it has seen
    /// the new. So they are saved before they are used: an app that ends in between, or a full
    /// disk, would cost the sign-in and everything on the device otherwise.
    fn keep_tokens(&self, tokens: &SessionTokens) -> Result<()> {
        let key = self.0.key.try_read().ok().and_then(|key| key.clone());
        let key = key.ok_or_else(|| Error::new("locked", "Unlock the app first."))?;
        self.change_saved(&key, |saved| {
            saved.session.tokens = tokens.clone();
            (saved.seen, saved.seen_there) = (now(), crate::clock::there_for_sure());
        })
    }

    /// Only one at a time, or an older one would come back. Nothing is saved yet while someone
    /// signs in, and that saves everything.
    pub(crate) fn change_saved(
        &self,
        key: &Secret,
        change: impl FnOnce(&mut SavedSession),
    ) -> Result<()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|broken| broken.into_inner());
        if let Some(mut saved) = self.0.vault.load::<SavedSession>(key, "session")? {
            change(&mut saved);
            self.0.vault.save(key, "session", &saved)?;
        }
        Ok(())
    }

    /// A server can move. Look where it says that its chats are, for the next start.
    async fn watch_address(&self, server: &str) {
        let Ok(active) = self.active().await else {
            return;
        };
        if server.contains("://")
            && url::Url::parse(server).is_ok_and(|url| crate::http::is_local(&url))
        {
            return;
        }
        let (engine, server) = (self.clone(), server.to_owned());
        let client = active.client.clone();
        active.spawn(async move {
            let address = if server.contains("://") {
                server.clone()
            } else {
                format!("https://{server}")
            };
            let look = Client::builder()
                // Whoever reads along could send the app to a place of their own for good.
                .http_client(crate::http::strict_client())
                .server_name_or_homeserver_url(address)
                .build();
            let Ok(found) = Box::pin(look).await else {
                return;
            };
            let found = found.homeserver();
            if found == client.homeserver() || found.scheme() != "https" {
                return;
            }
            // Somewhere else the chats could seem to be gone for good, and with one wrong line in a file nobody gets to
            // the right place any more.
            let Some(saved) = engine.saved_session().await else {
                return;
            };
            if !knows_us(&found, &saved).await {
                tracing::warn!("The server names an address where nobody knows this account");
                return;
            }
            tracing::info!("The server moved");
            let _guard = engine.0.switching.lock().await;
            let Ok(key) = engine.key().await else {
                return;
            };
            let moved = engine.change_saved(&key, |saved| saved.homeserver = Some(found));
            if let Err(error) = moved {
                tracing::warn!("The new address wasn't saved: {error}");
            }
        });
    }

    async fn open(&self, client: Client) -> Result<()> {
        self.guard_sending(&client);
        crate::clock::start(&client).await;
        let names = crate::names::start(&client).await;
        if let Err(error) = &names {
            tracing::warn!("Nobody's name is known yet: {error}");
        }
        if let Some(own) = client.user_id()
            && names.is_ok()
            && crate::names::heard_by(own, own).is_none()
        {
            let client = client.clone();
            tokio::spawn(async move { drop(ask_profile(&client).await) });
        }
        // Later it couldn't be told from what the server adds by then.
        crate::let_in::note_what_it_starts_with(&client).await?;
        // One whose removal was cut short gets nothing from now on, also if something else fails first.
        crate::devices::keep_out_what_was_begun(&client).await?;
        if let Err(error) = crate::let_in::start(&client).await {
            tracing::warn!("Couldn't note which groups were here before: {error}");
        }
        if let Err(error) = crate::aside::start(&client).await {
            tracing::warn!("Couldn't read which chats are muted: {error}");
        }
        if let Err(error) = crate::blocked::start(&client).await {
            tracing::warn!("Couldn't read who is blocked: {error}");
        }
        let sync = SyncService::builder(client.clone())
            .with_offline_mode()
            .with_room_list_timeline_limit(NEWEST_TOLD)
            .build()
            .await?;
        let active = Arc::new(Active {
            client: client.clone(),
            sync,
            timelines: Default::default(),
            leaving: Default::default(),
            on_screen: Default::default(),
            verifications: Default::default(),
            call: Default::default(),
            joining: Default::default(),
            rings: Default::default(),
            early_rings: Default::default(),
            call_words: Default::default(),
            comparisons: Default::default(),
            strangers: Default::default(),
            news: Default::default(),
            key_check: Default::default(),
            look_gone: Default::default(),
            endings: Default::default(),
            not_done: Default::default(),
            backup: Default::default(),
            backup_behind: Default::default(),
            own_devices: Default::default(),
            removing: Default::default(),
            tries: Default::default(),
            password_waits: client
                .state_store()
                .get_custom_value(PASSWORD_BEGUN)
                .await?
                .is_some()
                .into(),
            taking_out: Default::default(),
            telling: Default::default(),
            people_changed: Default::default(),
            blocked: Default::default(),
            aside: Default::default(),
            aside_is_new: Default::default(),
            files: Default::default(),
            gone: Default::default(),
            missing: Default::default(),
            reacting: Default::default(),
            drafts: Default::default(),
            starting: Default::default(),
            listed: Default::default(),
            first_look: Default::default(),
            names: Default::default(),
            renamed: Default::default(),
            may_have: crate::sent::may_have(&client).await,
            agreed: crate::sent::agreed(&client).await,
            rules: Default::default(),
            has_history: Default::default(),
            reads: crate::reads::Reads::load(&client).await,
            flips: crate::flips::Flips::load(&client).await,
            tasks: Default::default(),
        });

        self.watch_session(&active);
        self.watch_connection(&active);
        crate::clock::watch(&active);
        self.watch_rooms(&active);
        let state = active.sync.state();
        active.spawn(crate::rooms::mark_begun_chats(client.clone(), move || {
            state.get()
        }));
        self.watch_gone(&active);
        self.watch_spent_keys(&active);
        self.watch_unknown_keys(&active);
        self.watch_trust(&active);
        self.watch_people(&active);
        self.watch_blocked(&active);
        self.watch_aside(&active);
        self.watch_typing(&active);
        self.hear_what_is_known(&active);
        self.watch_own_devices(&active);
        self.watch_calls(&active);
        self.watch_disappearing(&active);
        self.watch_what_is_stored(&active);
        self.fill_what_is_missing(&active);
        self.tell_the_new_name(&active);
        self.watch_senders(&active);
        self.watch_sent(&active);
        self.empty_logs_now_and_then(&active);
        // That waits for the disk, so the others are there before it.
        self.watch_files(&active).await;
        active.sync.start().await;

        *self.0.active.write().await = Some(active);
        *self.0.ended.lock().expect("not poisoned") = None;
        // What waits asks the open account whether it may go, and that one waits for the news first.
        let queues = client.send_queue();
        queues.respawn_tasks_for_rooms_with_unsent_requests().await;
        queues.respawn_tasks_for_rooms_with_waiting_changes().await;
        self.emit("app.state", self.state().await?);
        Ok(())
    }

    async fn close(&self) {
        self.not_proven_any_more();
        let active = self.0.active.write().await.take();
        self.0.closed.fetch_add(1, Ordering::SeqCst);
        // An answer can have come just before that.
        self.not_proven_any_more();
        if let Some(active) = active {
            // Else the question stays on the other device, and the next one would be refused.
            let _ = tokio::time::timeout(CHECKS_END, crate::trust::stop_checks(&active)).await;
            // The server can take its time with somebody who is just joining one. The call ends without it, too.
            let _ = tokio::time::timeout(CALL_ENDS, self.leave_call(&active)).await;
            active.sync.stop().await;
            active.stop();
            active.write_what_waits().await;
            self.note_what_must_stay(&active.client).await;
            // What still waits for an answer would hold on to the old client, beside the next one.
            let client = active.client.clone();
            drop(active);
            let own = client.user_id().map(ToOwned::to_owned);
            let account = crate::aside::account(&client);
            if !client.end().await {
                tracing::warn!("Something still holds the account that was closed");
            }
            // Whoever comes next has nothing to do with whom this one knew.
            if let Some(own) = &own {
                crate::names::forget(own);
            }
            if let Some(account) = &account {
                crate::aside::forget(account);
            }
            self.0.backup_failed.store(0, Ordering::SeqCst);
            empty_logs(self.store_dir()).await;
        }
    }

    /// What was deleted shouldn't stay in the logs of the databases.
    fn empty_logs_now_and_then(&self, active: &Arc<Active>) {
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            for minute in 1_u64.. {
                tokio::time::sleep(LOGS_LAST).await;
                empty_logs(engine.store_dir()).await;
                let Some(active) = weak.upgrade() else { return };
                engine.look_if_from_a_copy(&active).await;
                engine.note_what_must_stay(&active.client).await;
                if minute % 15 == 0 {
                    engine.look_who_signed_in(&active).await;
                }
            }
        });
    }

    /// Forget everything about the account on this device, with the key to it.
    /// App lock goes off with that key.
    async fn wipe(&self) -> Result<()> {
        self.close().await;
        let mut gone = Ok(());
        // First, see `open_saved`. Should it stay all the same, everything else goes, and it's tried again at the next
        // start.
        for wait in [0, 200, 500, 1000] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            match std::fs::remove_file(self.signed_in()) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    tracing::warn!("The mark of a sign-in is still here: {error}");
                    if wait == 1000 {
                        gone = Err(error.into());
                    }
                }
                _ => break,
            }
        }
        gone = gone.and(self.0.vault.remove("session").map_err(Error::from));
        gone = gone.and(crate::http::choose(&self.0.dir, None).map_err(Error::from));
        for dir in [self.store_dir(), self.0.dir.join("search")] {
            // On Windows, something that looks through new files can hold one for a moment.
            for wait in [0, 200, 500, 1000] {
                tokio::time::sleep(Duration::from_millis(wait)).await;
                match tokio::fs::remove_dir_all(&dir).await {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        tracing::warn!("Files of the account are still here: {error}");
                        if wait == 1000 {
                            gone = Err(error.into());
                        }
                    }
                    _ => break,
                }
            }
        }
        // The next account on this device starts without the app lock of this one. Whatever couldn't
        // be deleted is closed for good without its key, and goes at the next start.
        *self.0.key.write().await = None;
        let engine = self.clone();
        let new = tokio::task::spawn_blocking(move || engine.0.vault.start_over());
        *self.0.key.write().await = Some(new.await.expect("no panic")?);
        if gone.is_ok()
            && let Err(error) = std::fs::remove_file(self.leaving())
            && error.kind() != std::io::ErrorKind::NotFound
        {
            gone = Err(error.into());
        }
        self.isnt_deleted();
        self.emit("app.state", self.state().await?);
        gone
    }

    /// Notice when the server ends the session.
    fn watch_session(&self, active: &Arc<Active>) {
        let engine = self.clone();
        let client = active.client.clone();
        let mut changes = client.subscribe_to_session_changes();
        active.spawn(async move {
            loop {
                match changes.recv().await {
                    // They are saved already, see `keep_tokens`.
                    Ok(SessionChange::TokensRefreshed) | Err(RecvError::Lagged(_)) => (),
                    Ok(SessionChange::UnknownToken(answer)) => {
                        // Not from this task, which ends with the account.
                        let engine = engine.clone();
                        let ends = tokio::spawn(async move {
                            if let Err(error) = engine.session_ended(answer.soft_logout).await {
                                tracing::error!("Couldn't close the account: {error}");
                            }
                        });
                        // If it goes on after all, the server can still end it later.
                        let _ = ends.await;
                        changes = changes.resubscribe();
                    }
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }

    /// The server doesn't take this device's session any more. If the device
    /// was removed elsewhere, what it holds goes too, but only when the server
    /// says so a second time, and not when it was put back from a copy since.
    /// Otherwise everything stays, and is closed until the user gives the
    /// password again.
    async fn session_ended(&self, for_now: bool) -> Result<()> {
        // The server can say so while the account is still being opened. That comes only once.
        drop(self.0.switching.lock().await);
        // The server ends the sessions of an account that is being deleted first, and answers at the very end.
        let deleted = self.0.deleting.lock();
        drop(tokio::time::timeout(Duration::from_secs(60), deleted).await);
        let active = self.active().await?;
        let (server, device) = (
            active.client.homeserver(),
            active.client.device_id().map(ToOwned::to_owned),
        );
        drop(active);
        // That news comes only once. A device that was removed would stay open with all its chats.
        let mut saved = loop {
            match self.session_for_sure().await {
                Ok(Some(saved)) if Some(&saved.session.meta.device_id) == device.as_ref() => {
                    break saved;
                }
                // They signed out meanwhile, or in again.
                Ok(_) => return Ok(()),
                Err(error) => {
                    tracing::warn!("Who is signed in can't be read right now: {error}");
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
        };
        saved.ended = true;
        saved.homeserver = Some(server);
        if !for_now {
            match what_became(&saved).await {
                Some(Became::Gone) => {
                    if let Err(error) = self.clear_after_removal(&saved).await {
                        tracing::error!("Couldn't clear the account, it's tried again: {error}");
                        self.watch_end(saved);
                    }
                    return Ok(());
                }
                became => saved.copied = became == Some(Became::Copied) && !saved.again,
            }
        }
        let _guard = self.0.switching.lock().await;
        // It was a moment ago.
        if self.is_still(&saved).await.unwrap_or(true) {
            self.close().await;
            // The disk can be full. The app has to say all the same that the account is closed, and the
            // server says it again at the next start.
            let kept = async {
                self.change_saved(&self.key().await?, |now| {
                    (now.ended, now.copied) = (true, saved.copied);
                    now.homeserver.clone_from(&saved.homeserver);
                })
            };
            if let Err(error) = kept.await {
                tracing::error!("It isn't noted that the session ended: {error}");
                let user = saved.session.meta.user_id.to_string();
                *self.0.ended.lock().expect("not poisoned") = Some(user);
            }
            let state = self.state().await.unwrap_or_else(|error| {
                // The file with the session can't be read right now. The account is closed all the same.
                tracing::warn!("What the app shows now can't be read: {error}");
                json!({
                    "phase": "needs_password",
                    "has_passcode": self.0.vault.has_passcode().unwrap_or(false),
                    "account": saved.session.meta.user_id,
                    "copied": saved.copied,
                    "read_along": saved.read_along.clone().unwrap_or_else(crate::http::chosen).is_some(),
                })
            });
            self.emit("app.state", state);
            self.watch_end(saved);
        }
        Ok(())
    }

    /// Ask what became of a device whose session ended, until the server says it.
    fn watch_end(&self, mut saved: SavedSession) {
        // Whoever asked for an earlier sign-in of this device stops then.
        let turn = self.0.asking.fetch_add(1, Ordering::SeqCst) + 1;
        let engine = self.clone();
        tokio::spawn(async move {
            let mut wait = Duration::from_secs(30);
            while engine.0.asking.load(Ordering::SeqCst) == turn {
                match engine.is_still(&saved).await {
                    Ok(true) => (),
                    Ok(false) => break,
                    Err(error) => {
                        tracing::warn!("Who is signed in can't be read right now: {error}");
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        continue;
                    }
                }
                match what_became(&saved).await {
                    Some(Became::Gone) => {
                        let Err(error) = engine.clear_after_removal(&saved).await else {
                            break;
                        };
                        tracing::error!("Couldn't clear the account: {error}");
                        tokio::time::sleep(wait).await;
                        wait = (wait * 2).min(Duration::from_secs(15 * 60));
                    }
                    // The user can still remove it from another device.
                    Some(Became::Copied) => {
                        if !saved.copied && engine.note_copy(&saved).await {
                            saved.copied = true;
                        }
                        tokio::time::sleep(Duration::from_secs(15 * 60)).await;
                    }
                    Some(Became::Ended) => break,
                    None => {
                        tokio::time::sleep(wait).await;
                        wait = (wait * 2).min(Duration::from_secs(15 * 60));
                    }
                }
            }
        });
    }

    /// Whoever is asked for the password should know why.
    async fn note_copy(&self, ended: &SavedSession) -> bool {
        let _guard = self.0.switching.lock().await;
        let saved = self.saved_session().await;
        if saved.is_none_or(|now| now.session.tokens != ended.session.tokens || now.again) {
            return false;
        }
        let kept = async {
            self.change_saved(&self.key().await?, |now| {
                (now.ended, now.copied) = (true, true);
            })
        };
        if let Err(error) = kept.await {
            tracing::warn!("It isn't noted that there's a second copy: {error}");
        }
        if let Ok(state) = self.state().await {
            self.emit("app.state", state);
        }
        true
    }

    /// Is this the session that is saved now? The user may have signed out or in again.
    async fn is_still(&self, saved: &SavedSession) -> Result<bool> {
        let now = self.session_for_sure().await?;
        Ok(now.is_some_and(|now| now.session.tokens == saved.session.tokens))
    }

    async fn clear_after_removal(&self, ended: &SavedSession) -> Result<()> {
        let _guard = self.0.switching.lock().await;
        if !self.is_still(ended).await? {
            return Ok(());
        }
        // Whoever signs in again here goes on without it, and wouldn't notice.
        let had_lock = self.0.vault.has_passcode().unwrap_or(false);
        // The user asked for that, and no answer came. It's probably gone, but somebody else can have signed this
        // device out as well.
        let was_deleting = self.deleting().exists();
        self.emit(
            "account.signed_out_by_server",
            json!({ "had_lock": had_lock, "was_deleting": was_deleting }),
        );
        self.wipe().await
    }

    /// An app that is locked, or a file that can't be read, doesn't say that there is none.
    async fn has_session(&self) -> Result<bool> {
        let key = self.key().await?;
        let session: Option<SavedSession> = self.0.vault.load(&key, "session")?;
        Ok(session.is_some())
    }

    pub(crate) async fn saved_session(&self) -> Option<SavedSession> {
        self.session_for_sure().await.ok().flatten()
    }

    /// Nothing if the app is locked, or if the file is damaged: that stays, and they can sign in again. But another
    /// program can hold the file for a moment, and that doesn't say that nobody is signed in.
    async fn session_for_sure(&self) -> Result<Option<SavedSession>> {
        let Ok(key) = self.key().await else {
            return Ok(None);
        };
        let load = async || match self.0.vault.load(&key, "session") {
            Err(crate::vault::VaultError::Damaged) => Ok(None),
            answer => answer,
        };
        Ok(crate::error::patiently(load).await?)
    }

    fn watch_connection(&self, active: &Arc<Active>) {
        let engine = self.clone();
        let mut state = active.sync.state();
        let weak = Arc::downgrade(active);
        // Sending pauses after a failure. It goes on by itself a little later,
        // and at once when the connection is back.
        let client = active.client.clone();
        let held = weak.clone();
        client.send_queue().enable_upload_progress(true);
        let mut failures = client.send_queue().subscribe_errors();
        let mut line = active.sync.state();
        active.spawn(async move {
            // Short at first: most breaks are over in a moment.
            let (shortest, longest) = (Duration::from_secs(1), Duration::from_secs(5));
            // Without a connection it would only keep the device busy. Below it's started again as soon
            // as the connection is back.
            let without_line = Duration::from_secs(60);
            let (mut pause, mut last) = (shortest, Instant::now());
            loop {
                // A full disk stops the queue without a word, so it's started again now and then.
                let next = tokio::time::timeout(Duration::from_secs(60), failures.recv());
                match next.await {
                    Ok(Ok(failure)) if !failure.is_recoverable => continue,
                    Ok(Err(RecvError::Closed)) => return,
                    // With messages waiting in many chats more fail than are read here.
                    Ok(failure) => {
                        let failure = failure.ok();
                        // The server's disk is nearly full, and that takes longer than a break.
                        let is_full = failure.as_ref().is_some_and(|failure| {
                            crate::timeline::is_full(&failure.error.to_string())
                        });
                        let broke = failure.map(|failure| is_a_break(&failure.error));
                        let Some(active) = held.upgrade() else { return };
                        // The app itself wasn't ready to send, or the server answered: then the
                        // connection is fine, and nothing was missed.
                        if broke != Some(false) {
                            active.news.missed();
                        }
                        drop(active);
                        if last.elapsed() > 4 * longest {
                            pause = shortest;
                        }
                        let runs = matches!(line.next_now(), SyncState::Running);
                        if runs {
                            pause = pause.min(longest);
                        }
                        if is_full {
                            pause = without_line;
                        }
                        let back = async {
                            if runs {
                                return std::future::pending().await;
                            }
                            while !matches!(line.next().await, Some(SyncState::Running) | None) {}
                        };
                        // What fails right after a break has nothing to do with how long that was.
                        let is_back = tokio::time::timeout(pause, back).await.is_ok();
                        let next = match line.next_now() {
                            _ if is_back => shortest,
                            SyncState::Running => longest.min(2 * pause),
                            _ => without_line.min(2 * pause),
                        };
                        (pause, last) = (next, Instant::now());
                    }
                    Err(_) => (),
                }
                // One new start is for all that failed until now.
                failures = failures.resubscribe();
                client.send_queue().set_enabled(true).await;
            }
        });
        let client = active.client.clone();
        active.spawn(async move {
            // Without a connection, and when the server last said how large a file can be.
            let (mut minutes, mut asked) = (0, None);
            loop {
                let mut now = state.get();
                if matches!(now, SyncState::Idle) {
                    // Most of the time it only starts anew.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    now = state.get();
                }
                if matches!(now, SyncState::Running) {
                    client.send_queue().set_enabled(true).await;
                    // Known before somebody sends a file, or that one would have to wait for it.
                    let asks = client.clone();
                    // Whoever runs the server can change it, and some apps run for weeks.
                    let is_old = asked.is_none_or(|at: Instant| at.elapsed() > ASKS_LIMIT);
                    if is_old {
                        asked = Some(Instant::now());
                    }
                    minutes = 0;
                    tokio::spawn(async move {
                        if is_old && asks.refresh_max_upload_size().await.is_ok() {
                            return;
                        }
                        drop(asks.load_or_fetch_max_upload_size().await);
                    });
                    if engine.deleting().exists() {
                        let (engine, client) = (engine.clone(), client.clone());
                        tokio::spawn(async move {
                            if client.whoami().await.is_ok() {
                                engine.isnt_deleted();
                            }
                        });
                    }
                    if let Some(active) = weak.upgrade() {
                        engine.bring_history(&active);
                        let (looks, account) = (engine.clone(), weak.clone());
                        active.spawn(async move {
                            let Some(active) = account.upgrade() else {
                                return;
                            };
                            match crate::trust::look_for_lost_recovery(&active.client).await {
                                Ok(true) => looks.tell_state().await,
                                Ok(false) => (),
                                Err(error) => tracing::info!(
                                    "Nobody has said yet whether the recovery key still opens anything: {error}"
                                ),
                            }
                        });
                        let (there, account) = (engine.clone(), weak.clone());
                        active.spawn(async move {
                            // It runs again a moment before the server's first answer, and only that
                            // says what time it is after a long sleep.
                            for _ in 0..120 {
                                if crate::clock::there_for_sure().is_some() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(500)).await;
                            }
                            if let Some(active) = account.upgrade() {
                                there.note_online(&active).await;
                            }
                        });
                        let (engine, account) = (engine.clone(), weak.clone());
                        active.spawn(async move {
                            if let Some(active) = account.upgrade() {
                                active.reads.is_back();
                                engine.tell_flips(&active);
                                engine.tell_what_was_read(&active).await;
                                if let Err(error) = set_first_name(&active.client).await {
                                    tracing::info!("The name is set later: {error}");
                                }
                                let wish = Wish::load(&active.client).await;
                                if wish.is_ok_and(|wish| !wish.is_none()) {
                                    let _ = ask_profile(&active.client).await;
                                }
                            }
                        });
                    }
                }
                engine.emit("app.connection", connection_name(&now));
                let is_off = !matches!(now, SyncState::Running | SyncState::Idle);
                if matches!(now, SyncState::Error(_) | SyncState::Terminated) {
                    // A message can be on its way already, and go out as soon as the line is back.
                    if let Some(active) = weak.upgrade() {
                        active.news.missed();
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let Some(active) = weak.upgrade() else { return };
                    active.news.missed();
                    active.sync.start().await;
                }
                // It stays offline without a word, also when somebody goes from no network into one that opens
                // the connection.
                let next = loop {
                    if matches!(now, SyncState::Running) {
                        // It says so before the first answer. On a line that takes everything and brings nothing,
                        // it goes on saying so for minutes.
                        // What was heard over the connections before is forgotten as the new ones begin.
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let heard = client.is_answered();
                        tokio::pin!(heard);
                        let is_late = tokio::select! {
                            next = state.next() => break next,
                            () = &mut heard => false,
                            () = tokio::time::sleep(SAYS_SOMETHING) => true,
                        };
                        if is_late {
                            engine.emit("app.connection", "offline");
                            tokio::select! {
                                next = state.next() => break next,
                                () = heard => engine.emit("app.connection", connection_name(&now)),
                            }
                        }
                        client.send_queue().look_at_changes_now();
                    }
                    if !is_off {
                        break state.next().await;
                    }
                    let Some(server) = weak.upgrade().map(|active| active.client.homeserver())
                    else {
                        return;
                    };
                    // It can have moved while the app runs, and then the next start goes there.
                    if minutes % 60 == 5
                        && let Some(saved) = engine.saved_session().await
                    {
                        engine.watch_address(&saved.server).await;
                    }
                    minutes += 1;
                    let look = async {
                        if crate::http::is_read_along(&server).await {
                            engine.emit("app.read_along", server.host_str().unwrap_or_default());
                        } else if crate::http::is_out_of_date(&server).await {
                            engine.emit("app.wrong_date", json!({ "connects": false }));
                        }
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    };
                    tokio::select! {
                        next = state.next() => break next,
                        () = look => (),
                    }
                };
                if next.is_none() {
                    return;
                }
            }
        });
    }
}

/// How long the server can take for its first answer on a new connection before it counts as out of reach.
const SAYS_SOMETHING: Duration = Duration::from_secs(12);

/// How long it's taken for granted how large a file can be.
const ASKS_LIMIT: Duration = Duration::from_secs(6 * 3600);

/// No answer came. When the server answers that it's in trouble, the connection isn't broken.
fn is_a_break(error: &matrix_sdk::Error) -> bool {
    match error {
        matrix_sdk::Error::Http(http) => http.as_client_api_error().is_none(),
        matrix_sdk::Error::ConcurrentRequestFailed => true,
        _ => false,
    }
}

const OWN_PROFILE: &[u8] = b"nacre.own_profile";
/// How long someone waits for the server before they see what it said the last time.
const PROFILE_WAIT: Duration = Duration::from_secs(2);

/// What this person changes in their profile right now. Each message says their name and picture, and
/// only this device knows the new ones. If the server's answer gets lost, or the app is closed before it
/// comes, the server has the new picture and everyone would go on seeing the old one.
#[derive(Default, Serialize, Deserialize)]
struct Wish {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    picture: Option<Picture>,
}

impl Wish {
    const KEY: &[u8] = b"nacre.profile_wish";

    async fn load(client: &Client) -> Result<Self> {
        let wish = client.state_store().get_custom_value(Self::KEY).await?;
        let wish = wish.and_then(|wish| serde_json::from_slice(&wish).ok());
        Ok(wish.unwrap_or_default())
    }

    fn is_none(&self) -> bool {
        self.name.is_none() && self.picture.is_none()
    }

    /// What of it is settled goes, and what's still open stays.
    async fn keep(client: &Client, change: impl FnOnce(&mut Self)) -> Result<()> {
        let mut all = Self::load(client).await?;
        change(&mut all);
        let store = client.state_store();
        if all.is_none() {
            store.remove_custom_value(Self::KEY).await?;
        } else {
            let all = serde_json::to_vec(&all)?;
            store.set_custom_value(Self::KEY, all).await?;
        }
        Ok(())
    }

    fn take_out(&self, all: &mut Self) {
        all.name = all.name.take().filter(|_| self.name.is_none());
        all.picture = all.picture.take().filter(|_| self.picture.is_none());
    }

    /// Ask the server for it, and tell this person's messages when it's done.
    async fn come_true(
        self,
        client: &Client,
        change: impl IntoFuture<Output = std::result::Result<(), matrix_sdk::Error>>,
    ) -> Result<()> {
        // Another one can still wait for its answer.
        Self::keep(client, |all| {
            all.name = self.name.clone().or(all.name.take());
            all.picture = self.picture.clone().or(all.picture.take());
        })
        .await?;
        if let Err(error) = crate::error::soon(change).await {
            if error.is_for_now() {
                Self::ask_again(client);
            } else {
                Self::keep(client, |all| self.take_out(all)).await?;
            }
            return Err(error);
        }
        self.is_true(client).await?;
        Self::keep(client, |all| self.take_out(all)).await
    }

    /// Whether the server did it after all. When the connection comes back it's asked, too.
    fn ask_again(client: &Client) {
        let client = client.clone();
        tokio::spawn(async move {
            for wait in [3, 15, 60] {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                if Self::load(&client).await.is_ok_and(|wish| wish.is_none()) {
                    return;
                }
                let _ = ask_profile(&client).await;
            }
        });
    }

    async fn is_true(&self, client: &Client) -> Result<()> {
        if let Some(name) = &self.name {
            crate::names::call_oneself(client, name, true).await?;
        }
        if let Some(picture) = &self.picture {
            crate::names::show_oneself(client, picture.clone()).await?;
        }
        Ok(())
    }

    /// The server just said what the profile is. What it doesn't have yet can still be on its way.
    async fn settle(client: &Client, name: Option<&str>, picture: Option<&str>) -> Result<()> {
        let mut wish = Self::load(client).await?;
        wish.name = wish.name.filter(|wish| name == Some(wish));
        let picture = picture.unwrap_or_default();
        wish.picture = wish.picture.filter(|wish| picture == wish.url);
        if !wish.is_none() {
            wish.is_true(client).await?;
            Self::keep(client, |all| wish.take_out(all)).await?;
            crate::names::tell(client);
        }
        Ok(())
    }
}

impl Engine {
    /// This person's own name and picture. Without a connection, as they were the last time. On a slow
    /// one as well, and the page hears of it if the answer says something else.
    async fn own_profile(&self, client: &Client) -> Result<Value> {
        let known = client.state_store().get_custom_value(OWN_PROFILE);
        let known = known.await.ok().flatten();
        let known = known.and_then(|known| serde_json::from_slice::<Value>(&known).ok());
        let Some(known) = known else {
            return ask_profile(client).await;
        };
        let (engine, client, before) = (self.clone(), client.clone(), known.clone());
        let (late, in_time) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            if let Ok(profile) = ask_profile(&client).await
                && let Err(profile) = late.send(profile)
                && profile != before
            {
                engine.emit("account.profile", profile);
            }
        });
        let answer = tokio::time::timeout(PROFILE_WAIT, in_time).await;
        Ok(answer.ok().and_then(Result::ok).unwrap_or(known))
    }
}

/// What somebody typed as their name when they made the account, until the server has it.
const FIRST_NAME: &[u8] = b"nacre.first_name";

/// The app was closed while the account was being made, or the line broke then.
async fn set_first_name(client: &Client) -> Result<()> {
    let store = client.state_store();
    let Some(name) = store.get_custom_value(FIRST_NAME).await? else {
        return Ok(());
    };
    let name = String::from_utf8_lossy(&name).into_owned();
    let profile = client.account().fetch_user_profile().await?;
    let has = profile.get("displayname").and_then(Value::as_str);
    // A new account is called like its address. Another name was chosen since.
    if has.is_none_or(|has| {
        has.is_empty() || client.user_id().is_some_and(|own| own.localpart() == has)
    }) {
        client.account().set_display_name(Some(&name)).await?;
        crate::names::call_oneself(client, &name, true).await?;
    }
    store.remove_custom_value(FIRST_NAME).await?;
    Ok(())
}

/// What the server says of this person's own name and picture.
async fn ask_profile(client: &Client) -> Result<Value> {
    let store = client.state_store();
    let profile = client.account().fetch_user_profile().await?;
    let profile = json!({
        "user_id": client.user_id(),
        "name": profile.get("displayname"),
        "avatar": profile.get("avatar_url"),
    });
    if let Some(name) = profile["name"].as_str()
        && let Err(error) = crate::names::call_oneself(client, name, false).await
    {
        tracing::warn!("The own name couldn't be noted: {error}");
    }
    let (name, picture) = (profile["name"].as_str(), profile["avatar"].as_str());
    if let Err(error) = Wish::settle(client, name, picture).await {
        tracing::warn!("The others don't hear of the new profile yet: {error}");
    }
    if let Err(error) = store
        .set_custom_value(OWN_PROFILE, profile.to_string().into_bytes())
        .await
    {
        tracing::warn!("The own profile couldn't be kept: {error}");
    }
    Ok(profile)
}

/// What became of a device whose session ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Became {
    /// Somebody removed it, and what it holds goes.
    Gone,
    /// The server still has it, and somebody else used its sign-in.
    Copied,
    /// It's over until the next sign-in.
    Ended,
}

/// Does the server say that this session is over for good, and not only until
/// the next sign-in? Nothing when it can't be reached.
///
/// A server that was put back from last night's copy knows no session of today, and says the same
/// about all of them. It has to say that this happened, or every device would clear itself.
///
/// It also says the same to a folder that was put back from last week, and to one of two copies. Nobody removed
/// those, and what they hold may be nowhere else any more.
async fn what_became(saved: &SavedSession) -> Option<Became> {
    #[derive(Default, Deserialize)]
    struct Answer {
        #[serde(default)]
        errcode: String,
        #[serde(default)]
        soft_logout: bool,
    }
    let server = saved.homeserver.as_ref()?;
    // Whoever reads along could say so, and the chats would be gone.
    let answer = crate::http::strict_client()
        .get(server.join("/_matrix/client/v3/account/whoami").ok()?)
        .bearer_auth(&saved.session.tokens.access_token)
        .send()
        .await
        .ok()?;
    if answer.status().is_server_error() {
        return None;
    }
    let refused = answer.status() == 401;
    let answer: Answer = serde_json::from_str(&answer.text().await.ok()?).unwrap_or_default();
    if !refused || answer.errcode != "M_UNKNOWN_TOKEN" {
        return Some(Became::Ended);
    }
    let (at, server_time) = put_back_at(server).await?;
    let was_put_back = match saved.seen_there {
        Some(seen) => at.is_some_and(|at| at > seen),
        None => was_put_back(at, server_time, saved.seen),
    };
    let there = is_there(server, saved).await;
    if was_put_back {
        // The server still knows about some that they were removed.
        let is_gone = matches!(there, Some(Some(There::Removed)));
        return Some(if is_gone { Became::Gone } else { Became::Ended });
    }
    Some(match there? {
        // It has run out, and the other half that renews it was used up by somebody else.
        Some(There::Yes) => Became::Copied,
        _ if answer.soft_logout => Became::Ended,
        _ => Became::Gone,
    })
}

/// For a device that is being signed out. Whoever can't say it has to look in the list.
async fn is_still_listed(saved: Option<SavedSession>) -> bool {
    let Some((saved, server)) = saved.and_then(|saved| {
        let server = saved.homeserver.clone()?;
        Some((saved, server))
    }) else {
        return true;
    };
    let asked = tokio::time::timeout(Duration::from_secs(8), is_there(&server, &saved)).await;
    !matches!(asked, Ok(Some(None | Some(There::No | There::Removed))))
}

#[derive(Debug, PartialEq)]
enum There {
    Yes,
    No,
    /// It was approved once, and somebody removed it.
    Removed,
}

/// Whether the server still has this device. Nobody can sign in with that, and the sign-in can't say it any more. One
/// that isn't ours doesn't know the question, and then there's nothing in the answer. There's none at all if it's in
/// trouble, and it has to be asked again.
async fn is_there(server: &url::Url, saved: &SavedSession) -> Option<Option<There>> {
    #[derive(Deserialize)]
    struct Answer {
        there: bool,
        #[serde(default)]
        removed: bool,
    }
    let meta = &saved.session.meta;
    let question = json!({ "user": meta.user_id, "device": meta.device_id });
    let answer = crate::http::strict_client()
        .post(server.join("/_nacre/device").ok()?)
        .body(question.to_string())
        .send()
        .await
        .ok()?;
    let status = answer.status();
    let text = answer.text().await.ok()?;
    if status == 200 {
        let answer: Answer = serde_json::from_str(&text).ok()?;
        return Some(Some(match answer {
            Answer { there: true, .. } => There::Yes,
            Answer { removed: true, .. } => There::Removed,
            _ => There::No,
        }));
    }
    tracing::info!("The server doesn't say whether it still has the device: {status}");
    // Whatever else stands in the way, like a proxy, says nothing about the device.
    let is_unknown = [404, 405].contains(&status.as_u16()) || text.contains("M_UNRECOGNIZED");
    is_unknown.then_some(None)
}

/// Whether a server at this address still has this device, or was put back to a copy that may not. The sign-in isn't shown
/// there: nobody knows yet whose address it is, and after a move it can have run out.
async fn knows_us(server: &url::Url, saved: &SavedSession) -> bool {
    if matches!(is_there(server, saved).await, Some(Some(There::Yes))) {
        return true;
    }
    was_put_back_since(server, saved.seen).await == Some(true)
}

/// Whether the server was put back to a copy after that moment here. Nothing if it can't be reached.
pub(crate) async fn was_put_back_since(server: &url::Url, seen: u64) -> Option<bool> {
    let (at, server_time) = put_back_at(server).await?;
    Some(was_put_back(at, server_time, seen))
}

/// When the server was last put back from a copy, if ever, and what time it is there. Nothing when
/// it can't be reached.
async fn put_back_at(server: &url::Url) -> Option<(Option<u64>, Option<u64>)> {
    let restored = crate::http::strict_client()
        .get(server.join("/.well-known/nacre/restored").ok()?)
        .send()
        .await
        .ok()?;
    let is_there = restored.status().is_success();
    // All devices ask at once when it was. A refusal, or something else in its place, isn't a no.
    if !is_there && ![404, 410].contains(&restored.status().as_u16()) {
        return None;
    }
    let date = restored.headers().get("date");
    let date = date.and_then(|date| httpdate::parse_http_date(date.to_str().ok()?).ok());
    let server_time = date.map(millis);
    let text = restored.text().await.ok()?;
    let at = match is_there {
        true => Some(text.trim().parse().ok()?),
        false => None,
    };
    Some((at, server_time))
}

/// Whether the server was put back from a copy, at `restored`, after it last knew this device.
fn was_put_back(restored: Option<u64>, server_time: Option<u64>, seen: u64) -> bool {
    // Two clocks. What passed since then is the same on both.
    let since = now().saturating_sub(seen);
    let seen = server_time.unwrap_or_else(now).saturating_sub(since);
    restored.is_some_and(|restored| restored > seen)
}

pub(crate) fn password_auth(client: &Client, password: &str, session: Option<String>) -> AuthData {
    let user = client.user_id().expect("signed in").to_owned();
    let identifier = UserIdentifier::Matrix(user.into());
    AuthData::Password(assign!(Password::new(identifier, password.to_owned()), {
        session
    }))
}

/// Ask the server whether this is the password. It checks one before it removes
/// devices, also when there are none to remove.
pub(crate) async fn check_password(client: &Client, password: &str) -> Result<()> {
    let auth = password_auth(client, password, None);
    client
        .delete_devices(&[], Some(auth))
        .await
        .map_err(wrong_password)?;
    Ok(())
}

impl Engine {
    async fn password_is_settled(&self) -> Result<()> {
        let active = self.active().await?;
        let store = active.client.state_store();
        store.remove_custom_value(PASSWORD_BEGUN).await?;
        if active.password_waits.swap(false, Ordering::Relaxed) {
            self.emit("app.state", self.state().await?);
        }
        Ok(())
    }

    /// Sign out every device of this person but this one.
    async fn sign_out_others_of(&self, client: &Client, password: &str) -> Result<()> {
        let all = patiently!(client.devices())?.devices.into_iter();
        let own = client.device_id();
        let mut others: BTreeSet<_> = all.map(|device| device.device_id).collect();
        // The server could leave one out.
        let known = crate::trust::own_other_devices(client).await?;
        others.extend(known.iter().map(|device| device.device_id().to_owned()));
        others.extend(crate::devices::seen(client).await?);
        others.retain(|device| Some(&**device) != own);
        if others.is_empty() {
            // Nothing else would say now that this isn't the password.
            return check_password(client, password).await;
        }
        let others: Vec<_> = others.into_iter().collect();
        let remove = async {
            let auth = || Some(password_auth(client, password, None));
            patiently!(client.delete_devices(&others, auth()))?;
            Ok(())
        };
        crate::devices::remove(&*self.active().await?, &others, remove).await
    }
}

/// Fetches the keys that wait for this device on the server, before it goes. What came while it had
/// no connection could never be opened otherwise, not even on the next device: nobody else puts
/// these keys into the backup.
async fn last_keys(active: &Active) {
    let Some(permit) = active.sync.try_get_encryption_sync_permit() else {
        return;
    };
    let timeouts = Some((Duration::ZERO, KEYS_ON_THE_WAY));
    let Ok(service) = EncryptionSyncService::new(active.client.clone(), timeouts).await else {
        return;
    };
    // Each brings up to fifty.
    let mut answers = std::pin::pin!(service.run_iterations(permit).take(10));
    while let Some(Ok(())) = answers.next().await {}
}

fn is_short(passcode: &str) -> bool {
    passcode.chars().count() < 6
}

fn not_proven() -> Error {
    Error::new("needs_proof", "Enter your password first.")
}

fn is_timeout(error: &matrix_sdk::HttpError) -> bool {
    match error {
        matrix_sdk::HttpError::Reqwest(error) => error.is_timeout(),
        matrix_sdk::HttpError::Cached(error) => is_timeout(error),
        _ => false,
    }
}

fn code_of(error: &matrix_sdk::HttpError) -> String {
    let kind = error.client_api_error_kind();
    kind.map_or_else(String::new, |kind| kind.errcode().to_string())
}

/// In seconds since 1970, if it refused a proof only for that.
fn time_of_the_server(error: &matrix_sdk::HttpError) -> Option<u64> {
    let data = error.client_api_error_kind()?.custom_json_data()?;
    let at = data
        .get("at")
        .filter(|_| code_of(error) == "M_NACRE_PROOF_TOO_OLD");
    at?.as_u64()
}

pub(crate) fn wrong_password(error: impl Into<Error>) -> Error {
    let error = error.into();
    if error.code == "forbidden" || error.message.contains("401") {
        return Error::new("wrong_password", "The username or password isn’t right.");
    }
    error
}

fn connection_name(state: &SyncState) -> &'static str {
    match state {
        SyncState::Running => "online",
        SyncState::Idle => "connecting",
        _ => "offline",
    }
}

/// The saved account is being opened, until this goes away.
struct Opening<'a>(&'a AtomicBool);

impl<'a> Opening<'a> {
    fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Relaxed);
        Self(flag)
    }
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

fn default_device_name() -> String {
    let system = match std::env::consts::OS {
        "macos" => "Mac",
        "windows" => "Windows",
        "linux" => "Linux",
        "android" => "Android",
        "ios" => "iPhone",
        other => other,
    };
    format!("Nacre on {system}")
}

const CODE: &str = "m.login.registration_token";

fn code_is_no_good() -> Error {
    Error::new(
        "needs_invite_code",
        "That invite code doesn’t work. It may be used up or too old, so ask for a new one.",
    )
}
const NOTHING: &str = "m.login.dummy";

#[derive(Debug, PartialEq)]
enum Step<'a> {
    Code(&'a str),
    Nothing,
}

/// What a server wants next for a new account: `flows` are its ways to one, `done` what it already has.
fn next_step<'a>(flows: &[Vec<&str>], done: &[&str], code: Option<&'a str>) -> Result<Step<'a>> {
    let known = |flow: &&Vec<&str>| flow.iter().all(|stage| [CODE, NOTHING].contains(stage));
    let (coded, open): (Vec<_>, Vec<_>) = flows
        .iter()
        .filter(known)
        .partition(|flow| flow.contains(&CODE));
    let flow = match code {
        Some(_) => coded.first().or(open.first()),
        None => open.first(),
    };
    let Some(flow) = flow else {
        return Err(if coded.is_empty() {
            Error::new(
                "register_elsewhere",
                "This server only creates accounts on its own website.",
            )
        } else {
            Error::new("needs_invite_code", "This server asks for an invite code.")
        });
    };
    match (flow.iter().find(|stage| !done.contains(stage)), code) {
        (Some(&CODE), Some(code)) => Ok(Step::Code(code)),
        _ => Ok(Step::Nothing),
    }
}

/// A username as people type it at the sign-in: “@ann”, “ann:example.org” and “ann@example.org” are ann.
fn known_name(typed: &str) -> String {
    let typed = typed.trim();
    let name = typed.strip_prefix('@').unwrap_or(typed);
    match name.split_once([':', '@']) {
        Some((name, server)) if !name.is_empty() && !server.is_empty() => {
            format!("@{}:{server}", name.to_lowercase())
        }
        _ => name.to_owned(),
    }
}

/// The username of a new account, without what only a whole address has.
fn new_name(typed: &str) -> String {
    let typed = typed.trim();
    let name = match typed.strip_prefix('@') {
        Some(address) => address.split(':').next().unwrap_or(address),
        None => typed,
    };
    name.to_lowercase()
}

/// What `proof_of_this_device` makes. A long name that somebody gave it can have a colon too.
fn is_proof(name: &str) -> bool {
    let sign = |one: char| one.is_ascii_alphanumeric() || "+/=_-".contains(one);
    name.split_once(':').is_some_and(|(at, signature)| {
        !at.is_empty()
            && at.chars().all(|one| one.is_ascii_digit())
            && signature.len() > 60
            && signature.chars().all(sign)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_name_is_no_proof() {
        assert!(is_proof(&format!("1798813870:{}", "aB3+/".repeat(20))));
        assert!(!is_proof("రవి ఫోన్: ఇంట్లో వాడేది, ఆఫీసులో కాదు"));
        assert!(!is_proof(&format!("My phone: {}", "a".repeat(80))));
        assert!(!is_proof("12:30"));
    }

    #[test]
    fn a_proof_lasts_five_minutes() {
        assert!(is_fresh(Duration::from_secs(4 * 60 + 59)));
        assert!(!is_fresh(Duration::from_secs(5 * 60)));
    }

    #[test]
    fn a_username_is_understood_as_people_type_it() {
        for typed in [" ann", "@ann"] {
            assert_eq!(known_name(typed), "ann");
        }
        for typed in ["@Ann:example.org", "ann:example.org", "ann@example.org"] {
            assert_eq!(known_name(typed), "@ann:example.org");
        }
        for typed in ["Ann ", "@ann", "@ann:example.org"] {
            assert_eq!(new_name(typed), "ann");
        }
        // These aren't names, and the server says so.
        assert_eq!(new_name("ann smith"), "ann smith");
        assert_eq!(known_name("ann:"), "ann:");
    }

    #[tokio::test]
    async fn a_device_without_its_key_starts_again_only_when_told() {
        let dir = tempfile::tempdir().unwrap();
        let secret = crate::vault::random_secret();
        let engine = Engine::new(dir.path(), secret.clone()).unwrap();
        engine.dispatch("app.start", json!({})).await.unwrap();
        let untouched = engine.dispatch("app.clear", json!({})).await;
        assert_eq!(untouched.unwrap_err().code, "bad_request");
        drop(engine);
        std::fs::remove_file(dir.path().join("vault.json")).unwrap();
        std::fs::create_dir(dir.path().join("store")).unwrap();

        let engine = Engine::new(dir.path(), secret).unwrap();
        let state = engine.dispatch("app.start", json!({})).await.unwrap();
        assert_eq!(state["phase"], "damaged");
        let state = engine.dispatch("app.clear", json!({})).await.unwrap();
        assert_eq!(state["phase"], "signed_out");
        assert!(!dir.path().join("store").exists());
    }

    /// Something that tidies up the disk can take the one small file with the sign-in.
    #[tokio::test]
    async fn chats_dont_go_because_the_sign_in_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let secret = crate::vault::random_secret();
        let engine = Engine::new(dir.path(), secret.clone()).unwrap();
        engine.dispatch("app.start", json!({})).await.unwrap();
        engine.note_signed_in();
        drop(engine);
        std::fs::create_dir(dir.path().join("store")).unwrap();

        let engine = Engine::new(dir.path(), secret.clone()).unwrap();
        let state = engine.dispatch("app.start", json!({})).await.unwrap();
        assert_eq!(state["phase"], "damaged");
        assert!(dir.path().join("store").exists());
        // Once the user clears it, the next start finds nothing wrong.
        engine.dispatch("app.clear", json!({})).await.unwrap();
        assert!(!dir.path().join("store").exists());
        drop(engine);
        let engine = Engine::new(dir.path(), secret).unwrap();
        let state = engine.dispatch("app.start", json!({})).await.unwrap();
        assert_eq!(state["phase"], "signed_out");
    }

    #[tokio::test]
    async fn what_a_sign_out_left_behind_goes_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let secret = crate::vault::random_secret();
        let engine = Engine::new(dir.path(), secret.clone()).unwrap();
        engine.dispatch("app.start", json!({})).await.unwrap();
        drop(engine);
        for folder in ["store", "search"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
            std::fs::write(dir.path().join(folder).join("words"), "hello").unwrap();
        }
        let engine = Engine::new(dir.path(), secret).unwrap();
        let state = engine.dispatch("app.start", json!({})).await.unwrap();
        assert_eq!(state["phase"], "signed_out");
        for folder in ["store", "search"] {
            assert!(!dir.path().join(folder).exists());
        }
    }

    #[tokio::test]
    async fn a_known_server_is_used_without_asking_and_only_with_https() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path(), crate::vault::random_secret()).unwrap();
        engine.dispatch("app.start", json!({})).await.unwrap();
        // Nothing answers at this address, and nothing has to.
        let known = url::Url::parse("https://real.chat.invalid/").unwrap();
        let client = engine.client("chat.invalid", Some(&known)).await;
        assert_eq!(client.unwrap().homeserver(), known);
        let open = url::Url::parse("http://real.chat.invalid/").unwrap();
        let refused = engine.client("chat.invalid", Some(&open)).await;
        assert_eq!(refused.err().unwrap().code, "bad_server");
    }

    #[tokio::test]
    async fn a_new_page_finds_the_app_locked() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path(), crate::vault::random_secret()).unwrap();
        let start = async |new_page: bool| {
            let page = json!({ "new_page": new_page });
            engine.dispatch("app.start", page).await.unwrap()["phase"].clone()
        };
        assert_eq!(start(true).await, "signed_out");
        assert_eq!(start(true).await, "signed_out");
        let lock = json!({ "passcode": "2718281" });
        engine.dispatch("app.set_passcode", lock).await.unwrap();
        assert_eq!(start(false).await, "signed_out");
        assert_eq!(start(true).await, "locked");
        assert_eq!(start(false).await, "locked");
        let open = json!({ "passcode": "2718281" });
        engine.dispatch("app.unlock", open).await.unwrap();
        assert_eq!(start(false).await, "signed_out");
    }

    #[tokio::test]
    async fn only_the_right_passcode_makes_the_lock_weaker() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path(), crate::vault::random_secret()).unwrap();
        engine.dispatch("app.start", json!({})).await.unwrap();
        let check = async |passcode: &str| {
            let args = json!({ "passcode": passcode });
            let checked = engine.dispatch("app.check_passcode", args).await;
            checked.map(drop).map_err(|error| error.code)
        };
        // Without app lock there's nothing to ask for.
        assert_eq!(check("").await, Ok(()));
        let lock = json!({ "passcode": "2718281" });
        engine.dispatch("app.set_passcode", lock).await.unwrap();
        assert_eq!(check("2718282").await, Err("wrong_passcode"));
        assert_eq!(check("2718281").await, Ok(()));
        // A locked app says nothing, and it doesn't open this way either.
        engine.dispatch("app.lock", json!({})).await.unwrap();
        assert_eq!(check("2718281").await, Err("locked"));
        let state = engine.dispatch("app.state", json!({})).await.unwrap();
        assert_eq!(state["phase"], "locked");
        // It counts as a try like any other.
        let open = json!({ "passcode": "2718281" });
        engine.dispatch("app.unlock", open).await.unwrap();
        for _ in 0..5 {
            assert_eq!(check("1234567").await, Err("wrong_passcode"));
        }
        assert_eq!(check("2718281").await, Err("wait"));
    }

    #[tokio::test]
    async fn signing_out_changes_the_key_of_this_device() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path(), crate::vault::random_secret()).unwrap();
        engine.dispatch("app.start", json!({})).await.unwrap();
        let before = engine.key().await.unwrap();
        let lock = json!({ "passcode": "2718281" });
        engine.dispatch("app.set_passcode", lock).await.unwrap();

        engine.dispatch("account.logout", json!({})).await.unwrap();
        assert_ne!(*engine.key().await.unwrap(), *before);
        let state = engine.dispatch("app.state", json!({})).await.unwrap();
        assert_eq!(state["phase"], "signed_out");
        assert_eq!(state["has_passcode"], false);
    }

    #[tokio::test]
    async fn the_key_goes_also_when_a_file_cant_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(dir.path(), crate::vault::random_secret()).unwrap();
        engine.dispatch("app.start", json!({})).await.unwrap();
        let before = engine.key().await.unwrap();
        // It isn't a folder, so it stays.
        std::fs::write(dir.path().join("search"), "words").unwrap();

        let said = engine.dispatch("account.logout", json!({})).await;
        assert!(said.is_err());
        assert_ne!(*engine.key().await.unwrap(), *before);
    }

    #[test]
    fn a_server_that_was_put_back_is_told_from_one_that_removed_the_device() {
        const HOUR: u64 = 60 * 60 * 1000;
        let seen = now() - HOUR;
        assert!(!was_put_back(None, None, seen));
        assert!(was_put_back(Some(seen + 1000), None, seen));
        assert!(!was_put_back(Some(seen - 1000), None, seen));
        // This device's clock is a day ahead of the server's.
        let server_time = now() - 24 * HOUR;
        let seen_there = server_time - HOUR;
        assert!(was_put_back(
            Some(seen_there + 1000),
            Some(server_time),
            seen
        ));
        assert!(!was_put_back(
            Some(seen_there - 1000),
            Some(server_time),
            seen
        ));
        // Saved before this was remembered.
        assert!(was_put_back(Some(seen), None, 0));
        assert!(!was_put_back(None, None, 0));
    }

    #[test]
    fn a_new_account_goes_through_the_steps_of_a_server() {
        // Synapse with invitations asks for both, one after the other.
        let synapse = [vec![CODE, NOTHING]];
        assert_eq!(
            next_step(&synapse, &[], Some("abc")).unwrap(),
            Step::Code("abc")
        );
        assert_eq!(
            next_step(&synapse, &[CODE], Some("abc")).unwrap(),
            Step::Nothing
        );
        assert_eq!(
            next_step(&synapse, &[], None).unwrap_err().code,
            "needs_invite_code"
        );
        assert_eq!(
            next_step(&[vec![CODE]], &[], Some("abc")).unwrap(),
            Step::Code("abc")
        );
        // An open server, with or without a code that it doesn't ask for.
        for code in [None, Some("abc")] {
            assert_eq!(
                next_step(&[vec![NOTHING]], &[], code).unwrap(),
                Step::Nothing
            );
        }
        let mail = [vec!["m.login.email.identity", NOTHING]];
        assert_eq!(
            next_step(&mail, &[], Some("abc")).unwrap_err().code,
            "register_elsewhere"
        );
    }
}
