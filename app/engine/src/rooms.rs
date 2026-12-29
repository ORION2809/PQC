//! The chat list, making and changing chats, and people.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use matrix_sdk::{
    Client, Room, RoomDisplayName, RoomMemberships, RoomState,
    notification_settings::RoomNotificationMode,
    room::RoomMember,
    ruma::{
        Int, OwnedRoomId, OwnedUserId, UserId,
        api::client::{
            membership::joined_rooms,
            room::create_room::v3::{Request as CreateRoom, RoomPreset},
            state::get_state_event_for_key,
        },
        api::error::ErrorKind,
        assign,
        events::{
            StateEventType,
            ignored_user_list::IgnoredUserListEventContent,
            room::{member::MembershipState, power_levels::UserPowerLevel},
            tag::{TagInfo, TagName},
        },
        serde::Raw,
    },
};
use matrix_sdk_base::{
    RoomInfoNotableUpdateReasons, RoomStateFilter, latest_event::LatestEventValue as BaseLatest,
};
use matrix_sdk_ui::timeline::{
    LatestEventValue, LatestEventValueLocalState, RoomExt, TimelineDetails,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Active, Engine, Error, Result, done, ended, parse,
    timeline::{self, Reader},
    trust::Keys,
};

const ARCHIVED: &str = "u.nacre.archived";
/// How long messages are kept, in seconds. Everyone in the chat sees it.
pub(crate) const DISAPPEARING: &str = "io.github.orion2809.disappearing";
pub(crate) const CALL_MEMBER: &str = "org.matrix.msc3401.call.member";

#[derive(Deserialize)]
struct RoomArg {
    room: OwnedRoomId,
}

#[derive(Deserialize)]
struct UserArg {
    user: OwnedUserId,
}

#[derive(Deserialize)]
struct RoomUser {
    room: OwnedRoomId,
    user: OwnedUserId,
}

#[derive(Deserialize)]
struct CreateGroup {
    name: String,
    #[serde(default)]
    topic: Option<String>,
    people: Vec<OwnedUserId>,
}

#[derive(Deserialize)]
struct Change {
    room: OwnedRoomId,
    name: Option<String>,
    topic: Option<String>,
    picture: Option<String>,
    mime: Option<String>,
    disappearing: Option<u64>,
}

#[derive(Deserialize)]
struct Flag {
    room: OwnedRoomId,
    on: bool,
}

#[derive(Deserialize)]
struct Role {
    room: OwnedRoomId,
    user: OwnedUserId,
    admin: bool,
}

#[derive(Deserialize)]
struct Query {
    query: String,
}

