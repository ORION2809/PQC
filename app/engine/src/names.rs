//! What people call themselves, and what they look like.
//!
//! Names stand in the list of members, and the server can write any name there. If it gave two people
//! in a group each other's names, everything that one of them says would seem to come from the other.
//! So each message says inside the encryption what its sender is called, and from then on that counts.
//! Until someone has written something, their name is what the server says, as for everyone whom this
//! person has never heard from.
//!
//! The same goes for their picture. It lies on the server for everyone to see, so each message also says
//! the hash of it, and the app shows no other one.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Arc, LazyLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use matrix_sdk::{
    Client, Room,
    deserialized_responses::{EncryptionInfo, TimelineEvent, VerificationLevel, VerificationState},
    ruma::{OwnedRoomId, OwnedUserId, RoomId, UserId, events::AnySyncTimelineEvent, serde::Raw},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, broadcast};

use crate::{
    Active, Engine, Result,
    clock::{is_to_come, to_sign, words_until},
    looks,
};

const NAME: &str = "io.github.orion2809.name";
/// An event with nothing else in it, for when somebody gave themselves a new name.
pub(crate) const NEW_NAME: &str = "io.github.orion2809.new_name";
const KEY: &[u8] = b"nacre.names";
const CHANGED: &[u8] = b"nacre.names.changed";
/// More than this isn't believed, in milliseconds. A name from the future could never be changed.
const CLOCKS_DIFFER: u64 = 10 * 60 * 1000;
/// Nobody reads more of a name.
const LONGEST: usize = 100;
/// No address of a picture is longer.
const LONGEST_ADDRESS: usize = 512;

/// A picture that lies on the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Picture {
    /// Empty for none.
    pub url: String,
    /// SHA-256, base64.
    #[serde(default)]
    pub hash: String,
}

impl Picture {
    pub(crate) fn of(url: &str, bytes: &[u8]) -> Self {
        Self {
            url: url.to_owned(),
            hash: hash_of(bytes),
        }
    }

    pub(crate) fn none() -> Self {
        Self {
            url: String::new(),
            hash: String::new(),
        }
    }

    pub(crate) fn is_fine(&self) -> bool {
        self.url.len() <= LONGEST_ADDRESS && self.hash.len() <= 64
    }

    /// Its address, or nothing if there's none.
    pub(crate) fn address(self) -> Option<String> {
        Some(self.url).filter(|url| !url.is_empty())
    }
}

fn hash_of(bytes: &[u8]) -> String {
    STANDARD.encode(Sha256::digest(bytes))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Said {
    name: String,
    /// Since when, in milliseconds since 1970. Older messages can come later, and another device of
    /// the same person may not know of it yet.
    at: u64,
    /// Nothing if they never said it. Then it's the server's word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picture: Option<Picture>,
    /// Since when each of the two, because one device can change the name while another one, which
    /// hasn't heard of that, changes the picture. Older versions say one time for both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picture_at: Option<u64>,
}

impl Said {
    fn name_since(&self) -> u64 {
        self.name_at.map_or(self.at, |at| at.min(self.at))
    }

    fn picture_since(&self) -> u64 {
        self.picture_at.map_or(self.at, |at| at.min(self.at))
    }

    fn say(&self, client: &Client) {
        client.say_with_every_message(NAME, json!(self));
    }
}

type Names = BTreeMap<OwnedUserId, Said>;

/// Who said a new name or picture just now, and to which account. An open chat shows them on every
/// message of theirs, and what the server noted about it can come before their own word.
static NEWS: LazyLock<broadcast::Sender<(OwnedUserId, OwnedUserId)>> =
    LazyLock::new(|| broadcast::channel(64).0);

pub(crate) fn news() -> broadcast::Receiver<(OwnedUserId, OwnedUserId)> {
    NEWS.subscribe()
}

/// The names that each account on this device has heard.
static HEARD: LazyLock<RwLock<HashMap<OwnedUserId, Names>>> = LazyLock::new(Default::default);

/// The same by what they look like, until somebody has a new one.
type ByLooks = HashMap<Arc<str>, BTreeSet<OwnedUserId>>;
static BY_LOOKS: LazyLock<RwLock<HashMap<OwnedUserId, Arc<ByLooks>>>> =
    LazyLock::new(Default::default);
/// Whom the chats for two are with, and what their names look like.
static CONTACTS: LazyLock<RwLock<HashMap<OwnedUserId, HashMap<OwnedUserId, Arc<str>>>>> =
    LazyLock::new(Default::default);

/// The user has a chat for two with somebody of that name.
pub(crate) fn note_contact(own: &UserId, contact: &UserId, name: &str) {
    let name = looks::fold(name);
    let is_known = |all: &HashMap<_, HashMap<OwnedUserId, Arc<str>>>| {
        all.get(own).and_then(|all| all.get(contact)) == Some(&name)
    };
    if !is_known(&CONTACTS.read().expect("not poisoned")) {
        let mut all = CONTACTS.write().expect("not poisoned");
        let all = all.entry(own.to_owned()).or_default();
        all.insert(contact.to_owned(), name);
    }
}

/// Whether a name looks like the one of somebody else with whom the user has a chat for two.
pub(crate) fn is_of_a_contact(own: &UserId, user: &UserId, name: &str) -> bool {
    let name = looks::fold(name);
    let all = CONTACTS.read().expect("not poisoned");
    let mut all = all.get(own).into_iter().flatten();
    all.any(|(contact, theirs)| contact != user && *theirs == name)
}

/// Whether anybody else whom this user has ever heard from, in whatever group, is called like that.
pub(crate) fn is_of_somebody_else(own: &UserId, user: &UserId, name: &str) -> bool {
    let known = BY_LOOKS.read().expect("not poisoned").get(own).cloned();
    let by_looks = known.unwrap_or_else(|| {
        let mut by_looks = ByLooks::new();
        // Held until it's there, so that no newer name is missing in it.
        let mut all = BY_LOOKS.write().expect("not poisoned");
        let heard = HEARD.read().expect("not poisoned");
        for (user, said) in heard.get(own).into_iter().flatten() {
            let users = by_looks.entry(looks::fold(&said.name)).or_default();
            users.insert(user.clone());
        }
        let by_looks = Arc::new(by_looks);
        all.insert(own.to_owned(), by_looks.clone());
        by_looks
    });
    let all = by_looks.get(&looks::fold(name));
    all.is_some_and(|all| all.iter().any(|one| one != user))
}

/// Whether that is news.
fn hear(names: &mut Names, user: &UserId, said: Said, now: u64) -> bool {
    let name = shortened(&said.name);
    if crate::timeline::says_nothing(&name) || said.at > now.saturating_add(CLOCKS_DIFFER) {
        return false;
    }
    let (name_at, picture_at) = (said.name_since(), said.picture_since());
    let picture = said.picture.filter(Picture::is_fine);
    let said = Said {
        name_at: Some(name_at),
        picture_at: picture.as_ref().map(|_| picture_at),
        at: said.at,
        name,
        picture,
    };
    // One from days to come was believed by mistake, and nothing would ever come after it.
    let is_right = |before: &&Said| before.at <= now.saturating_add(CLOCKS_DIFFER);
    let Some(before) = names.get(user).filter(is_right) else {
        names.insert(user.to_owned(), said);
        return true;
    };
    // Each of the two for itself: whoever changed only one of them may not know the other one yet.
    let mut now = before.clone();
    now.at = before.at.max(said.at);
    now.name_at = Some(before.name_since());
    now.picture_at = before.picture.as_ref().map(|_| before.picture_since());
    // Of two from the same moment it's the same one for everybody, whichever comes first. Or whoever says so could
    // have another name with each of them, for good.
    if (said.name_since(), &said.name) > (before.name_since(), &before.name) {
        now.name_at = said.name_at;
        now.name = said.name;
    }
    let which = |one: &Option<Picture>| one.as_ref().map(|one| (one.hash.clone(), one.url.clone()));
    let (then, known) = (said.picture_at, now.picture_at);
    if said.picture.is_some() && (then, which(&said.picture)) > (known, which(&before.picture)) {
        now.picture_at = said.picture_at;
        now.picture = said.picture;
    }
    let is_news = now.name != before.name || now.picture != before.picture;
    names.insert(user.to_owned(), now);
    is_news
}

/// To be called when an account is opened.
pub(crate) async fn start(client: &Client) -> Result<()> {
    let Some(own) = client.user_id() else {
        return Ok(());
    };
    let mut saved = client.state_store().get_custom_value(KEY).await;
    // It can fail for a moment. Then everybody's name would be the server's word again.
    for _ in 0..20 {
        let Err(error) = &saved else { break };
        tracing::warn!("The names of people couldn't be read: {error}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        saved = client.state_store().get_custom_value(KEY).await;
    }
    let names: Names = match saved? {
        Some(saved) => serde_json::from_slice(&saved)?,
        None => Names::default(),
    };
    if let Some(said) = names.get(own) {
        said.say(client);
    }
    let mut heard = HEARD.write().expect("not poisoned");
    // What came while this was read stays.
    heard.entry(own.to_owned()).or_insert(names);
    drop(heard);
    BY_LOOKS.write().expect("not poisoned").remove(own);
    Ok(())
}

/// To be called when an account is closed.
pub(crate) fn forget(own: &UserId) {
    HEARD.write().expect("not poisoned").remove(own);
    OF_GROUPS.write().expect("not poisoned").remove(own);
    BY_LOOKS.write().expect("not poisoned").remove(own);
    CONTACTS.write().expect("not poisoned").remove(own);
}

/// `at` is when it came, by the server's clock.
async fn note(client: &Client, user: &UserId, said: Said, at: u64) -> Result<bool> {
    let Some(own) = client.user_id() else {
        return Ok(false);
    };
    // As long as the list couldn't be read, nothing is written over it.
    if !HEARD.read().expect("not poisoned").contains_key(own) {
        start(client).await?;
    }
    let (before, news) = {
        let mut heard = HEARD.write().expect("not poisoned");
        // The account was closed in between.
        let Some(names) = heard.get_mut(own) else {
            return Ok(false);
        };
        let before = names.get(user).map(|said| said.name.clone());
        let is_news = hear(names, user, said, words_until());
        // Nearly always it's what everyone knows, and the list holds all people ever heard of.
        (before, is_news.then(|| names.clone()))
    };
    if let Some(names) = &news {
        BY_LOOKS.write().expect("not poisoned").remove(own);
        if user == own
            && let Some(said) = names.get(own)
        {
            said.say(client);
        }
        let now = names.get(user).map(|said| said.name.clone());
        let names = serde_json::to_vec(names)?;
        client.state_store().set_custom_value(KEY, names).await?;
        if let Some(now) = now.filter(|now| user != own && Some(now) != before.as_ref()) {
            static TURN: Mutex<()> = Mutex::const_new(());
            let _turn = TURN.lock().await;
            let mut all = changes(client).await?;
            all.insert(user.to_owned(), Change { before, now, at });
            let all = serde_json::to_vec(&all)?;
            client.state_store().set_custom_value(CHANGED, all).await?;
        }
        // Nobody listens while no chat is open.
        let _ = NEWS.send((own.to_owned(), user.to_owned()));
    }
    Ok(news.is_some())
}

/// This user has a new name, or signed in on a new device, and the server said what it is.
pub(crate) async fn call_oneself(client: &Client, name: &str, is_new: bool) -> Result<()> {
    if let Some(own) = client.user_id() {
        // A word of the server's doesn't count more than what another device said. Only a newer one of its own does:
        // somebody can have changed their name before they had anybody to say it to.
        let last = said_by(own, own).filter(|last| last.name != shortened(name));
        let last = last.map_or(0, |last| last.name_since());
        let after = if last < BY_THE_SERVER { last + 1 } else { 1 };
        let at = if is_new { now_or_later(own) } else { after };
        let said = Said {
            name: name.to_owned(),
            at,
            picture: None,
            name_at: None,
            picture_at: None,
        };
        note(client, own, said, 0).await?;
    }
    Ok(())
}

/// Up to here it's no time: so often the server said another name.
const BY_THE_SERVER: u64 = 1_000_000;

/// Later than what was said last, also if the clock went back since.
fn now_or_later(own: &UserId) -> u64 {
    to_sign().max(said_by(own, own).map_or(0, |last| last.at.saturating_add(1)))
}

/// This user has a new picture, or none any more.
pub(crate) async fn show_oneself(client: &Client, picture: Picture) -> Result<()> {
    let Some(own) = client.user_id() else {
        return Ok(());
    };
    let (name, name_at) = match said_by(own, own) {
        Some(said) => (Some(said.name.clone()), said.name_since()),
        None => (client.account().get_display_name().await?, 1),
    };
    let said = Said {
        name: name.unwrap_or_else(|| own.localpart().to_owned()),
        at: now_or_later(own),
        picture: Some(picture),
        name_at: Some(name_at),
        picture_at: None,
    };
    note(client, own, said, 0).await?;
    Ok(())
}

/// Tell everyone about the own new name. The next message in each chat would say it, too.
pub(crate) fn tell(client: &Client) {
    let client = client.clone();
    tokio::spawn(async move { crate::new_name::note(&client).await });
}

/// Whether what a message says about people and chats comes from its sender.
///
/// Without encryption the server could have written it, or let a device say it that isn't theirs. It
/// could also show another identity in place of theirs: until the user has looked at that, its words
/// don't count. And a device of anybody's that was removed here has nothing to say any more.
pub(crate) async fn is_from_them(client: &Client, info: &EncryptionInfo) -> bool {
    let is_approved = matches!(
        info.verification_state,
        VerificationState::Verified
            | VerificationState::Unverified(VerificationLevel::UnverifiedIdentity)
    );
    if !is_approved {
        return false;
    }
    let encryption = client.encryption();
    let identity = encryption.get_user_identity(&info.sender).await;
    if !matches!(identity, Ok(Some(identity)) if !identity.needs_approval()) {
        return false;
    }
    if !matches!(
        crate::let_in::is_told_otherwise(client, &info.sender).await,
        Ok(false)
    ) {
        return false;
    }
    let Some(device) = &info.sender_device else {
        return true;
    };
    if crate::devices::is_out(client, &info.sender, device).await {
        return false;
    }
    // While one of the user's own devices was removed, whoever has that one can approve another. What such a one says
    // counts once the user says that it's theirs, and then it tells this device all of it again.
    if Some(&*info.sender) != client.user_id() || Some(&**device) == client.device_id() {
        return true;
    }
    let device = match encryption.get_device(&info.sender, device).await {
        Ok(Some(device)) => device,
        // It has signed out since. What it said before that counts, unless one was removed: nobody can tell then
        // whether the user knew this one.
        Ok(None) => return matches!(crate::devices::is_any_out(client).await, Ok(false)),
        Err(_) => return false,
    };
    let unclear = crate::devices::unclear(client).await;
    unclear.is_ok_and(|unclear| !unclear(&crate::devices::mark(&device)))
}

/// Look at what a message says about its sender.
pub(crate) async fn read(
    client: &Client,
    event: &Raw<AnySyncTimelineEvent>,
    info: Option<&EncryptionInfo>,
) -> Result<bool> {
    let Some(info) = info else {
        return Ok(false);
    };
    let Ok(Some(content)) = event.get_field::<Value>("content") else {
        return Ok(false);
    };
    let Ok(said) = Said::deserialize(&content[NAME]) else {
        return Ok(false);
    };
    // Every message says it, and nearly always it's what is known. To see who says it takes several looks
    // into the store.
    if client
        .user_id()
        .is_some_and(|own| says_nothing_new(own, &info.sender, &said))
    {
        return Ok(false);
    }
    if !is_from_them(client, info).await {
        return Ok(false);
    }
    let at = event.get_field::<u64>("origin_server_ts").ok().flatten();
    note(client, &info.sender, said, at.unwrap_or(0)).await
}

/// Somebody in this chat is called something else than before.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct NewName {
    user: OwnedUserId,
    /// Nothing if only the server has said one: it could write any sentence into the chat with that.
    before_name: Option<String>,
    now_name: String,
    at: u64,
}

/// Who in this chat, of those who wrote these, said a new name that the server didn't tell of. Whoever says it only
/// inside the encryption could be called something else with each person, and nobody would see that it changed. They
/// can have said it in another chat.
pub(crate) async fn renamed(
    room: &Room,
    events: &[TimelineEvent],
    is_blocked: impl Fn(&UserId) -> bool,
) -> Result<Vec<NewName>> {
    let client = room.client();
    let changed = changes(&client).await?;
    let writers: BTreeSet<_> = events
        .iter()
        .filter_map(|event| Some(event.encryption_info()?.sender.clone()))
        .filter(|user| !is_blocked(user))
        .collect();
    let mut found = Vec::new();
    for user in writers {
        let Some(change) = changed.get(&user) else {
            continue;
        };
        let member = room.get_member_no_sync(&user).await?;
        let there = member.as_ref().and_then(|member| member.display_name());
        found.extend(change.as_a_line(user, there));
    }
    Ok(found)
}

/// The last time that somebody said a new name.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Change {
    /// Nothing if they had never said one. Until then they had the one that the server gives.
    before: Option<String>,
    now: String,
    /// When that message came, by the server's clock.
    at: u64,
}