impl Engine {
    pub(crate) async fn rooms_command(&self, command: &str, args: Value) -> Result<Option<Value>> {
        let active = self.active().await?;
        let client = &active.client;
        Ok(match command {
            "rooms.list" => Some(room_list(&active).await?),
            "rooms.info" => {
                let RoomArg { room } = parse(args)?;
                Some(info(&self.room(&active, &room)?).await?)
            }
            "rooms.start_chat" => {
                let UserArg { user } = parse(args)?;
                if Some(&*user) == client.user_id() {
                    return Err(Error::new("yourself", "That’s your own address."));
                }
                let mut existing = None;
                for room in client.get_dm_rooms(&user) {
                    // The server keeps the list of who a chat is with, so look
                    // at who is really in it.
                    if room.state() == RoomState::Joined
                        && room.encryption_state().is_encrypted()
                        && is_for_two(&room).await
                        && !has_left(&room, &user).await
                    {
                        existing = Some(room);
                        break;
                    }
                }
                let room = match existing {
                    Some(room) => room,
                    None => {
                        self.must_be_reachable(&active, &user).await?;
                        create(client, None, None, vec![user]).await?
                    }
                };
                Some(json!({ "room": room.room_id() }))
            }
            "rooms.start_group" => {
                let CreateGroup {
                    name,
                    topic,
                    people,
                } = parse(args)?;
                let name = name.trim().to_owned();
                if name.is_empty() {
                    return Err(Error::bad_request("Give the group a name."));
                }
                for person in &people {
                    self.must_be_reachable(&active, person).await?;
                }
                let room = create(client, Some(name), topic, people).await?;
                Some(json!({ "room": room.room_id() }))
            }
            "rooms.accept" => {
                let RoomArg { room } = parse(args)?;
                let room = self.room(&active, &room)?;
                let details = room.invite_details().await.ok();
                // Asked before joining: only the invitation says so until the account data is there.
                let direct = room.is_direct().await.unwrap_or(false);
                // First, because joining can work without an answer coming back. Then the chat is
                // there, and nothing would say any more that it's one for two.
                if direct && let Some(inviter) = details.and_then(|details| details.inviter) {
                    let inviter = inviter.user_id().to_owned();
                    client
                        .account()
                        .mark_as_dm(room.room_id(), &[inviter])
                        .await?;
                }
                // Someone who taps twice, or taps again after a lost answer, is in already.
                if room.state() != RoomState::Joined {
                    room.join().await?;
                }
                done()
            }
            "rooms.leave" => {
                let RoomArg { room } = parse(args)?;
                let open = active.timelines.lock().await.remove(room.as_str());
                drop(open);
                let room = self.room(&active, &room)?;
                if room.state() != RoomState::Left {
                    room.leave().await?;
                }
                room.forget().await?;
                self.emit("rooms.list", room_list(&active).await?);
                done()
            }
            "rooms.change" => {
                let Change {
                    room,
                    name,
                    topic,
                    picture,
                    mime,
                    disappearing,
                } = parse(args)?;
                let room = self.room(&active, &room)?;
                if let Some(name) = name {
                    room.set_name(name.trim().to_owned()).await?;
                }
                if let Some(topic) = topic {
                    room.set_room_topic(topic.trim()).await?;
                }
                if let Some(picture) = picture {
                    use base64::{Engine as _, engine::general_purpose::STANDARD};
                    if picture.is_empty() {
                        room.remove_avatar().await?;
                    } else {
                        let mime = mime.as_deref().unwrap_or("image/jpeg").parse();
                        let mime = mime.map_err(|_| Error::bad_request("Unknown picture type"))?;
                        let bytes = STANDARD
                            .decode(picture)
                            .map_err(|_| Error::bad_request("The picture is damaged"))?;
                        crate::error::soon(room.upload_avatar(&mime, bytes, None)).await?;
                    }
                }
                if let Some(seconds) = disappearing {
                    room.send_state_event_raw(DISAPPEARING, "", json!({ "seconds": seconds }))
                        .await?;
                }
                done()
            }
            "rooms.invite" => {
                let RoomUser { room, user } = parse(args)?;
                self.must_be_reachable(&active, &user).await?;
                self.room(&active, &room)?.invite_user_by_id(&user).await?;
                done()
            }
            "rooms.remove" => {
                let RoomUser { room, user } = parse(args)?;
                self.room(&active, &room)?.kick_user(&user, None).await?;
                done()
            }
            "rooms.set_role" => {
                let Role { room, user, admin } = parse(args)?;
                let level: Int = if admin { 100 } else { 0 }.into();
                self.room(&active, &room)?
                    .update_power_levels(vec![(&user, level)])
                    .await?;
                done()
            }
            "rooms.pin" => {
                let Flag { room, on } = parse(args)?;
                self.room(&active, &room)?
                    .set_is_favourite(on, None)
                    .await?;
                done()
            }
            "rooms.archive" => {
                let Flag { room, on } = parse(args)?;
                let room = self.room(&active, &room)?;
                if on {
                    room.set_tag(archived(), TagInfo::new()).await?;
                } else {
                    room.remove_tag(archived()).await?;
                }
                done()
            }
            "rooms.mute" => {
                let Flag { room, on } = parse(args)?;
                let settings = client.notification_settings().await;
                let known = self.room(&active, &room)?;
                if on {
                    settings
                        .set_room_notification_mode(&room, RoomNotificationMode::Mute)
                        .await?;
                    known.update_cached_user_defined_notification_mode(RoomNotificationMode::Mute);
                } else {
                    settings.delete_user_defined_room_rules(&room).await?;
                    known.clear_user_defined_notification_mode();
                }
                self.emit("rooms.list", room_list(&active).await?);
                done()
            }
            "rooms.mark_unread" => {
                let Flag { room, on } = parse(args)?;
                self.room(&active, &room)?.set_unread_flag(on).await?;
                done()
            }
            "people.search" => {
                let Query { query } = parse(args)?;
                let query = query.trim();
                let mut people: Vec<Value> = Vec::new();
                if let Ok(user) = UserId::parse(query) {
                    // A full address also finds people the directory hides.
                    match client.account().fetch_user_profile_of(&user).await {
                        Ok(profile) => {
                            let name = profile.get("displayname").cloned();
                            let avatar = profile.get("avatar_url").cloned();
                            people.push(json!({ "user_id": user, "name": name, "avatar": avatar }));
                        }
                        // The server keeps names to people who share a chat. Whether there's
                        // someone at that address shows when a chat with them starts.
                        Err(error) => match Error::from(error) {
                            error if error.code == "forbidden" => {
                                people.push(json!({ "user_id": user }));
                            }
                            // Without an answer nobody can say that there's no such person.
                            error if error.code == "offline" => return Err(error),
                            _ => (),
                        },
                    }
                } else if !query.is_empty() {
                    for user in client.search_users(query, 20).await?.results {
                        if Some(&*user.user_id) != client.user_id() {
                            people.push(json!({
                                "user_id": user.user_id,
                                "name": user.display_name,
                                "avatar": user.avatar_url,
                            }));
                        }
                    }
                }
                Some(json!({ "people": people }))
            }
            "people.block" => {
                #[derive(Deserialize)]
                struct Block {
                    user: OwnedUserId,
                    on: bool,
                }
                let Block { user, on } = parse(args)?;
                if on {
                    client.account().ignore_user(&user).await?;
                } else {
                    client.account().unignore_user(&user).await?;
                }
                done()
            }
            "people.blocked" => {
                let list = client
                    .account()
                    .account_data::<IgnoredUserListEventContent>()
                    .await?;
                let list = list.and_then(|list| list.deserialize().ok());
                let people = list.map(|list| list.ignored_users.into_keys().collect::<Vec<_>>());
                Some(json!({ "people": people.unwrap_or_default() }))
            }
            _ => None,
        })
    }