impl Change {
    /// `there` is what the server calls them in the chat. Where that's the same the chat has a line already.
    fn as_a_line(&self, user: OwnedUserId, there: Option<&str>) -> Option<NewName> {
        let there = there.map(shortened).unwrap_or_default();
        // It's their first one. Nobody knew them by another.
        if self.before.is_none() && there.is_empty() {
            return None;
        }
        (there != self.now && self.before.as_ref() != Some(&self.now)).then(|| NewName {
            user,
            before_name: self.before.clone(),
            now_name: self.now.clone(),
            at: self.at,
        })
    }
}

async fn changes(client: &Client) -> Result<BTreeMap<OwnedUserId, Change>> {
    let saved = client.state_store().get_custom_value(CHANGED).await?;
    Ok(saved
        .and_then(|saved| serde_json::from_slice(&saved).ok())
        .unwrap_or_default())
}

fn shortened(name: &str) -> String {
    name.trim().chars().take(LONGEST).collect()
}

fn says_nothing_new(own: &UserId, user: &UserId, said: &Said) -> bool {
    let Some(before) = said_by(own, user) else {
        return false;
    };
    let mut names = Names::from([(user.to_owned(), before.clone())]);
    hear(&mut names, user, said.clone(), words_until());
    names.get(user).is_some_and(|now| {
        now.name == before.name
            && now.picture == before.picture
            && now.name_since() == before.name_since()
            && now.picture_since() == before.picture_since()
    })
}