    pub(crate) fn room(&self, active: &Active, room: &OwnedRoomId) -> Result<Room> {
        active
            .client
            .get_room(room)
            .ok_or_else(|| Error::not_found("chat"))
    }

    /// Someone can only be written to when they have a device that takes part
    /// in the post-quantum encryption and that they have approved.
    async fn must_be_reachable(&self, active: &Active, user: &UserId) -> Result<()> {
        let encryption = active.client.encryption();
        if encryption.request_user_identity(user).await?.is_none() {
            return Err(Error::new(
                "not_protected",
                format!("{user} doesn’t have an account that can receive protected messages."),
            ));
        }
        if let Some(keys) = Keys::of(&active.client, user).await?
            && keys.stop_sending()
        {
            return Err(keys.error(user.as_str()));
        }
        let devices = encryption.get_user_devices(user).await?;
        if !devices
            .devices()
            .any(|device| device.is_cross_signed_by_owner())
        {
            return Err(Error::new(
                "not_protected",
                format!("{user} has no approved device yet, so nothing can be encrypted for them."),
            ));
        }
        Ok(())
    }

    /// Keeps which chats are muted the same as in the account's rules. The library writes it down
    /// with a chat only when something else in that chat changes, so after a start a chat that was
    /// muted last, or on another device, made a sound again.
    fn watch_muted(&self, active: &Arc<Active>) {
        let weak = Arc::downgrade(active);
        active.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            let Some(active) = weak.upgrade() else { return };
            let settings = active.client.notification_settings().await;
            drop(active);
            let mut changes = settings.subscribe_to_changes();
            loop {
                let Some(active) = weak.upgrade() else { return };
                for room in active.client.joined_rooms() {
                    let id = room.room_id();
                    match settings.get_user_defined_room_notification_mode(id).await {
                        Some(mode) => room.update_cached_user_defined_notification_mode(mode),
                        None => room.clear_user_defined_notification_mode(),
                    }
                }
                drop(active);
                if let Err(RecvError::Closed) = changes.recv().await {
                    return;
                }
            }
        });
    }

    /// Looks for chats that the user deleted on another device, whenever the connection starts anew
    /// and whenever someone, this user too, came or went.
    fn watch_deleted(&self, active: &Arc<Active>) {
        let engine = self.clone();
        let mut changes = active.client.room_info_notable_update_receiver();
        let mut state = active.sync.state();
        let weak = Arc::downgrade(active);
        active.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                tokio::select! {
                    change = changes.recv() => match change {
                        Ok(change) if !change.reasons.contains(RoomInfoNotableUpdateReasons::MEMBERSHIP) => continue,
                        Err(RecvError::Closed) => return,
                        _ => (),
                    },
                    now = state.next() => match now {
                        Some(matrix_sdk_ui::sync_service::State::Running) => (),
                        Some(_) => continue,
                        None => return,
                    },
                }
                // An answer that left the server before the chat was deleted can come as late as
                // answers do, and brings the chat back.
                for pause in [3, 32] {
                    tokio::time::sleep(Duration::from_secs(pause)).await;
                    let Some(active) = weak.upgrade() else { return };
                    engine.look_for_deleted(&active).await;
                }
            }
        });
    }

    pub(crate) async fn look_for_deleted(&self, active: &Active) {
        match drop_deleted(active).await {
            Ok(true) => match room_list(active).await {
                Ok(list) => self.emit("rooms.list", list),
                Err(error) => tracing::warn!("Couldn't list the chats: {error}"),
            },
            Ok(false) => (),
            Err(error) => tracing::debug!("Couldn't look for deleted chats: {error}"),
        }
    }

    pub(crate) fn watch_rooms(&self, active: &Arc<Active>) {
        self.watch_muted(active);
        self.watch_deleted(active);
        let engine = self.clone();
        let mut changes = active.client.room_info_notable_update_receiver();
        let mut sending = active.client.send_queue().subscribe();
        let mut blocking = active.client.subscribe_to_ignore_user_list_changes();
        let weak = Arc::downgrade(active);
        active.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                // Lagging behind is fine: the whole list is sent anyway.
                tokio::select! {
                    change = changes.recv() => if matches!(change, Err(RecvError::Closed)) { return },
                    change = sending.recv() => if matches!(change, Err(RecvError::Closed)) { return },
                    change = blocking.next() => if change.is_none() { return },
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
                changes = changes.resubscribe();
                sending = sending.resubscribe();
                let Some(active) = weak.upgrade() else { return };
                match room_list(&active).await {
                    Ok(list) => engine.emit("rooms.list", list),
                    Err(error) => tracing::warn!("Couldn't list the chats: {error}"),
                }
            }
        });
    }
}