/// What a person is called: as they said themselves, or else as the server says.
pub(crate) fn of(room: &Room, user: &UserId, server: Option<&str>) -> Option<String> {
    heard_by(room.own_user_id(), user).or_else(|| server.map(ToOwned::to_owned))
}

pub(crate) fn heard_by(own: &UserId, user: &UserId) -> Option<String> {
    Some(said_by(own, user)?.name)
}

fn said_by(own: &UserId, user: &UserId) -> Option<Said> {
    let heard = HEARD.read().expect("not poisoned");
    let said = heard.get(own)?.get(user).cloned();
    said.filter(|said| !is_to_come(said.at))
}

/// What a person looks like: as they said themselves, or else as the server says.
pub(crate) fn picture_of(own: &UserId, user: &UserId, server: Option<String>) -> Option<String> {
    match said_by(own, user).and_then(|said| said.picture) {
        Some(picture) => picture.address(),
        None => server,
    }
}

/// The pictures of groups that somebody in them signed: group, address and hash.
type OfGroups = BTreeSet<(OwnedRoomId, String, String)>;
/// For each account.
static OF_GROUPS: LazyLock<RwLock<HashMap<OwnedUserId, OfGroups>>> =
    LazyLock::new(Default::default);

pub(crate) fn lies_there(own: &UserId, room: &RoomId, picture: &Picture) {
    let place = (room.to_owned(), picture.url.clone(), picture.hash.clone());
    let mut all = OF_GROUPS.write().expect("not poisoned");
    all.entry(own.to_owned()).or_default().insert(place);
}