fn archived() -> TagName {
    TagName::from(ARCHIVED)
}

/// Every chat is encrypted from its first event, closed to guests, and hides
/// what was said before someone joined.
/// Make a chat for two, or a group when it has a name. The server can make it although its answer
/// gets lost on the way. Then it's there a moment later, and whoever heard “can't be reached” would
/// make a second one.
async fn create(
    client: &Client,
    name: Option<String>,
    topic: Option<String>,
    people: Vec<OwnedUserId>,
) -> Result<Room> {
    let before: BTreeSet<_> = client
        .rooms()
        .iter()
        .map(|room| room.room_id().to_owned())
        .collect();
    let request = new_room(name.clone(), topic, people.clone(), name.is_none());
    let error = match client.create_room(request).await {
        Ok(room) => return Ok(room),
        Err(error) => Error::from(error),
    };
    if error.code != "offline" {
        return Err(error);
    }
    let ours = |room: &Room| {
        !before.contains(room.room_id())
            && room
                .creators()
                .is_some_and(|all| all.iter().any(|one| one == room.own_user_id()))
            && room.name().filter(|name| !name.is_empty()) == name
    };
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let Some(room) = client.joined_rooms().into_iter().find(ours) else {
            continue;
        };
        if name.is_none() {
            client.account().mark_as_dm(room.room_id(), &people).await?;
        }
        return Ok(room);
    }
    Err(error)
}