/// Whether these bytes are the picture of this person, or of a group, that somebody said lies there. If nobody
/// said anything about it, there's nothing to compare. For a person only their own word counts, and for a group only
/// what was said in it: anybody else could say something wrong about that address, and nobody would see the
/// face any more.
pub(crate) fn is_that_picture(own: &UserId, of: Option<&str>, url: &str, bytes: &[u8]) -> bool {
    let (heard, groups) = (
        HEARD.read().expect("not poisoned"),
        OF_GROUPS.read().expect("not poisoned"),
    );
    let person = of.and_then(|of| <&UserId>::try_from(of).ok());
    let room = of.and_then(|of| <&RoomId>::try_from(of).ok());
    let of_person = heard.get(own).zip(person);
    let of_person = of_person.and_then(|(names, person)| names.get(person)?.picture.as_ref());
    let of_person = of_person.map(|picture| (&picture.url, &picture.hash));
    let of_groups = groups.get(own).filter(|_| person.is_none());
    let of_groups = of_groups.into_iter().flatten();
    let of_groups = of_groups.filter(|(of, ..)| room.is_none_or(|room| of == room));
    let of_groups = of_groups.map(|(_, url, hash)| (url, hash));
    let mut said = of_person
        .into_iter()
        .chain(of_groups)
        .filter(|(place, _)| *place == url)
        .peekable();
    said.peek().is_none() || {
        let hash = hash_of(bytes);
        said.any(|(_, known)| *known == hash)
    }
}

/// When the interface last heard that somebody has a new name.
#[derive(Default)]
pub(crate) struct Renamed {
    is_coming: AtomicBool,
    /// When, and how long it took.
    last: std::sync::Mutex<Option<(Instant, Duration)>>,
    /// Whoever makes the list. The next one begins after it.
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl Engine {
    /// The interface shows it at once: in the list of chats, and to whoever looks at one.
    ///
    /// A new device hears of everybody one after the other, and the list of all chats can take seconds.
    /// So nobody waits for it, and it comes once for all who have a name since the last one.
    pub(crate) fn somebody_has_a_name(&self, active: &Arc<Active>) {
        const PAUSE: Duration = Duration::from_secs(3);
        // One contact can say another name every few seconds, all day, and with hundreds of chats each look takes
        // seconds on a phone.
        const LONGEST_PAUSE: Duration = Duration::from_secs(120);
        if active.renamed.is_coming.swap(true, Ordering::SeqCst) {
            return;
        }
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        let turn = active.renamed.turn.clone();
        active.spawn(async move {
            let _turn = turn.lock().await;
            let last = weak
                .upgrade()
                .and_then(|active| *active.renamed.last.lock().expect("not poisoned"));
            if let Some((last, took)) = last {
                let pause = (took * 20).clamp(PAUSE, LONGEST_PAUSE);
                tokio::time::sleep(pause.saturating_sub(last.elapsed())).await;
            }
            let Some(active) = weak.upgrade() else { return };
            active.renamed.is_coming.store(false, Ordering::SeqCst);
            engine.emit("trust.identities", json!({ "people": [] }));
            let began = Instant::now();
            match crate::rooms::room_list(&active).await {
                Ok(list) => engine.emit("rooms.list", list),
                Err(error) => tracing::warn!("The list of chats has the old names: {error}"),
            }
            *active.renamed.last.lock().expect("not poisoned") =
                Some((Instant::now(), began.elapsed()));
        });
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{RoomId, UserId, room_id, user_id};

    use super::{HEARD, Names, Picture, Said, hear, is_that_picture, lies_there};

    fn said(name: &str, at: u64) -> Said {
        Said {
            name: name.to_owned(),
            at,
            picture: None,
            name_at: None,
            picture_at: None,
        }
    }

    /// Whoever has somebody's device could say a name that nobody ever gets rid of.
    #[test]
    fn a_name_from_days_to_come_doesnt_stay() {
        let (ann, now) = (user_id!("@ann:x"), 100_000_000);
        let mut names = Names::new();
        let wrong = Said {
            name_at: Some(u64::MAX),
            picture_at: Some(u64::MAX),
            picture: Some(Picture::none()),
            ..said("Eve", 1000)
        };
        assert!(hear(&mut names, ann, wrong, now));
        let face = Picture::of("mxc://x/face", b"a face");
        let right = Said {
            picture: Some(face.clone()),
            ..said("Anna", 3000)
        };
        assert!(hear(&mut names, ann, right, now));
        assert_eq!(names[ann].name, "Anna");
        assert_eq!(names[ann].picture, Some(face));
        assert!(!hear(&mut names, ann, said("Eve", u64::MAX), now));
        // One that was believed with a wrong clock.
        names.insert(ann.to_owned(), said("Eve", u64::MAX));
        assert!(hear(&mut names, ann, said("Anna", 3000), now));
    }

    /// The phone has a new name, and the laptop, which hasn't heard of it, a new picture.
    #[test]
    fn a_new_picture_does_not_bring_the_old_name_back() {
        let (ann, now) = (user_id!("@ann:x"), 100_000_000);
        let face = Picture::of("mxc://x/face", b"a face");
        let phone = said("Anna", 2000);
        let laptop = Said {
            picture: Some(face.clone()),
            name_at: Some(1000),
            ..said("Ann", 3000)
        };
        for order in [[&phone, &laptop], [&laptop, &phone]] {
            let mut names = Names::new();
            assert!(hear(&mut names, ann, said("Ann", 1000), now));
            for one in order {
                assert!(hear(&mut names, ann, one.clone(), now));
            }
            assert_eq!(names[ann].name, "Anna");
            assert_eq!(names[ann].picture, Some(face.clone()));
        }
        // Nor does a new name bring the old picture back.
        let mut names = Names::new();
        let with = |name, at, picture, picture_at| Said {
            picture: Some(picture),
            picture_at,
            ..said(name, at)
        };
        assert!(hear(
            &mut names,
            ann,
            with("Ann", 1000, Picture::none(), None),
            now
        ));
        assert!(hear(
            &mut names,
            ann,
            with("Ann", 3000, face.clone(), None),
            now
        ));
        let older = with("Anna", 4000, Picture::none(), Some(1000));
        assert!(hear(&mut names, ann, older, now));
        assert_eq!(names[ann].name, "Anna");
        assert_eq!(names[ann].picture, Some(face));
    }

    #[test]
    fn the_newest_name_that_somebody_said_counts() {
        let (ann, now) = (user_id!("@ann:x"), 100_000_000);
        let mut names = Names::new();
        assert!(hear(&mut names, ann, said(" Ann ", 1000), now));
        assert!(!hear(&mut names, ann, said("Ann", 2000), now));
        // An older message comes later, or once more.
        for (name, at) in [("Annabel", 500), ("An", 2000)] {
            assert!(!hear(&mut names, ann, said(name, at), now));
        }
        assert!(hear(&mut names, ann, said("Anna", 3000), now));
        // One from tomorrow would stay for ever.
        assert!(!hear(&mut names, ann, said("Nobody", now + 3_600_000), now));
        assert!(!hear(&mut names, ann, said("  ", 4000), now));
        assert_eq!(names[ann].name, "Anna");
        assert!(hear(&mut names, ann, said(&"x".repeat(1000), 5000), now));
        assert_eq!(names[ann].name.len(), 100);
    }

    #[test]
    fn a_new_name_that_the_server_doesnt_know_is_told_of() {
        let line = |before: Option<&str>, there: Option<&str>| {
            let change = super::Change {
                before: before.map(ToOwned::to_owned),
                now: "Dave Jones".to_owned(),
                at: 9,
            };
            change.as_a_line(user_id!("@mallory:x").to_owned(), there)
        };
        let before = |line: Option<super::NewName>| line.map(|line| line.before_name);
        let some = |name: &str| Some(Some(name.to_owned()));
        assert_eq!(
            before(line(Some("Mallory"), Some("Mallory"))),
            some("Mallory")
        );
        // The first one that they ever said. The one before is the server's word, which could be a whole sentence.
        assert_eq!(before(line(None, Some("Mal"))), Some(None));
        // Nobody knew them by another one.
        assert_eq!(before(line(None, None)), None);
        // The server has a line for it.
        assert_eq!(before(line(Some("Mallory"), Some(" Dave Jones"))), None);
    }

    /// Whoever says two names of the same moment has the same one with everybody.
    #[test]
    fn which_name_was_heard_first_makes_no_difference() {
        let (mia, now) = (user_id!("@mia:x"), 100_000_000);
        let with = |name: &str, bytes: &[u8]| Said {
            picture: Some(Picture::of("mxc://x/face", bytes)),
            ..said(name, 1000)
        };
        let all = [with("Ben", b"one"), with("Cleo", b"two")];
        let heard = [[0, 1], [1, 0]].map(|order| {
            let mut names = Names::new();
            for one in order {
                hear(&mut names, mia, all[one].clone(), now);
            }
            names.remove(mia).unwrap()
        });
        assert_eq!(heard[0].name, "Cleo");
        assert_eq!(heard[0].name, heard[1].name);
        assert_eq!(heard[0].picture, heard[1].picture);
    }

    #[test]
    fn only_the_picture_that_was_said_is_shown() {
        let own = user_id!("@own:pictures");
        let face = Picture::of("mxc://x/group", b"a group");
        let [crew, other] = [room_id!("!crew:x"), room_id!("!other:x")];
        let of = |room: &RoomId, url, bytes| is_that_picture(own, Some(room.as_str()), url, bytes);
        let is_that_picture = |own, url: &str, bytes| is_that_picture(own, None, url, bytes);
        assert!(is_that_picture(own, &face.url, b"anything"));
        lies_there(own, crew, &face);
        assert!(!of(crew, &face.url, b"another one"));
        // Somebody in another group said something wrong about it there.
        assert!(of(other, &face.url, b"another one"));
        assert!(is_that_picture(own, &face.url, b"a group"));
        assert!(!is_that_picture(own, &face.url, b"another one"));
        assert!(is_that_picture(own, "mxc://x/else", b"another one"));
    }

    /// Eve says that her picture lies where Bob's does, and is another one.
    #[test]
    fn nobody_hides_the_picture_of_somebody_else() {
        let own = user_id!("@own:faces");
        let (bob, eve) = (user_id!("@bob:x"), user_id!("@eve:x"));
        let mut names = Names::new();
        let picture = Some(Picture::of("mxc://x/bob", b"something else"));
        let mut word = said("Eve", 1000);
        word.picture = picture;
        assert!(hear(&mut names, eve, word, 100_000_000));
        HEARD.write().unwrap().insert(own.to_owned(), names);
        let is_bobs =
            |person: &UserId| is_that_picture(own, Some(person.as_str()), "mxc://x/bob", b"Bob");
        assert!(is_bobs(bob));
        assert!(!is_bobs(eve));
    }

    #[test]
    fn a_new_picture_is_news() {
        let (ann, now) = (user_id!("@ann:x"), 100_000_000);
        let mut names = Names::new();
        let with = |picture, at| Said {
            picture: Some(picture),
            ..said("Ann", at)
        };
        let face = Picture::of("mxc://x/face", b"a face");
        assert!(hear(&mut names, ann, said("Ann", 1000), now));
        assert!(hear(&mut names, ann, with(face.clone(), 2000), now));
        assert!(!hear(&mut names, ann, with(face, 3000), now));
        assert!(hear(&mut names, ann, with(Picture::none(), 4000), now));
        assert_eq!(names[ann].picture.clone().unwrap().address(), None);
    }

    mod order {
        use crate::dice::Dice;
        use matrix_sdk::ruma::user_id;

        use super::super::{Names, Picture, Said, hear};

        /// Two devices of theirs say names and pictures with the time of each, or as an older app with one time for both.
        #[test]
        fn what_somebody_is_called_hangs_on_no_order() {
            const NOW: u64 = 1_000;
            let mut dice = Dice(0x51ce_0061);
            let ann = user_id!("@ann:x");
            let pictures = [
                Picture::none(),
                Picture::of("mxc://x/one", b"one"),
                Picture::of("mxc://x/two", b"two"),
            ];
            for case in 0..5_000 {
                let some = 2 + dice.roll(5);
                let all: Vec<_> = (0..some)
                    .map(|_| {
                        let name = dice.one_of(&["Ann", "Anna", "Annabel"]).to_owned();
                        let picture = (dice.roll(3) > 0).then(|| dice.one_of(&pictures));
                        // Also later than the word itself, which counts for nothing.
                        let mut since = || (dice.roll(3) > 0).then(|| 1 + dice.roll(7));
                        let (name_at, picture_at) = (since(), since());
                        Said {
                            name,
                            at: 1 + dice.roll(5),
                            picture,
                            name_at,
                            picture_at,
                        }
                    })
                    .collect();
                let mut hears = || {
                    let mut names = Names::new();
                    for said in dice.shuffled(&all) {
                        hear(&mut names, ann, said, NOW);
                    }
                    names.remove(ann)
                };
                let first = hears();
                assert!(first.is_some());
                assert_eq!(first, hears(), "{case}: {all:?}");
            }
        }
    }
}