fn new_room(
    name: Option<String>,
    topic: Option<String>,
    invite: Vec<OwnedUserId>,
    is_direct: bool,
) -> CreateRoom {
    let state = |kind: &str, content: Value| {
        Raw::new(&json!({ "type": kind, "state_key": "", "content": content }))
            .expect("valid JSON")
            .cast_unchecked()
    };
    assign!(CreateRoom::new(), {
        name,
        topic: topic.filter(|topic| !topic.trim().is_empty()),
        invite,
        is_direct,
        preset: Some(if is_direct { RoomPreset::TrustedPrivateChat } else { RoomPreset::PrivateChat }),
        initial_state: vec![
            state("m.room.encryption", json!({
                "algorithm": "m.megolm.v1.aes-sha2",
                // A new sender key at least once a day and every 100 messages.
                "rotation_period_ms": 86_400_000,
                "rotation_period_msgs": 100,
            })),
            // People see what is written from their invitation on. With "joined",
            // the first message of a new chat would never reach the other person.
            state("m.room.history_visibility", json!({ "history_visibility": "invited" })),
            state("m.room.guest_access", json!({ "guest_access": "forbidden" })),
        ],
        power_level_content_override: Some(
            Raw::new(&json!({ "events": {
                CALL_MEMBER: 0,
                DISAPPEARING: if is_direct { 0 } else { 50 },
                "m.room.encryption": 100,
                "m.room.history_visibility": 100,
            } })).expect("valid JSON").cast_unchecked(),
        ),
    })
}

async fn room_list(active: &Active) -> Result<Value> {
    let mut rooms = active.client.rooms();
    rooms.retain(|room| !room.is_space());
    let shown = join_all(rooms.iter().map(async |room| {
        matches!(room.state(), RoomState::Joined | RoomState::Invited) || is_over(room).await
    }));
    let mut shown = shown.await.into_iter();
    rooms.retain(|_| shown.next().unwrap_or(false));
    let mut rooms = join_all(rooms.iter().map(summary)).await;
    rooms.retain(|room| !room.is_null());
    rooms.sort_by_key(|room| std::cmp::Reverse(room["at"].as_u64().unwrap_or(0)));
    Ok(json!({ "rooms": rooms }))
}

/// Chats that the user deleted on another device go from this one too, with all that was said in
/// them. The server mentions it only to devices that were listening when it happened. Says whether
/// there was one.
async fn drop_deleted(active: &Active) -> Result<bool> {
    let client = &active.client;
    // Looked up first, so that a chat that's joined meanwhile isn't taken for a deleted one.
    let here = client
        .rooms_filtered(RoomStateFilter::JOINED | RoomStateFilter::LEFT | RoomStateFilter::BANNED);
    let there = client.send(joined_rooms::v3::Request::new()).await?;
    let mut found = false;
    let mut may_have_forgotten = None;
    for room in here {
        if there.joined_rooms.iter().any(|one| one == room.room_id()) {
            continue;
        }
        if !left_by_choice(&room).await {
            // To whoever was taken out by someone else the server still answers. Then the chat stays
            // to be read, until they delete it, on whichever device. It answers nothing about a chat
            // that this user made it forget.
            let ask = get_state_event_for_key::v3::Request::new(
                room.room_id().to_owned(),
                StateEventType::RoomMember,
                room.own_user_id().to_string(),
            );
            let answer = client.send(ask).await;
            if !answer.is_err_and(|error| {
                matches!(error.client_api_error_kind(), Some(ErrorKind::Forbidden))
            }) {
                continue;
            }
            // Nor about one that began after the copy that the server was put back from. What was
            // said there is on the devices alone.
            if may_have_forgotten.is_none() {
                may_have_forgotten = Some(crate::account::may_have_forgotten(client).await);
            }
            if may_have_forgotten == Some(true) {
                continue;
            }
        }
        active
            .timelines
            .lock()
            .await
            .remove(room.room_id().as_str());
        // One that can't be cleared now doesn't keep the others here. Its turn comes again.
        let cleared = match room.state() {
            RoomState::Joined => room.forget_here().await,
            // Perhaps the app was closed before the server heard the second half.
            _ => match room.forget().await {
                Err(error) if error.client_api_error_kind().is_some() => room.forget_here().await,
                other => other,
            },
        };
        if let Err(error) = cleared {
            tracing::warn!("Couldn't clear a deleted chat: {error}");
        }
        found = true;
    }
    Ok(found)
}

async fn left_by_choice(room: &Room) -> bool {
    if room.state() != RoomState::Left {
        return false;
    }
    let me = room.get_member_no_sync(room.own_user_id()).await;
    me.ok().flatten().is_some_and(|me| {
        *me.membership() == MembershipState::Leave && me.event().sender() == room.own_user_id()
    })
}

/// Whether someone else took this user out of a chat. What was said until then is on this device,
/// perhaps nowhere else, so the chat stays to be read until the user deletes it.
pub(crate) async fn is_over(room: &Room) -> bool {
    if !matches!(room.state(), RoomState::Left | RoomState::Banned) {
        return false;
    }
    let last = std::ops::Deref::deref(room).latest_event();
    if matches!(last, BaseLatest::None | BaseLatest::RemoteInvite { .. }) {
        // An invitation that was taken back. There's nothing to read.
        return false;
    }
    let me = room.get_member_no_sync(room.own_user_id()).await;
    let me = me.ok().flatten();
    me.is_none_or(|me| me.event().sender() != room.own_user_id())
}

async fn summary(room: &Room) -> Value {
    let invited = room.state() == RoomState::Invited;
    let over = !invited && room.state() != RoomState::Joined;
    let (preview, at) = preview(room).await;
    let tags = room.tags().await.ok().flatten().unwrap_or_default();
    let is_dm = room.is_direct().await.unwrap_or(false) && is_for_two(room).await;
    let contact = is_dm.then(|| contact(room)).flatten();
    let inviter = if invited {
        room.invite_details().await.ok().map(|details| {
            json!({
                "user_id": details.inviter.as_ref().map(|inviter| inviter.user_id()),
                "name": details.inviter.as_ref().map(|inviter| inviter.name()),
            })
        })
    } else {
        None
    };
    let muted = room.cached_user_defined_notification_mode() == Some(RoomNotificationMode::Mute);

    json!({
        "id": room.room_id(),
        "name": name(room).await,
        "avatar": avatar(room, contact.as_deref()).await,
        "direct": is_dm,
        "contact": contact,
        "invited": invited,
        "over": over,
        "inviter": inviter,
        "encrypted": room.encryption_state().is_encrypted(),
        // The server takes no word any more on what was read in a chat that is over.
        "unread": if over { 0 } else { room.num_unread_messages() },
        "mentions": if over { 0 } else { room.num_unread_mentions() },
        "marked_unread": !over && room.is_marked_unread(),
        "pinned": tags.contains_key(&TagName::Favorite),
        "archived": tags.contains_key(&archived()),
        "muted": muted,
        "in_call": !over && crate::calls::goes_on(room).await,
        "people": room.active_members_count(),
        "preview": preview,
        "at": at.map(crate::disappearing::sane),
    })
}

pub(crate) async fn name(room: &Room) -> String {
    match room.display_name().await {
        // Everyone else has left. It keeps their name: that nobody is there is said in the chat.
        Ok(RoomDisplayName::EmptyWas(name)) => name,
        Ok(RoomDisplayName::Empty) => "Nobody here".to_owned(),
        Ok(name) => name.to_string(),
        Err(_) => room.room_id().to_string(),
    }
}

fn contact(room: &Room) -> Option<OwnedUserId> {
    room.direct_targets()
        .iter()
        .find_map(|target| target.as_user_id().map(ToOwned::to_owned))
}

/// Chats whose list of people didn't come in time, and when that was.
static LATE: std::sync::Mutex<BTreeMap<OwnedRoomId, Instant>> =
    std::sync::Mutex::new(BTreeMap::new());
/// For how long nobody waits for that list a second time.
const LATE_AGAIN: Duration = Duration::from_secs(30);

/// Who is in the chat or invited to it. The first look asks the server for the whole list. Without a
/// connection it's those who are known here, so that writing works and waits for the connection.
pub(crate) async fn members(room: &Room) -> Result<Vec<RoomMember>> {
    members_within(room, Duration::from_secs(10)).await
}

/// The same with less patience. The list is asked for all the same, for the next look.
pub(crate) async fn members_soon(room: &Room) -> Result<Vec<RoomMember>> {
    let late = |at: &Instant| at.elapsed() < LATE_AGAIN;
    let late = LATE
        .lock()
        .expect("not poisoned")
        .get(room.room_id())
        .is_some_and(late);
    let wait = if late {
        Duration::ZERO
    } else {
        Duration::from_secs(3)
    };
    members_within(room, wait).await
}

async fn members_within(room: &Room, wait: Duration) -> Result<Vec<RoomMember>> {
    if !room.are_members_synced() {
        let asking = tokio::spawn({
            let room = room.clone();
            async move { room.sync_members().await }
        });
        let answer = tokio::time::timeout(wait, asking).await;
        let mut late = LATE.lock().expect("not poisoned");
        match answer {
            Ok(Ok(Ok(()))) => drop(late.remove(room.room_id())),
            Ok(Ok(Err(error))) => {
                let error = Error::from(error);
                if error.code != "offline" {
                    return Err(error);
                }
            }
            Ok(Err(_)) => return Err(Error::new("internal", "Something went wrong. Try again.")),
            Err(_) if wait.is_zero() => (),
            Err(_) => drop(late.insert(room.room_id().to_owned(), Instant::now())),
        }
    }
    Ok(room.members_no_sync(RoomMemberships::ACTIVE).await?)
}

const FOR_TWO: &str = "nacre.for_two.";

/// Remember whom this chat is with, now that something is sent to it. Later
/// the server can't make a group of it, or put someone else in their place.
pub(crate) async fn remember_contact(room: &Room) -> Result<()> {
    if let Some(contact) = contact(room)
        && remembered(room).await.is_none()
    {
        let key = format!("{FOR_TWO}{}", room.room_id());
        room.client()
            .state_store()
            .set_custom_value(key.as_bytes(), contact.as_bytes().to_vec())
            .await?;
    }
    Ok(())
}

async fn remembered(room: &Room) -> Option<OwnedUserId> {
    let key = format!("{FOR_TWO}{}", room.room_id());
    let client = room.client();
    let saved = client.state_store().get_custom_value(key.as_bytes());
    let saved = saved.await.ok()??;
    UserId::parse(String::from_utf8(saved).ok()?).ok()
}

/// The other person of a chat for two.
pub(crate) async fn other_person(room: &Room) -> Option<OwnedUserId> {
    remembered(room).await.or_else(|| contact(room))
}

pub(crate) async fn has_left(room: &Room, user: &UserId) -> bool {
    let member = room.get_member_no_sync(user).await.ok().flatten();
    // Right after a chat is made, the list of who is in it may not be here yet.
    member.is_some_and(|member| {
        matches!(
            member.membership(),
            MembershipState::Leave | MembershipState::Ban
        )
    })
}

/// The people in a chat for two who don't belong there.
///
/// Which chats are for two, and with whom, comes from the server. It could add
/// someone, or put another chat under a contact's name. Such a chat is shown
/// as a group with everyone in it, and nothing is sent to it.
pub(crate) async fn intruders(room: &Room) -> Vec<OwnedUserId> {
    let Some(contact) = other_person(room).await else {
        return Vec::new();
    };
    let members = room.members_no_sync(RoomMemberships::ACTIVE).await;
    let members = members.unwrap_or_default();
    let others = members.iter().map(|member| member.user_id());
    others
        .filter(|user| *user != contact && *user != room.own_user_id())
        .map(ToOwned::to_owned)
        .collect()
}

async fn is_for_two(room: &Room) -> bool {
    intruders(room).await.is_empty()
}

async fn avatar(room: &Room, contact: Option<&UserId>) -> Option<String> {
    if let Some(avatar) = room.avatar_url() {
        return Some(avatar.to_string());
    }
    let member = room.get_member_no_sync(contact?).await.ok()??;
    member.avatar_url().map(ToString::to_string)
}

/// The newest message was deleted because its time was over.
async fn has_ended(room: &Room) -> bool {
    let BaseLatest::Remote(event) = std::ops::Deref::deref(room).latest_event() else {
        return false;
    };
    let Some(id) = event.event_id() else {
        return false;
    };
    let end = ended::end_of(&room.client(), id).await;
    end.is_some_and(|end| end <= crate::disappearing::now())
}

async fn preview(room: &Room) -> (Value, Option<u64>) {
    let recency = room.latest_event_timestamp().map(|at| at.get().into());
    let (unprotected, over) = match std::ops::Deref::deref(room).latest_event() {
        BaseLatest::Remote(event) => (
            event.encryption_info().is_none(),
            crate::disappearing::is_over(event.raw())
                || crate::disappearing::edits_what_is_over(room, event.raw()).await,
        ),
        _ => (false, false),
    };
    let reader = Reader::of(room);
    match RoomExt::latest_event(room).await {
        LatestEventValue::Remote {
            timestamp,
            sender,
            is_own,
            profile,
            content,
        } => {
            let content = timeline::content(&content, &reader);
            // Words that reached us without encryption are never shown.
            let over = over || content["kind"] == "deleted" && has_ended(room).await;
            let content = if reader.hides(&sender, &content) {
                json!({ "kind": "blocked" })
            } else if unprotected && content["kind"] == "message" {
                json!({ "kind": "unprotected" })
            } else if over {
                json!({ "kind": "disappeared" })
            } else {
                content
            };
            let name = match &profile {
                TimelineDetails::Ready(profile) => profile.display_name.clone(),
                _ => None,
            };
            let value =
                json!({ "own": is_own, "sender": sender, "name": name, "content": content });
            (value, Some(timestamp.get().into()))
        }
        LatestEventValue::Local {
            timestamp,
            content,
            state,
            ..
        } => {
            let state = match state {
                LatestEventValueLocalState::IsSending => "sending",
                LatestEventValueLocalState::HasBeenSent => "sent",
                LatestEventValueLocalState::CannotBeSent => "failed",
            };
            let content = timeline::content(&content, &reader);
            (
                json!({ "own": true, "state": state, "content": content }),
                Some(timestamp.get().into()),
            )
        }
        _ => (Value::Null, recency),
    }
}

async fn info(room: &Room) -> Result<Value> {
    let members = members(room).await?;
    let own = room.own_user_id();
    let me = members.iter().find(|member| member.user_id() == own);
    let can = |check: fn(&matrix_sdk::room::RoomMember) -> bool| me.is_some_and(check);
    let client = room.client();

    let people = join_all(members.iter().map(|member| {
        let client = client.clone();
        async move {
            let keys = Keys::of(&client, member.user_id()).await.ok().flatten();
            let identity = client
                .encryption()
                .get_user_identity(member.user_id())
                .await
                .ok()
                .flatten();
            json!({
                "user_id": member.user_id(),
                "name": member.name(),
                "avatar": member.avatar_url(),
                "admin": match member.normalized_power_level() {
                    UserPowerLevel::Infinite => true,
                    UserPowerLevel::Int(level) => level >= Int::from(50),
                    _ => false,
                },
                "invited": *member.membership() == MembershipState::Invite,
                "me": member.user_id() == own,
                "keys": keys.filter(|_| member.user_id() != own),
                "verified": identity.is_some_and(|identity| identity.is_verified())
                    && !keys.is_some_and(Keys::stop_sending),
            })
        }
    }))
    .await;

    Ok(json!({
        "id": room.room_id(),
        "name": name(room).await,
        "topic": room.topic(),
        "direct": room.is_direct().await.unwrap_or(false) && is_for_two(room).await,
        "encrypted": room.encryption_state().is_encrypted(),
        "disappearing": disappearing(room).await,
        "people": people,
        "can": {
            "rename": can(|me| me.can_send_state(StateEventType::RoomName)),
            "invite": can(|me| me.can_invite()),
            "remove": can(|me| me.can_kick()),
            "set_roles": can(|me| me.can_send_state(StateEventType::RoomPowerLevels)),
            "set_disappearing": can(|me| me.can_send_state(StateEventType::from(DISAPPEARING))),
        },
    }))
}

/// The time after which messages in this chat disappear, in seconds.
pub(crate) async fn disappearing(room: &Room) -> Option<u64> {
    let event = room
        .get_state_event(StateEventType::from(DISAPPEARING), "")
        .await
        .ok()??;
    let event: Value = match event {
        matrix_sdk_base::deserialized_responses::RawAnySyncOrStrippedState::Sync(raw) => {
            raw.deserialize_as_unchecked().ok()?
        }
        matrix_sdk_base::deserialized_responses::RawAnySyncOrStrippedState::Stripped(raw) => {
            raw.deserialize_as_unchecked().ok()?
        }
    };
    event["content"]["seconds"]
        .as_u64()
        .filter(|seconds| *seconds > 0)
        .map(|seconds| seconds.min(crate::disappearing::LONGEST))
}
