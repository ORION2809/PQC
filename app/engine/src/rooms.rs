//! The chat list, making and changing chats, and people.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{StreamExt as _, future::join_all};
use matrix_sdk::send_queue::RoomSendQueueUpdate;
use matrix_sdk::{
    Client, Room, RoomDisplayName, RoomMemberships, RoomState,
    notification_settings::RoomNotificationMode,
    room::RoomMember,
    ruma::{
        EventId, Int, OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UserId,
        api::client::{
            membership::{joined_members, joined_rooms},
            room::{
                create_room::v3::{Request as CreateRoom, RoomPreset},
                get_room_event, get_summary,
            },
            state::get_state_event_for_key,
        },
        api::error::ErrorKind,
        assign,
        events::{
            AnySyncStateEvent, StateEventType,
            room::{
                avatar::ImageInfo,
                member::{MembershipState, SyncRoomMemberEvent},
                power_levels::UserPowerLevel,
            },
            tag::{TagInfo, TagName},
        },
        serde::Raw,
    },
};
use matrix_sdk_base::{
    RoomInfoNotableUpdateReasons,
    deserialized_responses::{MemberEvent, RawAnySyncOrStrippedState},
    latest_event::LatestEventValue as BaseLatest,
};
use matrix_sdk_ui::sync_service::State;
use matrix_sdk_ui::timeline::{
    LatestEventValue, LatestEventValueLocalState, RoomExt, TimelineDetails,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Active, Engine, Error, Result,
    aside::{self, What},
    done, ended,
    error::soon,
    flips,
    let_in::{self, Look},
    long, looks,
    names::{self, Picture},
    parse,
    timeline::{self, Reader},
    timer,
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
struct Remove {
    room: OwnedRoomId,
    user: OwnedUserId,
    /// Only an invitation is taken back. Whoever accepted it meanwhile stays.
    #[serde(default)]
    invitation: bool,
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

/// Until then, the rule that mutes a chat and what the user's devices say may differ.
const RULE_FOLLOWS: Duration = Duration::from_secs(30);

/// The server decides by this rule what counts as being named, and what wakes a phone.
async fn mute_at_the_server(
    settings: &matrix_sdk::notification_settings::NotificationSettings,
    room: &Room,
    on: bool,
) -> Result<(), matrix_sdk::NotificationSettingsError> {
    let id = room.room_id();
    if on {
        let mute = RoomNotificationMode::Mute;
        settings.set_room_notification_mode(id, mute).await?;
        room.update_cached_user_defined_notification_mode(mute);
    } else {
        settings.delete_user_defined_room_rules(id).await?;
        room.clear_user_defined_notification_mode();
    }
    Ok(())
}

impl Engine {
    /// An invitation that isn't good any more goes from the list, instead of offering “Accept” again
    /// and again.
    fn take_away(&self, active: &Arc<Active>, room: Room) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            let Some(active) = account.upgrade() else {
                return;
            };
            // The server can say so of any chat. One with messages stays.
            if room.state() != RoomState::Invited || crate::gone::has_messages(&room).await {
                return;
            }
            if let Err(error) = active.drop_empty(&room).await {
                tracing::warn!("An invitation that is over stays: {error}");
            }
            if let Ok(list) = room_list(&active).await {
                engine.emit("rooms.list", list);
            }
        });
    }

    pub(crate) async fn rooms_command(&self, command: &str, args: Value) -> Result<Option<Value>> {
        let active = self.active().await?;
        let client = &active.client;
        Ok(match command {
            "rooms.list" => Some(room_list(&active).await?),
            "rooms.info" => {
                let RoomArg { room } = parse(args)?;
                let room = self.room(&active, &room)?;
                self.hear_the_timer(&active, &room);
                let info = info(&room).await?;
                if info["complete"] == false {
                    self.say_when_all_are_known(&active, &room);
                }
                Some(info)
            }
            "rooms.start_chat" => {
                let UserArg { user } = parse(args)?;
                if Some(&*user) == client.user_id() {
                    return Err(Error::new("yourself", "That’s your own address."));
                }
                must_not_be_blocked(client, &user).await?;
                // One in which they talk needs no server, and doesn't wait for another chat that is being begun.
                if let Some((room, true)) = chat_with(client, &user).await
                    && crate::gone::has_messages(&room).await
                {
                    self.out_of_the_archive(&active, &room).await?;
                    return Ok(Some(json!({ "room": room.room_id() })));
                }
                let mut last = active.starting.lock().await;
                let just_made = last.as_ref().filter(|(with, _, at)| {
                    *with == user && at.elapsed() < Duration::from_secs(20)
                });
                let mut existing = just_made
                    .and_then(|(_, room, _)| client.get_room(room))
                    .filter(|room| room.state() == RoomState::Joined);
                // They can have left it within those seconds.
                if let Some(room) = &existing
                    && has_left(room, &user).await
                {
                    existing = None;
                }
                if existing.is_none() {
                    existing = chat_with(client, &user).await.map(|(room, _)| room);
                }
                // Nobody has said anything there, and this person has asked back meanwhile.
                if let Some(ours) = existing.clone()
                    && !invitations_of(&active, &user).await.is_empty()
                    && !crate::gone::has_messages(&ours).await
                    && is_only_invited(&ours, &user).await
                    && let Some(theirs) = accept_from(&active, &user).await?
                {
                    take_back_own(&active, &theirs, &user).await;
                    existing = Some(theirs);
                }
                // Begun when the connection broke off, and nobody heard whether it was made.
                if existing.is_none() && begun(client).await?.contains(&user) {
                    existing = late_chat(client, &user).await?;
                }
                if existing.is_none() {
                    self.must_be_reachable(&active, &user).await?;
                    existing = accept_from(&active, &user).await?;
                }
                let room = match existing {
                    Some(room) => {
                        // Whoever begins it again looks for it in the list from now on.
                        self.out_of_the_archive(&active, &room).await?;
                        room
                    }
                    None => {
                        change_begun(client, |all| all.push(user.clone())).await;
                        let made = create(client, None, None, vec![user.clone()]).await;
                        // The server made it, and never heard that it's one for two.
                        let unmarked = made.as_ref().is_ok_and(|(_, marked)| !marked);
                        let mut made = made.map(|(room, _)| room);
                        // A busy server can take longer than anybody waits for its answer, and make it all the same.
                        if made.as_ref().is_err_and(Error::may_have_worked) {
                            let late = Box::pin(late_chat(client, &user));
                            let late = tokio::time::timeout(Duration::from_secs(12), late).await;
                            if let Ok(Ok(Some(room))) = late {
                                made = Ok(room);
                            }
                        }
                        // First, or nothing would say so if the app is closed in between.
                        let noted = match &made {
                            Ok(room) => is_with(room, &user).await,
                            Err(_) => Ok(()),
                        };
                        if unmarked || made.as_ref().is_err_and(Error::may_have_worked) {
                            let state = active.sync.state();
                            active.spawn(mark_begun_chats(client.clone(), move || state.get()));
                        } else {
                            change_begun(client, |all| all.retain(|one| *one != user)).await;
                        }
                        let made = made?;
                        noted?;
                        *last = Some((user, made.room_id().to_owned(), Instant::now()));
                        made
                    }
                };
                Some(json!({ "room": room.room_id() }))
            }
            "rooms.start_group" => {
                let CreateGroup {
                    name,
                    topic,
                    mut people,
                } = parse(args)?;
                people.retain(|one| Some(&**one) != client.user_id());
                let name = name.trim().to_owned();
                if timeline::says_nothing(&name) {
                    return Err(Error::bad_request("Give the group a name."));
                }
                let mut stand_in_the_way = Vec::new();
                for person in &people {
                    stand_in_the_way.extend(must_not_be_blocked(client, person).await.err());
                }
                // Each is a question to the server. One after the other, forty take half a minute on a phone.
                for some in people.chunks(8) {
                    let asked = some.iter().map(|person| async {
                        self.must_be_reachable(&active, person).await?;
                        self.must_be_clear(&active, person).await
                    });
                    for answer in join_all(asked).await {
                        match answer {
                            Err(error) if error.is_for_now() => {
                                return Err(error);
                            }
                            answer => stand_in_the_way.extend(answer.err()),
                        }
                    }
                }
                all_at_once(stand_in_the_way)?;
                let_in::begin(client, &name, &people).await?;
                self.not_twice(&active, &name, &people).await?;
                let (room, _) = create(client, Some(name.clone()), topic, people.clone())
                    .await
                    .map_err(|error| too_many_at_once(error, people.len()))?;
                is_a_group(&room).await?;
                let_in::let_in(&room, &people).await?;
                let_in::is_made(client, &name, &people).await?;
                let_in::call_it(&room, &name, true, &let_in::press(&room).await).await?;
                // The others wait for it before they write. If it fails, it's told again later.
                if let Err(error) = let_in::tell(&room).await {
                    tracing::warn!("Nobody knows yet who is in a new group: {error}");
                }
                Some(json!({ "room": room.room_id() }))
            }
            "rooms.accept" => {
                #[derive(Deserialize)]
                struct Accept {
                    room: OwnedRoomId,
                    /// Whom the person saw there. Nobody, if the device didn't know yet.
                    #[serde(default)]
                    from: Option<OwnedUserId>,
                    #[serde(default)]
                    seen: bool,
                }
                let Accept { room, from, seen } = parse(args)?;
                let room = self.room(&active, &room)?;
                // They could have archived it before they were taken out. And if only the answer gets lost, it's their
                // chat all the same.
                self.out_of_the_archive(&active, &room).await?;
                let is_for_two = room.is_direct().await.unwrap_or(false);
                let asker = from.clone().filter(|_| is_for_two);
                let accepted =
                    accept(client, &room, (seen || from.is_some()).then_some(from)).await;
                let user = match accepted {
                    Err(error) if error.code == "invitation_over" => {
                        // Two people invited each other at once, and the other one was faster.
                        let other = match &asker {
                            Some(user) => chat_with(client, user).await,
                            None => None,
                        };
                        self.take_away(&active, room);
                        if let Some((room, true)) = other {
                            return Ok(Some(json!({ "room": room.room_id() })));
                        }
                        return Err(error);
                    }
                    Err(error) if error.code == "invitation_changed" => {
                        self.emit("rooms.list", room_list(&active).await?);
                        return Err(error);
                    }
                    Err(error) => {
                        if error.may_have_worked() {
                            self.take_back_own_later(&active, room, asker);
                        }
                        return Err(error);
                    }
                    Ok(user) => user,
                };
                active.is_back(&room).await?;
                self.say_what_was_lost(&active).await;
                active.spawn(timer::begin_again(room.clone()));
                self.take_back_own_later(&active, room, user);
                done()
            }
            "rooms.leave" => {
                let RoomArg { room } = parse(args)?;
                let room = self.room(&active, &room)?;
                let was_invited = room.state() == RoomState::Invited;
                // The server hears of it with this question, and can make a chat of the invitation before it answers.
                if was_invited
                    && (accepted_elsewhere(&room).await? || room.state() == RoomState::Joined)
                {
                    // This device didn't hear of it. "Decline" would leave the chat, and delete it
                    // on the other devices as well.
                    active.is_back(&room).await?;
                    self.say_what_was_lost(&active).await;
                    self.emit("rooms.list", room_list(&active).await?);
                    return Err(Error::new(
                        "accepted_elsewhere",
                        "You accepted this invitation on another device. The chat is in your list now.",
                    ));
                }
                // On a line where nothing comes back, everybody who leaves would wait for it.
                let heir = hand_over_later(&room).await;
                let heard = AtomicBool::default();
                let _leaving = Leaving::begin(&active, &room);
                if !was_invited && room.state() == RoomState::Joined {
                    // Whoever closes the app right after this has left all the same. The others would hear
                    // that this person goes, and wait for it for good.
                    active
                        .will_go(&room, other_person(&room).await.is_none())
                        .await?;
                    // Nobody waits long for that.
                    let told = Box::pin(let_in::tell_that_we_go(&room, &heard));
                    let _ = tokio::time::timeout(Duration::from_secs(3), told).await;
                    // The answer can have got lost, and then they wait for it all the same.
                    if other_person(&room).await.is_none()
                        && matches!(active.sync.state().get(), State::Running)
                    {
                        heard.store(true, Ordering::Relaxed);
                    }
                    // While this person may still do that.
                    let back = Box::pin(take_back_invitations(&room));
                    let _ = tokio::time::timeout(Duration::from_secs(8), back).await;
                    // The other admin can have gone in the meantime, or goes at the same moment.
                    let again = async {
                        match Box::pin(which_admins_go(&room, heir.as_deref(), false)).await {
                            Ok(gone) => {
                                Box::pin(hand_over(&room, &gone)).await;
                                Box::pin(step_back(&room, &gone)).await;
                            }
                            // If the last two admins go at once, each would leave it to the other one.
                            Err(error) => {
                                tracing::warn!("Nobody knows if another admin goes: {error}");
                                Box::pin(hand_over(&room, &[])).await;
                            }
                        }
                    };
                    // On the heap: a phone gives each of its threads little room, and all of this at once was too much.
                    let _ = tokio::time::timeout(Duration::from_secs(8), Box::pin(again)).await;
                }
                // The others have heard it, and write no more until somebody who has said this is
                // out. So a break in the middle must not leave this person in.
                let began = Instant::now();
                let mut left = match was_invited {
                    true => active.drop_empty(&room).await.map(drop),
                    false => {
                        let heard = heard.load(Ordering::Relaxed);
                        active.delete_chat(&room, heard).await
                    }
                };
                // The server did it, and only its answer got lost.
                if left.as_ref().is_err_and(Error::may_have_worked)
                    && becomes(&room, RoomState::Left).await
                {
                    left = match was_invited {
                        true => active.drop_empty(&room).await.map(drop),
                        false => {
                            let heard = heard.load(Ordering::Relaxed);
                            active.delete_chat(&room, heard).await
                        }
                    };
                }
                while heard.load(Ordering::Relaxed)
                    && left.as_ref().is_err_and(Error::is_for_now)
                    && began.elapsed() < LEAVES_FOR
                {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    let heir = hand_over_later(&room).await;
                    step_back_later(&room, heir).await;
                    left = active.delete_chat(&room, true).await;
                }
                if heard.load(Ordering::Relaxed) && left.as_ref().is_err_and(Error::is_for_now) {
                    // It isn't undone any more: `drop_deleted` goes on with it at the next connection. This
                    // one can last, and only this answer didn't come.
                    let (engine, account) = (self.clone(), Arc::downgrade(&active));
                    active.spawn(async move {
                        for wait in [10, 20, 40, 60, 120, 300, 600, 1200] {
                            tokio::time::sleep(Duration::from_secs(wait)).await;
                            let Some(active) = account.upgrade() else {
                                return;
                            };
                            if room.state() != RoomState::Joined {
                                return;
                            }
                            if active.go_on_leaving(&room).await.is_ok() {
                                if let Ok(list) = room_list(&active).await {
                                    engine.emit("rooms.list", list);
                                }
                                return;
                            }
                        }
                    });
                    return Err(Error::new(
                        "leaves_later",
                        "You leave this group as soon as there’s a connection.",
                    ));
                }
                if let Err(error) = left {
                    // Nobody reads it if the app locked at that moment, and then it goes on after that.
                    if !client.has_ended()
                        && let Err(error) = active.didnt_go(&room).await
                    {
                        tracing::warn!("A chat may still be left later: {error}");
                    }
                    let stays = room.clone();
                    active.spawn(async move { stay_after_all(&stays).await });
                    return Err(error);
                }
                self.show_chat(&active, room.room_id()).await?;
                let (engine, account) = (self.clone(), Arc::downgrade(&active));
                active.spawn(async move {
                    if let Some(active) = account.upgrade() {
                        engine.look_for_deleted(&active).await;
                    }
                });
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
                let press = let_in::press(&room).await;
                if let Some(name) = name {
                    let name = name.trim().to_owned();
                    if !name.is_empty() && timeline::says_nothing(&name) {
                        return Err(Error::bad_request("Give the group a name."));
                    }
                    let group = other_person(&room).await.is_none();
                    // The app can end before the server answers. The name that is signed would still be the old one then, and go
                    // back to the server at the next start.
                    if group {
                        let says = Picture {
                            url: name.clone(),
                            hash: String::new(),
                        };
                        want(&room, Look::Name, &says, &press).await;
                    }
                    let named = crate::error::soon(room.set_name(name.clone())).await;
                    let is_there = named.is_ok();
                    if let Err(error) = named {
                        // The answer can have got lost, and then the server has the new name and the
                        // people in the group have the old one.
                        if !group
                            || !error.is_for_now()
                            || !let_in::may_set(&room, room.own_user_id(), StateEventType::RoomName)
                                .await
                        {
                            heard_no(&room, Look::Name).await;
                            return Err(error);
                        }
                    }
                    if group {
                        let_in::call_it(&room, &name, is_there, &press).await?;
                        wants_no_more(&room, Look::Name).await;
                        if !is_there {
                            self.say_it_later(&active, &room, Look::Name, Some(name), None);
                        }
                        if let Err(error) = let_in::tell(&room).await {
                            tracing::warn!("The others hear of the new name later: {error}");
                            let_in::tell_later(&active, &room);
                        }
                        active.spawn(name_it_as_signed(room.clone()));
                        // The server's news of it comes later, or not at all without a connection.
                        self.show_chat(&active, room.room_id()).await?;
                    }
                }
                if let Some(topic) = topic {
                    crate::error::soon(room.set_room_topic(topic.trim())).await?;
                }
                if let Some(picture) = picture {
                    use base64::{Engine as _, engine::general_purpose::STANDARD};
                    let group = other_person(&room).await.is_none();
                    let is_there;
                    let mut info = None;
                    let said = if picture.is_empty() {
                        if group {
                            want(&room, Look::Picture, &Picture::none(), &press).await;
                        }
                        let gone = crate::error::soon(room.remove_avatar()).await;
                        is_there = gone.is_ok();
                        if let Err(error) = gone {
                            may_be_later(&room, group, error).await?;
                        }
                        Picture::none()
                    } else {
                        let mime = mime.as_deref().unwrap_or("image/jpeg").parse();
                        let mime = mime.map_err(|_| Error::bad_request("Unknown picture type"))?;
                        let bytes = STANDARD
                            .decode(picture)
                            .map_err(|_| Error::bad_request("The picture is damaged"))?;
                        let said = Picture::of("", &bytes);
                        let answer = client.media().upload(&mime, bytes, None);
                        let url = crate::error::soon(answer).await?.content_uri;
                        let mut about = ImageInfo::new();
                        about.mimetype = Some(mime.to_string());
                        info = Some(about);
                        let said = Picture {
                            url: url.to_string(),
                            ..said
                        };
                        if group {
                            want(&room, Look::Picture, &said, &press).await;
                        }
                        let there =
                            crate::error::soon(room.set_avatar_url(&url, info.clone())).await;
                        is_there = there.is_ok();
                        if let Err(error) = there {
                            may_be_later(&room, group, error).await?;
                        }
                        said
                    };
                    if group {
                        let says = said.clone().address();
                        let_in::picture_it(&room, said, is_there, &press).await?;
                        wants_no_more(&room, Look::Picture).await;
                        if !is_there {
                            self.say_it_later(&active, &room, Look::Picture, says, info);
                        }
                        if let Err(error) = let_in::tell(&room).await {
                            tracing::warn!("The others hear of the new picture later: {error}");
                            let_in::tell_later(&active, &room);
                        }
                        self.show_chat(&active, room.room_id()).await?;
                    }
                }
                if let Some(seconds) = disappearing {
                    // This device may not have heard yet that somebody took the role away. Then the
                    // others would go on as before, and only the own messages went.
                    if !may_oneself(&room, &newest_roles(&room).await?, DISAPPEARING).await {
                        return Err(Error::new("forbidden", NOT_YOURS_TO_CHANGE));
                    }
                    // The server takes the setting also if nobody else can hear the word for it.
                    self.may_send(&room).await?;
                    if let Err(error) = timer::set(&room, seconds).await {
                        // The word may have got through without an answer. Then it holds, and the chat says so a bit later.
                        if error.may_have_worked() {
                            active.spawn(time_it_as_signed(room.clone(), seconds));
                        }
                        return Err(error);
                    }
                    // From here on it holds. So this doesn't fail any more: the server hears of it as
                    // soon as it can, and then the chat says it too.
                    let setting = json!({ "seconds": seconds });
                    let said = room.send_state_event_raw(DISAPPEARING, "", setting);
                    if let Err(error) = crate::error::soon(said).await {
                        if !error.is_for_now() {
                            return Err(error);
                        }
                        active.spawn(say_how_long(room.clone(), seconds));
                    }
                    active.spawn(time_it_as_signed(room.clone(), seconds));
                }
                done()
            }
            "rooms.invite" => {
                let RoomUser { room, user } = parse(args)?;
                must_not_be_blocked(client, &user).await?;
                self.must_be_reachable(&active, &user).await?;
                self.must_be_clear(&active, &user).await?;
                let room = self.room(&active, &room)?;
                may_be_so_many(room.active_members_count())?;
                // First, or the others would hear of someone whom nobody let in.
                if other_person(&room).await.is_none() {
                    let_in::let_in(&room, std::slice::from_ref(&user)).await?;
                    match let_in::tell(&room).await {
                        Err(error) if error.code == "offline" => {
                            let_in::nobody_asked(&room, &user).await?;
                            return Err(error);
                        }
                        // An app from before made the group. Everybody else would be asked about them.
                        Err(error) if error.code == "forbidden" => {
                            let_in::nobody_came(&room, &user).await;
                            return Err(Error::new(
                                "forbidden",
                                "An older version of the app made this group, and in it only admins can add people. That changes once an admin opens it with the newest version.",
                            ));
                        }
                        Err(error) => {
                            tracing::warn!("The others can't hear who was let in: {error}")
                        }
                        Ok(()) => (),
                    }
                }
                let invited = room.invite_user_by_id(&user).await.map_err(Error::from);
                if let Err(error) = invited {
                    // Only the answer can have got lost.
                    let is_in = error.may_have_worked() && let_in::is_in(&room, &user).await;
                    let is_there =
                        !error.may_have_worked() && let_in::nobody_came(&room, &user).await;
                    // Somebody else asked them a moment before, and the server takes nobody twice.
                    if error.code == "slow_down" && !may_add_as_many_as_they_like(&room).await {
                        return Err(Error::new(
                            "slow_down",
                            "You’ve added as many people here as one may in an hour. An admin can go on now, or you can later.",
                        ));
                    }
                    if !is_in && (!is_there || error.code != "forbidden") {
                        return Err(error);
                    }
                }
                active.spawn(async move { timer::say_again(&room).await });
                done()
            }
            // The people in this group whom nobody let in who belongs there.
            "rooms.strangers" => {
                let RoomArg { room } = parse(args)?;
                let room = self.room(&active, &room)?;
                members_to_look_at(&room).await?;
                let people = let_in::strangers_to_ask_about(&room).await?;
                let out = let_in::were_taken_out(&room, &people).await?;
                // Anybody in a group can stop it for everybody with somebody they made up. So it says who did.
                let mut by = BTreeMap::new();
                for user in &people {
                    if let Some(member) = room.get_member_no_sync(user).await?
                        && *member.membership() == MembershipState::Invite
                    {
                        by.insert(user, member.event().sender().to_owned());
                    }
                }
                Some(json!({ "people": people, "out": out, "by": by }))
            }
            "rooms.they_belong" => {
                #[derive(Deserialize)]
                struct Belong {
                    room: OwnedRoomId,
                    people: Vec<OwnedUserId>,
                }
                let Belong { room, people } = parse(args)?;
                let room = self.room(&active, &room)?;
                self.they_belong(&active, &room, people).await?;
                done()
            }
            "rooms.remove" => {
                let Remove {
                    room,
                    user,
                    invitation,
                } = parse(args)?;
                let room = self.room(&active, &room)?;
                if invitation && has_come_in(&room, &user).await {
                    return Err(Error::new(
                        "came_in",
                        "They’ve accepted the invitation, and are in the group now.",
                    ));
                }
                // First: the server decides when its answer comes, and the app can end before that. The
                // others have to hear of it all the same.
                let (asking, again) = let_in::Asking::begin(&room, &user).await;
                // The button was pressed once more while the first try went on, and that one got through.
                if again && let_in::is_out(&room, &user).await {
                    return Ok(done());
                }
                let going = let_in::Going::begin(&active, &room, &user);
                let before = let_in::put_out(&room, &user).await?;
                self.look_at_call(&active, &room).await;
                let mut removed = room.kick_user(&user, None).await.map_err(Error::from);
                // Only the answer can have got lost, and "again" isn't allowed then.
                if let Err(error) = &removed
                    && ["offline", "forbidden"].contains(&error.code)
                    && let_in::is_out(&room, &user).await
                {
                    removed = Ok(());
                }
                if let Err(error) = &removed
                    && !error.may_have_worked()
                {
                    let_in::take_back(&room, &user, before).await?;
                    self.look_at_call(&active, &room).await;
                    return Err(error.clone());
                }
                drop(asking);
                // The news of it takes a moment. A message that is sent meanwhile would still have a
                // key that this person has, so the server is asked who is left before the next one.
                room.mark_members_missing();
                self.call_goes_on_without(&active, &room).await;
                let is_out = removed.is_ok();
                if is_out {
                    active.spawn(async move {
                        // Until that's through, the next look at the chat doesn't take it for cut short.
                        let _going = going;
                        let_in::tell_who_was_taken_out(&room, &user, true).await;
                    });
                } else {
                    // The others hear of it now. The server is asked again as soon as it answers, and not only
                    // when something happens in the chat: until then it goes on showing them there.
                    drop(going);
                    let_in::tell_later(&active, &room);
                    active.spawn(async move {
                        let_in::tell_who_was_taken_out(&room, &user, false).await;
                    });
                }
                // It counts already, so it mustn't sound as if it hadn't worked.
                if removed.is_err() {
                    return Err(Error::new(
                        "removed_later",
                        "They’re out of this group. The server hears of it as soon as there’s a connection.",
                    ));
                }
                done()
            }
            "rooms.set_role" => {
                let Role { room, user, admin } = parse(args)?;
                let room = self.room(&active, &room)?;
                // The others can have given it up meanwhile.
                let gives_up = !admin && user == room.own_user_id();
                if gives_up && leaves_nobody(&room).await? {
                    let stays = room.clone();
                    active.spawn(async move { stay_after_all(&stays).await });
                    return Err(Error::new(
                        "only_admin",
                        "You’re the only admin now. Make somebody else one first.",
                    ));
                }
                // Another admin can have taken them out while this one was asked. The server doesn't mind,
                // and they would be an admin as soon as anybody asks them back.
                if admin && let_in::is_out(&room, &user).await {
                    return Err(Error::new(
                        "not_here",
                        "They aren’t in this group any more.",
                    ));
                }
                if let Err(error) = set_level(&room, &user, if admin { 100 } else { 0 }).await {
                    if gives_up {
                        let stays = room.clone();
                        active.spawn(async move { stay_after_all(&stays).await });
                    }
                    return Err(error);
                }
                done()
            }
            "rooms.pin" => {
                let Flag { room, on } = parse(args)?;
                let room = self.room(&active, &room)?;
                self.flip(&active, &room, flips::What::Pinned, on).await?;
                done()
            }
            "rooms.archive" => {
                let Flag { room, on } = parse(args)?;
                let room = self.room(&active, &room)?;
                // What counts, on all devices. The server's tag is only for other apps, and on a bad line
                // it takes long.
                aside::set(&active, room.room_id(), What::Archived, on).await?;
                self.show_chat(&active, room.room_id()).await?;
                active.spawn(async move {
                    let told = if on {
                        room.set_tag(archived(), TagInfo::new()).await.map(|_| ())
                    } else {
                        room.remove_tag(archived()).await.map(|_| ())
                    };
                    if let Err(error) = told {
                        tracing::warn!(
                            "The server doesn't know whether a chat is archived: {error}"
                        );
                    }
                });
                done()
            }
            "rooms.mute" => {
                let Flag { room, on } = parse(args)?;
                let settings = client.notification_settings().await;
                let known = self.room(&active, &room)?;
                // First what this app goes by, on all devices. The server's rule follows it, and if its
                // answer gets lost, `watch_muted` tries again.
                aside::set(&active, &room, What::Muted, on).await?;
                self.show_chat(&active, &room).await?;
                // On a line where nothing comes back the server's answer takes a minute and a half, and whoever
                // muted the wrong chat would wait that long to take it back.
                let rules = active.rules.clone();
                active.spawn(async move {
                    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
                    let _turn = TURN.lock().await;
                    // Something newer can have been said meanwhile.
                    let on = aside::is(&known, What::Muted);
                    if let Err(error) = mute_at_the_server(&settings, &known, on).await {
                        tracing::warn!(
                            "The server doesn't know yet whether a chat is muted: {error}"
                        );
                        rules.notify_one();
                    }
                });
                done()
            }
            "rooms.mark_unread" => {
                let Flag { room, on } = parse(args)?;
                let room = self.room(&active, &room)?;
                // First here, or what was read just before takes the mark off again.
                active.reads.marked(&room, on).await;
                self.flip(&active, &room, flips::What::Marked, on).await?;
                done()
            }
            "people.search" => {
                let Query { query } = parse(args)?;
                // A keyboard for Chinese or Japanese has wide signs. And many write it like a mail address.
                let query = query.trim().replace('＠', "@").replace('：', ":");
                let own = client.user_id().map(|own| own.server_name().to_string());
                let (like_mail, alone) = own
                    .as_deref()
                    .map_or((None, None), |own| in_short(&query, own));
                let query = like_mail.as_deref().unwrap_or(&query);
                let mut people: Vec<Value> = Vec::new();
                let mut more = false;
                if let Some(user) = address(query) {
                    // A full address also finds people the directory hides.
                    match client.account().fetch_user_profile_of(&user).await {
                        Ok(profile) => {
                            let name = profile.get("displayname").cloned();
                            let avatar = profile.get("avatar_url").cloned();
                            people.push(json!({ "user_id": user, "name": name, "avatar": avatar }));
                        }
                        // The server keeps names to people who share a chat. Whether there's
                        // someone at that address shows when a chat with them starts. The
                        // directory can still know who it is.
                        Err(error) => match Error::from(error) {
                            error if error.code == "forbidden" => {
                                if !is_here(client, &user) {
                                    // Someone who is still typing hasn't come to the end of it.
                                    let own =
                                        client.user_id().map(|own| own.server_name().as_str());
                                    let so_far = user.server_name().as_str();
                                    if own.is_some_and(|own| own.starts_with(so_far)) {
                                        return Ok(Some(json!({ "people": people })));
                                    }
                                    return Err(elsewhere(&user));
                                }
                                let found = client.search_users(user.as_str(), 20).await;
                                let found = found.ok().and_then(|found| {
                                    found.results.into_iter().find(|one| one.user_id == user)
                                });
                                people.push(match found {
                                    Some(one) => json!({
                                        "user_id": user,
                                        "name": one.display_name,
                                        "avatar": one.avatar_url,
                                    }),
                                    None => json!({ "user_id": user }),
                                });
                            }
                            // Without an answer nobody can say that there's no such person.
                            error if error.is_for_now() => return Err(error),
                            _ => (),
                        },
                    }
                } else if !query.is_empty() {
                    let found = client.search_users(query, 50).await?;
                    more = found.limited;
                    for user in found.results {
                        if Some(&*user.user_id) != client.user_id() {
                            people.push(json!({
                                "user_id": user.user_id,
                                "name": user.display_name,
                                "avatar": user.avatar_url,
                            }));
                        }
                    }
                    // The server tells only of those who share a chat with this person. Whether there is
                    // somebody shows when a chat with them starts.
                    // That counts next to others as well: “@ann” isn't Anna.
                    if let Some(user) = alone.filter(|user| {
                        client.user_id() != Some(&**user)
                            && !people.iter().any(|one| one["user_id"] == user.as_str())
                    }) {
                        people.push(json!({ "user_id": user, "guess": true }));
                    }
                }
                Some(json!({ "people": people, "more": more }))
            }
            "people.block" => {
                #[derive(Deserialize)]
                struct Block {
                    user: OwnedUserId,
                    on: bool,
                }
                let Block { user, on } = parse(args)?;
                crate::blocked::block(&active, &user, on).await?;
                if !on {
                    // What was refused because of that goes now, and not in a minute.
                    let (engine, account) = (self.clone(), Arc::downgrade(&active));
                    active.spawn(async move {
                        if let Some(active) = account.upgrade() {
                            engine.send_refused(&active, None).await;
                        }
                    });
                }
                if on {
                    // The server only holds back what comes from now on.
                    let (engine, account) = (self.clone(), Arc::downgrade(&active));
                    active.spawn(async move {
                        let Some(active) = account.upgrade() else {
                            return;
                        };
                        let waiting = invitations_of(&active, &user).await;
                        if waiting.is_empty() {
                            return;
                        }
                        for room in waiting {
                            // Another device can have accepted it long since, and then it's a group that the user
                            // is in. Without an answer it goes later, see `drop_deleted`.
                            match accepted_elsewhere(&room).await {
                                Ok(false) => (),
                                Ok(true) => continue,
                                Err(error) => {
                                    tracing::info!("An invitation stays for now: {error}");
                                    continue;
                                }
                            }
                            // On the other devices as well.
                            if let Err(error) = active.drop_empty(&room).await {
                                tracing::warn!("An invitation stays: {error}");
                            }
                        }
                        if let Ok(list) = room_list(&active).await {
                            engine.emit("rooms.list", list);
                        }
                    });
                }
                done()
            }
            // After starting over only the server says who was blocked. The user looked at them.
            "people.keep_blocked" => {
                #[derive(Deserialize)]
                struct Keep {
                    /// Whom the user was asked about.
                    shown: Vec<OwnedUserId>,
                    people: Vec<OwnedUserId>,
                }
                let Keep { shown, people } = parse(args)?;
                crate::blocked::answer(&active, &shown, &people).await?;
                self.emit("app.state", self.state().await?);
                done()
            }
            "people.blocked" => {
                let people = crate::blocked::people(client).await?;
                Some(json!({ "people": people }))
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
            if !is_here(&active.client, user) {
                return Err(elsewhere(user));
            }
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
        if devices.keys().next().is_none() {
            return Err(Error::new(
                "not_protected",
                format!("{user} isn’t signed in anywhere, or has deleted their account."),
            ));
        }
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

    /// Nobody can say of somebody with a new identity who that is, before the user has looked at it. So nobody else in the
    /// group could be told that they belong there, and the whole group would be held up.
    async fn must_be_clear(&self, active: &Active, user: &UserId) -> Result<()> {
        if !self.identity_changed(&active.client, user).await? {
            return Ok(());
        }
        Err(Error::new(
            "identity_changed",
            format!(
                "{user} has a new security identity. Open your chat with them, compare pictures or say that it’s fine, and then add them."
            ),
        ))
    }

    /// Keeps which chats are muted the same as in the account's rules. The library writes it down
    /// with a chat only when something else in that chat changes, so after a start a chat that was
    /// muted last, or on another device, made a sound again.
    fn watch_muted(&self, active: &Arc<Active>) {
        let weak = Arc::downgrade(active);
        let engine = self.clone();
        active.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            let Some(active) = weak.upgrade() else { return };
            let settings = active.client.notification_settings().await;
            drop(active);
            let mut changes = settings.subscribe_to_changes();
            let mut again = false;
            // Chats whose rule says something else than what this user's devices say, and since when.
            let mut wrong: BTreeMap<OwnedRoomId, Instant> = BTreeMap::new();
            loop {
                let Some(active) = weak.upgrade() else { return };
                for room in active.client.joined_rooms() {
                    let id = room.room_id();
                    let mode = settings.get_user_defined_room_notification_mode(id).await;
                    match mode {
                        Some(mode) => room.update_cached_user_defined_notification_mode(mode),
                        None => room.clear_user_defined_notification_mode(),
                    }
                    let muted = aside::is(&room, What::Muted);
                    let by_rule = mode == Some(RoomNotificationMode::Mute);
                    // A rule from an app that had no lists stays until the user says something else.
                    if muted == by_rule || by_rule && !aside::rule_is_wrong(&room) {
                        wrong.remove(id);
                        continue;
                    }
                    // Another device can have said both just now, and one of them comes first.
                    let since = *wrong.entry(id.to_owned()).or_insert_with(Instant::now);
                    if since.elapsed() >= RULE_FOLLOWS
                        && let Err(error) = mute_at_the_server(&settings, &room, muted).await
                    {
                        tracing::warn!("A chat's rule still says something else: {error}");
                    }
                }
                let look_again = match wrong.is_empty() {
                    true => Duration::MAX,
                    false => RULE_FOLLOWS,
                };
                let rules = active.rules.clone();
                // Nothing else says that a chat was muted on another device, and the library can have
                // noted it by now.
                if again {
                    match room_list(&active).await {
                        Ok(list) => engine.emit("rooms.list", list),
                        Err(error) => tracing::warn!("Couldn't list the chats: {error}"),
                    }
                }
                drop(active);
                again = false;
                tokio::select! {
                    change = changes.recv() => match change {
                        Err(RecvError::Closed) => return,
                        _ => again = true,
                    },
                    () = rules.notified() => (),
                    () = tokio::time::sleep(look_again) => (),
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
            // An answer that left the server before the chat was deleted can come as late as answers
            // do, and brings the chat back. So there's a second look.
            let mut again: Option<Instant> = None;
            loop {
                let second = async {
                    match again {
                        Some(at) => tokio::time::sleep_until(at.into()).await,
                        None => std::future::pending().await,
                    }
                };
                let news = tokio::select! {
                    change = changes.recv() => match change {
                        Ok(change) if !change.reasons.contains(RoomInfoNotableUpdateReasons::MEMBERSHIP) => continue,
                        Err(RecvError::Closed) => return,
                        _ => true,
                    },
                    now = state.next() => match now {
                        Some(matrix_sdk_ui::sync_service::State::Running) => true,
                        Some(_) => continue,
                        None => return,
                    },
                    () = second => false,
                };
                again = None;
                if news {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    changes = changes.resubscribe();
                    again = Some(Instant::now() + Duration::from_secs(32));
                }
                let Some(active) = weak.upgrade() else { return };
                engine.look_for_deleted(&active).await;
            }
        });
    }

    fn watch_first_list(&self, active: &Arc<Active>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        let mut state = active.sync.room_list_service().state();
        active.spawn(async move {
            use matrix_sdk_ui::room_list_service::State;
            let Some(true) = (match account.upgrade() {
                Some(active) => Some(!has_list_come(&active.client).await),
                None => None,
            }) else {
                return;
            };
            let mut now = state.get();
            while !matches!(now, State::SettingUp | State::Running) {
                match state.next().await {
                    Some(next) => now = next,
                    None => return,
                }
            }
            let Some(active) = account.upgrade() else {
                return;
            };
            let client = active.client.clone();
            drop(active);
            // On a full disk it takes another try, or this would go for an account without a list all day.
            while let Err(error) = client
                .state_store()
                .set_custom_value(LIST_CAME, b"yes".to_vec())
                .await
            {
                tracing::warn!("That the list has come isn't noted yet: {error}");
                tokio::time::sleep(Duration::from_secs(10)).await;
                if account.strong_count() == 0 {
                    return;
                }
            }
            drop(client);
            let Some(active) = account.upgrade() else {
                return;
            };
            if let Ok(list) = room_list(&active).await {
                engine.emit("rooms.list", list);
            }
        });
    }

    /// Both can have begun a chat with the other one, and the accepted one is enough.
    fn take_back_own_later(&self, active: &Arc<Active>, room: Room, user: Option<OwnedUserId>) {
        let Some(user) = user else { return };
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            // The own chat, or who is in it, can still be on its way here.
            for wait in [0, 3, 12, 30] {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                let Some(active) = account.upgrade() else {
                    return;
                };
                if room.state() == RoomState::Joined && take_back_own(&active, &room, &user).await {
                    engine.look_for_deleted(&active).await;
                }
            }
        });
    }

    async fn out_of_the_archive(&self, active: &Arc<Active>, room: &Room) -> Result<()> {
        if !aside::is(room, What::Archived) {
            return Ok(());
        }
        match aside::set(active, room.room_id(), What::Archived, false).await {
            Ok(()) => self.show_chat(active, room.room_id()).await?,
            Err(error) => tracing::info!("A chat stays in the archive: {error}"),
        }
        // On a bad line the server takes its time with this, and nobody has to wait for it.
        let room = room.clone();
        active.spawn(async move {
            let _ = room.remove_tag(archived()).await;
        });
        Ok(())
    }

    /// Somebody set how long messages stay.
    fn watch_timers(&self, active: &Arc<Active>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        active
            .client
            .add_event_handler(move |event: Raw<AnySyncStateEvent>, room: Room| {
                let (engine, account) = (engine.clone(), account.clone());
                async move {
                    let kind = event.get_field::<String>("type").ok().flatten();
                    if kind.as_deref() == Some("m.room.member") {
                        // Somebody comes, goes, or has a new name.
                        if let Some(active) = account.upgrade() {
                            active.all_fine.lock().expect("not poisoned").forget();
                        }
                        forget_looks_in(&room);
                    }
                    if kind.as_deref() != Some(DISAPPEARING) {
                        return;
                    }
                    let Ok(event) = event.deserialize_as_unchecked::<Value>() else {
                        return;
                    };
                    let id = event["event_id"]
                        .as_str()
                        .and_then(|id| EventId::parse(id).ok());
                    let (Some(id), Some(active)) = (id, account.upgrade()) else {
                        return;
                    };
                    let setting = setting(&event);
                    let weak = account.clone();
                    active.spawn(async move {
                        // Mostly the word comes with it. Later its key can still come, or the line.
                        for wait in [3, 12, 60] {
                            tokio::time::sleep(Duration::from_secs(wait)).await;
                            // Somebody set it once more. Each look brings a few messages around it from the server,
                            // and a contact can change it every few seconds, all day.
                            let now = disappearing_event(&room).await;
                            if now.is_none_or(|now| now["event_id"].as_str() != Some(id.as_str()))
                                || !timer::may_catch_up(room.room_id())
                            {
                                return;
                            }
                            if !matches!(timer::is_behind(&room, &setting).await, Ok(true)) {
                                return;
                            }
                            if matches!(timer::catch_up(&room, &id).await, Ok(Some(true))) {
                                if let Some(active) = weak.upgrade() {
                                    engine.somebody_has_a_name(&active);
                                }
                                return;
                            }
                        }
                    });
                }
            });
    }

    /// The same for a chat that somebody opens. Whoever set the time can have had new keys then, which
    /// this person has only accepted since.
    pub(crate) fn hear_the_timer(&self, active: &Arc<Active>, room: &Room) {
        let (engine, weak, room) = (self.clone(), Arc::downgrade(active), room.clone());
        active.spawn(async move {
            let Some(event) = disappearing_event(&room).await else {
                return;
            };
            let id = event["event_id"].as_str();
            let Some(id) = id.and_then(|id| EventId::parse(id).ok()) else {
                return;
            };
            if !matches!(timer::is_behind(&room, &setting(&event)).await, Ok(true))
                || !timer::may_catch_up(room.room_id())
            {
                return;
            }
            match timer::catch_up(&room, &id).await {
                Ok(Some(true)) => {
                    if let Some(active) = weak.upgrade() {
                        engine.somebody_has_a_name(&active);
                    }
                }
                // This person can have accepted to be in it again on another device.
                Ok(_) => timer::begin_again(room).await,
                Err(error) => tracing::info!("Who set the time is looked at later: {error}"),
            }
        });
    }

    async fn list_news(&self, active: &Active, changed: Option<&BTreeSet<OwnedRoomId>>) {
        match list(active, changed).await {
            Ok(list) => self.emit("rooms.list", list),
            Err(error) => tracing::warn!("Couldn't list the chats: {error}"),
        }
    }

    /// What is done with one chat shows at once, also among hundreds.
    async fn show_chat(&self, active: &Active, room: &RoomId) -> Result<()> {
        let only = [room.to_owned()].into();
        self.emit("rooms.list", list(active, Some(&only)).await?);
        Ok(())
    }

    pub(crate) fn watch_rooms(&self, active: &Arc<Active>) {
        self.watch_first_list(active);
        self.watch_muted(active);
        self.watch_timers(active);
        self.watch_deleted(active);
        let engine = self.clone();
        let mut changes = active.client.room_info_notable_update_receiver();
        let mut sending = active.client.send_queue().subscribe();
        let mut blocking = active.client.subscribe_to_ignore_user_list_changes();
        let mut blocked = active.client.subscribe_to_ignore_user_list_changes();
        let blocker = active.client.clone();
        active.spawn(async move {
            loop {
                if let Err(error) = crate::missing::note_blocked(&blocker).await {
                    tracing::warn!("It isn't noted who is blocked: {error}");
                }
                if blocked.next().await.is_none() {
                    return;
                }
            }
        });
        let look = Arc::new(tokio::sync::Notify::new());
        let (engine_of_all, account, looks) = (self.clone(), Arc::downgrade(active), look.clone());
        active.spawn(async move {
            loop {
                looks.notified().await;
                let Some(active) = account.upgrade() else {
                    return;
                };
                engine_of_all.list_news(&active, None).await;
            }
        });
        let client = active.client.clone();
        let weak = Arc::downgrade(active);
        active.spawn(async move {
            use tokio::sync::broadcast::error::{RecvError, TryRecvError};
            let (mut whole, mut only_some) = (Instant::now(), false);
            let mut tried = BTreeSet::new();
            loop {
                // A stranger can have left thousands of invitations.
                let many = client.joined_rooms().len() + client.invited_rooms().len();
                let many = many / FEW_CHATS;
                let pause = ALL_AGAIN * u32::try_from(many).unwrap_or(1).clamp(1, 15);
                let mut changed = BTreeSet::new();
                // Whoever lags behind doesn't know which chats changed.
                let mut all = false;
                tokio::select! {
                    change = changes.recv() => match change {
                        Ok(change) => drop(changed.insert(change.room_id)),
                        Err(RecvError::Lagged(_)) => all = true,
                        Err(RecvError::Closed) => return,
                    },
                    change = sending.recv() => match change {
                        // Without a connection a message is tried again and again, and looks the same.
                        Ok(change) if is_only_a_try(&change.update, &mut tried) => continue,
                        Ok(change) => drop(changed.insert(change.room_id)),
                        Err(RecvError::Lagged(_)) => all = true,
                        Err(RecvError::Closed) => return,
                    },
                    change = blocking.next() => match change {
                        Some(_) => all = true,
                        None => return,
                    },
                    () = tokio::time::sleep(pause), if only_some => all = true,
                    () = CATCHES_UP.notified() => (),
                }
                // The whole list goes out, and with very many chats that is a lot for one message.
                let gathers = u64::try_from(6 * many).unwrap_or(240).clamp(60, 240);
                tokio::time::sleep(Duration::from_millis(gathers)).await;
                loop {
                    match changes.try_recv() {
                        Ok(change) => drop(changed.insert(change.room_id)),
                        Err(TryRecvError::Lagged(_)) => all = true,
                        Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                    }
                }
                loop {
                    match sending.try_recv() {
                        Ok(change) => drop(changed.insert(change.room_id)),
                        Err(TryRecvError::Lagged(_)) => all = true,
                        Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                    }
                }
                changed.extend(CAUGHT_UP.lock().expect("not poisoned").drain(..));
                let Some(active) = weak.upgrade() else { return };
                // First what there is news of. With hundreds of chats a slow phone takes seconds for all of
                // them, and a new message would wait for that.
                if !changed.is_empty() {
                    engine.list_news(&active, Some(&changed)).await;
                }
                all |= whole.elapsed() > pause;
                if all {
                    whole = Instant::now();
                    look.notify_one();
                }
                only_some = !all;
            }
        });
    }
}

/// Around names other apps put signs that say in which direction they're written.
fn is_unseen(one: char) -> bool {
    timeline::says_nothing(one.encode_utf8(&mut [0; 4])) && !one.is_whitespace()
}

/// A word without what stands around it in a sentence.
fn bare(word: &str) -> &str {
    word.trim()
        .trim_start_matches(['<', '(', '[', '"', '“', '‘', '\''])
        .trim_end_matches([
            '.', ',', ';', ':', '!', '?', '>', ')', ']', '"', '”', '’', '\'',
        ])
}

/// The address of somebody on this server that is written as one of a mail, and the one of a name that stands
/// alone: “ann@example.org” and “@ann”.
fn in_short(typed: &str, own: &str) -> (Option<String>, Option<OwnedUserId>) {
    let typed: String = typed.chars().filter(|one| !is_unseen(*one)).collect();
    let words: Vec<_> = typed
        .split_whitespace()
        .map(bare)
        .filter(|word| word.contains('@') && !word.contains(':'))
        .collect();
    let [word] = words[..] else {
        return (None, None);
    };
    match word.split_once('@') {
        Some(("", name)) if !name.is_empty() && !name.contains('@') => {
            let user = UserId::parse(format!("@{name}:{own}").to_lowercase());
            (None, user.ok())
        }
        Some((name, server)) if !name.is_empty() && server.to_lowercase() == own => {
            (Some(format!("@{name}:{own}")), None)
        }
        _ => (None, None),
    }
}

/// The address that someone typed or pasted. A phone begins a line with a capital letter, though
/// addresses have none, other apps pass them on as a link, and the @ is easily left out.
fn address(typed: &str) -> Option<OwnedUserId> {
    // Out of a sentence it can come with what stood around it.
    let typed: String = typed.chars().filter(|one| !is_unseen(*one)).collect();
    let words = || {
        typed
            .split_whitespace()
            .filter(|word| word.contains('@') && word.contains(':'))
    };
    let typed = match words().count() {
        1 => words().next()?.to_owned(),
        _ => typed,
    };
    let typed = bare(&typed);
    let typed = typed.strip_prefix("https://matrix.to/#/").unwrap_or(typed);
    let typed = typed
        .split('?')
        .next()?
        .replace("%40", "@")
        .replace("%3A", ":");
    let (name, server) = typed.split_once(':')?;
    let name = name.strip_prefix('@').unwrap_or(name);
    if name.is_empty() || server.is_empty() || typed.contains(char::is_whitespace) {
        return None;
    }
    UserId::parse(format!("@{name}:{server}").to_lowercase()).ok()
}

/// Whoever picks thirty people hears of all who can't be added, and not of one after the other.
fn all_at_once(mut errors: Vec<Error>) -> Result<()> {
    if errors.len() < 2 {
        return errors.pop().map_or(Ok(()), Err);
    }
    let words: Vec<_> = errors.iter().map(|error| error.message.as_str()).collect();
    Err(Error::new(errors[0].code, words.join(" ")))
}

pub(crate) fn archived() -> TagName {
    TagName::from(ARCHIVED)
}

/// Every chat is encrypted from its first event, closed to guests, and hides
/// what was said before someone joined.
/// Make a chat for two, or a group when it has a name. The server can make it although its answer
/// gets lost on the way. Then it's there a moment later, and whoever heard “can't be reached” would
/// make a second one.
/// The people with whom a chat for two is being made. The server makes the room first, and only
/// then hears that it's one for two. If the app ends in between, nothing else would say so.
const BEGUN: &[u8] = b"nacre.rooms.begun";

async fn begun(client: &Client) -> Result<Vec<OwnedUserId>> {
    let saved = client.state_store().get_custom_value(BEGUN).await?;
    let saved = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
    Ok(saved.unwrap_or_default())
}

async fn change_begun(client: &Client, change: impl FnOnce(&mut Vec<OwnedUserId>)) {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    // Written over, the others in it would be forgotten.
    let Ok(mut all) = begun(client).await else {
        tracing::warn!("Couldn't read who new chats are with");
        return;
    };
    change(&mut all);
    let all = serde_json::to_vec(&all).unwrap_or_default();
    if let Err(error) = client.state_store().set_custom_value(BEGUN, all).await {
        tracing::warn!("Couldn't note who a new chat is with: {error}");
    }
}

/// Finish what was cut short.
pub(crate) async fn mark_begun_chats(client: Client, state: impl Fn() -> State) {
    let mut people = begun(&client).await.unwrap_or_default();
    // Their chat is there, or can be, and the next start goes on.
    let mut unclear = Vec::new();
    // The new room comes with the first news.
    for wait in [2, 5, 20, 60] {
        if people.is_empty() {
            return;
        }
        // Without a connection no news come, and nobody can say that the room was never made.
        while !matches!(state(), State::Running) {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let mut left = Vec::new();
        unclear.clear();
        for person in people {
            match begun_with(&client, &person).await {
                Ok(Some(room)) if mark_begun(&client, &room, &person).await.is_ok() => continue,
                Ok(None) => (),
                _ => unclear.push(person.clone()),
            }
            left.push(person);
        }
        people = left;
    }
    people.retain(|person| !unclear.contains(person));
    if matches!(state(), State::Running) {
        // The room was never made.
        change_begun(&client, |all| all.retain(|one| !people.contains(one))).await;
    }
}

/// The chat for two that this device began, but never marked as one. An error if the server didn't say
/// who is in one that can be it.
async fn begun_with(client: &Client, person: &UserId) -> Result<Option<Room>> {
    for room in client.joined_rooms() {
        let is_ours = room
            .creators()
            .is_some_and(|all| all.iter().any(|one| one == room.own_user_id()));
        if is_ours
            // Whom it's with can be known here by now, and not at the server.
            && contact(&room).is_none()
            && other_person(&room).await.is_none_or(|with| with == person)
            && room.name().is_none_or(|name| name.is_empty())
            && room.active_members_count() <= 2
            // It can say that a group has no name, and only two people.
            && !matches!(remembered(&room).await?, Some(Known::Group))
            && !let_in::knows_people(&room).await?
            // The server names the members of a new room only when it's asked.
            && crate::error::soon(room.get_member(person)).await?.is_some()
        {
            return Ok(Some(room));
        }
    }
    Ok(None)
}

async fn mark_begun(client: &Client, room: &Room, person: &OwnedUserId) -> Result<()> {
    let account = client.account();
    let marked = account.mark_as_dm(room.room_id(), std::slice::from_ref(person));
    if let Err(error) = marked.await {
        tracing::warn!("A chat for two isn't marked yet: {error}");
        return Err(error.into());
    }
    if let Err(error) = is_with(room, person).await {
        tracing::warn!("A chat for two isn't remembered yet: {error}");
    }
    change_begun(client, |all| all.retain(|one| one != person)).await;
    Ok(())
}

/// The server has made no chat that this device hasn't heard of. A busy one can still be at it, so one answer isn't
/// enough for that.
async fn is_last_look(client: &Client, turn: u32) -> Result<bool> {
    const EVERY: u32 = 8;
    const AT_LEAST: u32 = 3 * EVERY;
    if !turn.is_multiple_of(EVERY) {
        return Ok(false);
    }
    let there = client.send(joined_rooms::v3::Request::new()).await?;
    let known = |id: &OwnedRoomId| client.get_room(id).is_some();
    Ok(turn >= AT_LEAST && there.joined_rooms.iter().all(known))
}

/// Someone taps the person again after a break. The chat may have been made after all, and be on
/// its way here. A second one would send them a second invitation.
async fn late_chat(client: &Client, person: &OwnedUserId) -> Result<Option<Room>> {
    for turn in 0..40 {
        if let Ok(Some(room)) = begun_with(client, person).await {
            mark_begun(client, &room, person).await?;
            return Ok(Some(room));
        }
        if is_last_look(client, turn).await? {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(None)
}

/// With whom the chat is, if it's one for two.
async fn accept(
    client: &Client,
    room: &Room,
    seen: Option<Option<OwnedUserId>>,
) -> Result<Option<OwnedUserId>> {
    let mut details = room.invite_details().await;
    // A chat shows a moment before the device has stored what the invitation says. On a busy one that
    // takes longer, and without it a chat for two would be taken for a group.
    for _ in 0..40 {
        if details.is_ok() || room.state() != RoomState::Invited {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        details = room.invite_details().await;
    }
    let details = match details {
        Err(error) if room.state() == RoomState::Invited => return Err(error.into()),
        details => details.ok(),
    };
    // Asked before joining: only the invitation says so until the account data is there.
    let direct = room.is_direct().await?;
    // First, because joining can work without an answer coming back. Then the chat is there, and
    // nothing would say any more that it's one for two.
    // The server may leave out what else it knows about them.
    let host = details.map(|details| details.inviter_id);
    // Whoever invited them says from then on who belongs in the group, and nobody has signed that. The server could put
    // somebody else there in the moment before the press.
    if host.is_some() && seen.is_some_and(|from| from != host) {
        return Err(Error::new(
            "invitation_changed",
            "This invitation is from somebody else now. Look at it once more.",
        ));
    }
    if let Some(host) = host.as_ref().filter(|_| !direct) {
        let_in::accepted(room, host).await?;
    }
    let into_group = host.clone().filter(|_| !direct);
    let inviter = host.filter(|_| direct);
    if let Some(inviter) = &inviter {
        client
            .account()
            .mark_as_dm(room.room_id(), std::slice::from_ref(inviter))
            .await?;
        is_with(room, inviter).await?;
    }
    // Someone who taps twice, or taps again after a lost answer, is in already.
    if room.state() != RoomState::Joined
        && let Err(error) = room.join().await
    {
        // Everyone has left, or it was taken back and this device hasn't heard yet.
        let said = error.as_client_api_error();
        if matches!(said.map(|said| said.status_code.as_u16()), Some(403 | 404)) {
            if let Some(host) = into_group {
                let_in::not_accepted(room, &host).await?;
            }
            return Err(Error::new(
                "invitation_over",
                "This invitation isn’t good any more. Ask for a new one.",
            ));
        }
        // The server did it, and only its answer got lost. The news say so.
        let error = Error::from(error);
        if !error.may_have_worked() || !becomes(room, RoomState::Joined).await {
            return Err(error);
        }
    }
    // Without an invitation to read, because this person is in already, nobody knows here what it is. As a
    // group, a chat for two could never be written in again.
    if into_group.is_some() {
        is_a_group(room).await?;
    }
    if let Some(host) = into_group
        && let Err(error) = let_in::came_in(room, &host).await
    {
        tracing::warn!("What this user said in a group before isn't known: {error}");
    }
    Ok(inviter)
}

/// Whether the news say within some seconds that this came about, though no answer did.
async fn becomes(room: &Room, state: RoomState) -> bool {
    for _ in 0..20 {
        if room.state() == state {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    room.state() == state
}

/// The invitations of someone that wait for an answer.
async fn invitations_of(active: &Active, user: &UserId) -> Vec<Room> {
    let mut found = Vec::new();
    for room in active.client.invited_rooms() {
        let details = room.invite_details().await;
        if details.is_ok_and(|details| details.inviter_id == user) {
            found.push(room);
        }
    }
    found
}

/// Whoever starts a chat with someone who has just invited them to one gets into that chat. With a
/// second one, each would write in their own.
///
/// Only one that is gone is passed by. On a bad line a second chat would be made beside the one that this person is
/// being asked to, and they can be in that already.
async fn accept_from(active: &Active, user: &UserId) -> Result<Option<Room>> {
    for room in invitations_of(active, user).await {
        if room.is_direct().await.unwrap_or(false)
            && room.encryption_state().is_encrypted()
            // The server can make an invitation out of an old chat.
            && !crate::gone::has_messages(&room).await
        {
            match accept(&active.client, &room, Some(Some(user.to_owned()))).await {
                Ok(_) => (),
                Err(_) if room.state() == RoomState::Joined => (),
                Err(error) if error.code == "invitation_over" => continue,
                Err(error) => return Err(error),
            }
            active.is_back(&room).await?;
            return Ok(Some(room));
        }
    }
    Ok(None)
}

fn is_here(client: &Client, user: &UserId) -> bool {
    client
        .user_id()
        .is_none_or(|own| own.server_name() == user.server_name())
}

/// Most servers for Nacre keep to themselves, so nobody there can be asked whether this person exists.
fn elsewhere(user: &UserId) -> Error {
    Error::new(
        "elsewhere",
        format!("{user} is on another server. You can only write to people on yours."),
    )
}

/// Two people can start a chat with each other at the same moment. Whoever gets into the other one's
/// takes their own back if nobody came and nothing was said in it, or each would write in their own.
/// Nobody can take the invitation back, since both have the same rights there: see [`is_left_over`].
async fn take_back_own(active: &Active, kept: &Room, user: &UserId) -> bool {
    let client = &active.client;
    let mut changed = false;
    for room in client.joined_rooms() {
        let ours = room
            .creators()
            .is_some_and(|all| all.iter().any(|one| one == room.own_user_id()));
        if !ours
            || room.room_id() == kept.room_id()
            || other_person(&room).await.as_deref() != Some(user)
            || crate::gone::has_messages(&room).await
            || !matches!(room.load_composer_draft(None).await, Ok(None))
            || !client
                .state_store()
                .load_send_queue_requests(room.room_id())
                .await
                .is_ok_and(|all| all.is_empty())
            || !is_only_invited(&room, user).await
        {
            continue;
        }
        match active.drop_empty(&room).await {
            Ok(went) => changed |= went,
            Err(error) => tracing::warn!("A second chat with the same person stays: {error}"),
        }
    }
    changed
}

/// Asked at the server, because they could be on their way in.
async fn is_only_invited(room: &Room, user: &UserId) -> bool {
    let ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        StateEventType::RoomMember,
        user.to_string(),
    );
    let answer = room.client().send(ask).await.ok();
    let content =
        answer.and_then(|answer| serde_json::from_str::<Value>(answer.event_or_content.get()).ok());
    content.is_some_and(|content| content["membership"] == "invite")
}

/// A server only takes so many invitations at once, and its answer to more has no name of its own.
/// Those of the last hour count as well, so it can say that to a small group.
fn too_many_at_once(error: Error, people: usize) -> Error {
    if error.code != "server" || people == 0 || !error.message.contains("M_UNKNOWN") {
        return error;
    }
    if people <= 50 {
        return Error::new(
            "too_many_at_once",
            "The server didn’t take these invitations. If you invited many people just now, wait a while. Or start with fewer, and add the others afterwards.",
        );
    }
    Error::new(
        "too_many_at_once",
        "This server doesn’t let a group begin with so many people. Start with 50, and add the others afterwards.",
    )
}

/// Everybody says in one piece whom they let in, and the server takes no more than 64 KB. Beyond that nobody
/// new would get a key any more.
const MOST_PEOPLE: u64 = 400;

fn may_be_so_many(others: u64) -> Result<()> {
    if others < MOST_PEOPLE {
        return Ok(());
    }
    let words = format!("A group can have up to {MOST_PEOPLE} people.");
    Err(Error::new("bad_request", words))
}

async fn create(
    client: &Client,
    name: Option<String>,
    topic: Option<String>,
    people: Vec<OwnedUserId>,
) -> Result<(Room, bool)> {
    may_be_so_many(people.len() as u64)?;
    let user = client.user_id().map(ToOwned::to_owned);
    let same = |lost: &Lost| lost.user == user && lost.name == name && lost.people == people;
    let lost = LOST
        .lock()
        .expect("not poisoned")
        .take_if(|lost| same(lost) && lost.at.elapsed() < MEANS_THE_SAME);
    if let Some(lost) = &lost {
        let found = lost_group(client, lost).await;
        if let Some(room) = found.inspect_err(|_| keep_lost(lost.clone()))? {
            return Ok((room, true));
        }
    }
    let before: BTreeSet<_> = client
        .rooms()
        .iter()
        .map(|room| room.room_id().to_owned())
        .collect();
    let request = new_room(name.clone(), topic, people.clone(), name.is_none());
    let error = match client.create_room_and_say(request).await {
        // What is meant for these people would go to those in the chat that the server names.
        Ok((room, _)) if before.contains(room.room_id()) => {
            return Err(Error::new(
                "wrong_chat",
                "The server didn’t make a new chat. It named one that you already have.",
            ));
        }
        Ok(made) => return Ok(made),
        Err(error) => Error::from(error),
    };
    // A server in trouble can have made it too, and said no after that.
    if !error.may_have_worked() {
        return Err(error);
    }
    let lost = Lost {
        user,
        name,
        people,
        // The one that was tried first can still come.
        before: lost.map_or(before, |lost| lost.before),
        at: Instant::now(),
    };
    for _ in 0..if error.code == "offline" { 40 } else { 12 } {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let Some(room) = lost.is_here(client) else {
            continue;
        };
        let marked = match lost.name {
            Some(_) => true,
            None => {
                let account = client.account();
                let marked = account.mark_as_dm(room.room_id(), &lost.people).await;
                marked.is_ok()
            }
        };
        return Ok((room, marked));
    }
    // Chats for two have a memory of their own, which also lasts when the app is closed.
    if lost.name.is_some() {
        keep_lost(lost);
    }
    Err(error)
}

/// A group whose making got no answer. Whoever presses the button again means the same one.
#[derive(Clone)]
struct Lost {
    user: Option<OwnedUserId>,
    name: Option<String>,
    people: Vec<OwnedUserId>,
    /// The chats that were there before.
    before: BTreeSet<OwnedRoomId>,
    at: Instant,
}

/// Whoever makes a group with the same name and people later than this wants a second one.
const MEANS_THE_SAME: Duration = Duration::from_secs(10 * 60);

static LOST: std::sync::Mutex<Option<Lost>> = std::sync::Mutex::new(None);

/// Somebody opened the group that came after all, so they know of it. What they make next is another one.
pub(crate) fn is_found(client: &Client, room: &RoomId) {
    let mut lost = LOST.lock().expect("not poisoned");
    let here = lost.as_ref().and_then(|lost| lost.is_here(client));
    if here.is_some_and(|here| here.room_id() == room) {
        lost.take();
    }
}

fn keep_lost(lost: Lost) {
    *LOST.lock().expect("not poisoned") = Some(lost);
}

impl Lost {
    /// Whether these are another name for the same people, or other people under the same name. If both are others,
    /// it's another group, and the first one stays.
    fn is_corrected_to(&self, name: &str, people: &[OwnedUserId]) -> bool {
        (self.name.as_deref() == Some(name)) != (self.people == people)
    }

    fn is_here(&self, client: &Client) -> Option<Room> {
        client.joined_rooms().into_iter().find(|room| {
            !self.before.contains(room.room_id())
                && room
                    .creators()
                    .is_some_and(|all| all.iter().any(|one| one == room.own_user_id()))
                && room.name().filter(|name| !name.is_empty()) == self.name
        })
    }
}

impl Engine {
    /// The answer to “Create group” got lost, and the person changed the name or the people before they
    /// pressed it again. They mean one group. The first one goes, if nobody has come into it.
    async fn not_twice(&self, active: &Active, name: &str, people: &[OwnedUserId]) -> Result<()> {
        let client = &active.client;
        let lost = LOST.lock().expect("not poisoned").clone();
        let Some(lost) = lost.filter(|lost| {
            lost.user.as_deref() == client.user_id()
                && lost.at.elapsed() < MEANS_THE_SAME
                && lost.is_corrected_to(name, people)
        }) else {
            return Ok(());
        };
        let found = lost_group(client, &lost).await?;
        LOST.lock().expect("not poisoned").take();
        if let Some(first) = &lost.name {
            let_in::is_made(client, first, &lost.people).await?;
        }
        if let Some(room) = found
            && room.joined_members_count() <= 1
            && !crate::gone::has_messages(&room).await
        {
            // Or their invitations would stay, into a group with nobody in it.
            let back = lost.people.iter().map(|user| room.kick_user(user, None));
            for error in join_all(back).await.into_iter().filter_map(Result::err) {
                tracing::warn!("An invitation to the first try of a group stays: {error}");
            }
            if let Err(error) = active.drop_empty(&room).await {
                tracing::warn!("The first try of a group stays: {error}");
            }
        }
        Ok(())
    }
}

/// The group that was made after all. It may still be on its way here.
async fn lost_group(client: &Client, lost: &Lost) -> Result<Option<Room>> {
    for turn in 0..40 {
        if let Some(room) = lost.is_here(client) {
            return Ok(Some(room));
        }
        if is_last_look(client, turn).await? {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(None)
}

fn encryption() -> Value {
    json!({
        "algorithm": "m.megolm.v1.aes-sha2",
        // A new sender key at least once a day and every 100 messages.
        "rotation_period_ms": 86_400_000,
        "rotation_period_msgs": 100,
    })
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
            state("m.room.encryption", encryption()),
            // People see what is written from their invitation on. With "joined",
            // the first message of a new chat would never reach the other person.
            state("m.room.history_visibility", json!({ "history_visibility": "invited" })),
            state("m.room.guest_access", json!({ "guest_access": "forbidden" })),
        ],
        power_level_content_override: Some(
            Raw::new(&json!({ "events": {
                CALL_MEMBER: 0,
                // Each for themselves, see `let_in`.
                let_in::PEOPLE: 0,
                DISAPPEARING: if is_direct { 0 } else { 50 },
                // These take the place of all that the server would set.
                "m.room.encryption": 100,
                "m.room.history_visibility": 100,
                "m.room.guest_access": 100,
                "m.room.join_rules": 100,
                "m.room.power_levels": 100,
                "m.room.server_acl": 100,
                "m.room.tombstone": 100,
            } })).expect("valid JSON").cast_unchecked(),
        ),
    })
}

/// Each list says when it was begun. Some take seconds, on a slow line, and one that was begun
/// later can be ready before them.
pub(crate) async fn room_list(active: &Active) -> Result<Value> {
    list(active, None).await
}

/// The first answer of the server with chats in it has come to this device. Until then an empty list
/// means nothing.
const LIST_CAME: &[u8] = b"nacre.list.came";

pub(crate) async fn has_list_come(client: &Client) -> bool {
    let store = client.state_store();
    // If the disk can't say, it's as it was.
    !matches!(store.get_custom_value(LIST_CAME).await, Ok(None))
}

/// Whether a message only failed once more to go out, for want of a connection.
fn is_only_a_try(
    update: &RoomSendQueueUpdate,
    tried: &mut BTreeSet<matrix_sdk::ruma::OwnedTransactionId>,
) -> bool {
    if tried.len() > 1000 {
        tried.clear();
    }
    match update {
        RoomSendQueueUpdate::SendError {
            transaction_id,
            is_recoverable: true,
            ..
        } => !tried.insert(transaction_id.clone()),
        _ => false,
    }
}

/// How often all chats are looked at while something happens in some. Now and then one looks different
/// without news of its own.
const ALL_AGAIN: Duration = Duration::from_secs(20);
/// So many chats are read in no time. With more it's done less often.
const FEW_CHATS: usize = 50;
/// After this long a chat stands in the list as it did before, and is looked at again soon.
const LOOKS_FOR: Duration = Duration::from_secs(20);
/// It goes on in the background for this long.
const GOES_ON: Duration = Duration::from_secs(180);
/// The chats that are looked at for longer than that right now, and those where it's done.
static SLOW: std::sync::Mutex<BTreeSet<OwnedRoomId>> = std::sync::Mutex::new(BTreeSet::new());
static CAUGHT_UP: std::sync::Mutex<Vec<OwnedRoomId>> = std::sync::Mutex::new(Vec::new());
static CATCHES_UP: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// Somebody's devices changed. Whoever lost the one they were in a call with isn't in it any more, see
/// `without_a_device`, and nothing in the chat says so.
pub(crate) fn look_at_calls(client: &Client) {
    let rooms = client.joined_rooms().into_iter();
    let calls = rooms.filter(|room| room.has_active_room_call());
    let calls: Vec<_> = calls.map(|room| room.room_id().to_owned()).collect();
    if !calls.is_empty() {
        CAUGHT_UP.lock().expect("not poisoned").extend(calls);
        CATCHES_UP.notify_one();
    }
}
/// An admin says in the group that they're about to leave it.
const GOES: &str = "io.github.orion2809.goes";
/// For so long that counts, in milliseconds.
const GOES_FOR: u64 = 2 * 60 * 1000;
/// How long to go on trying to leave once the others have heard it.
const LEAVES_FOR: Duration = Duration::from_secs(30);

async fn look_at(room: &Room) -> Value {
    let is_in = matches!(room.state(), RoomState::Joined | RoomState::Invited);
    if !is_in && !is_over(room).await {
        return Value::Null;
    }
    if is_from_blocked(room).await {
        return Value::Null;
    }
    summary(room).await
}

/// An invitation that came, or stayed, although whoever sent it is blocked.
pub(crate) async fn is_from_blocked(room: &Room) -> bool {
    if room.state() != RoomState::Invited {
        return false;
    }
    let from = room.invite_details().await.ok();
    match from.map(|invite| invite.inviter_id) {
        Some(user) => room.client().is_user_ignored(&user).await,
        None => false,
    }
}

/// A chat for two with someone who is blocked.
pub(crate) async fn is_with_blocked(room: &Room) -> bool {
    match other_person(room).await {
        Some(user) => room.client().is_user_ignored(&user).await,
        None => false,
    }
}

/// Of groups with one name, the list says who is in them.
async fn tell_apart(client: &Client, rooms: &mut [Value]) {
    let mut called: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (at, room) in rooms.iter().enumerate() {
        if room["invited"] != true && room["contact"].is_null() {
            let name = looks::fold(room["name"].as_str().unwrap_or_default());
            called.entry(name).or_default().push(at);
        }
    }
    for at in called.into_values().filter(|all| all.len() > 1).flatten() {
        let id = rooms[at]["id"]
            .as_str()
            .and_then(|id| RoomId::parse(id).ok());
        let Some(room) = id.and_then(|id| client.get_room(&id)) else {
            continue;
        };
        let people = room.members_no_sync(RoomMemberships::ACTIVE).await;
        let mut people = people.unwrap_or_default();
        people.retain(|member| member.user_id() != room.own_user_id());
        people.sort_by(|one, other| one.user_id().cmp(other.user_id()));
        let names = people.iter().take(3).map(|member| {
            names::of(&room, member.user_id(), own_name(member))
                .unwrap_or_else(|| member.user_id().localpart().to_owned())
        });
        rooms[at]["with"] = names.collect::<Vec<_>>().into();
    }
}

/// The invitations for which the server is asked next whether anybody is still there, see [`is_left_over`]. A new one a
/// few times, and then seldom: a stranger can send thousands, and all of them are looked at whenever something changes.
pub(crate) fn to_ask_about(invited: &[OwnedRoomId]) -> BTreeSet<OwnedRoomId> {
    /// How often, and when last.
    type Asked = BTreeMap<OwnedRoomId, (u8, Instant)>;
    static ASKED: std::sync::Mutex<Asked> = std::sync::Mutex::new(BTreeMap::new());
    next_to_ask(
        &mut ASKED.lock().expect("not poisoned"),
        invited,
        Instant::now(),
    )
}

fn next_to_ask(
    asked: &mut BTreeMap<OwnedRoomId, (u8, Instant)>,
    invited: &[OwnedRoomId],
    now: Instant,
) -> BTreeSet<OwnedRoomId> {
    const AT_ONCE: usize = 10;
    const SOON: u8 = 4;
    let later = match invited.len() {
        ..=20 => Duration::from_secs(5 * 60),
        _ => Duration::from_secs(6 * 60 * 60),
    };
    if asked.len() > 2 * invited.len() + 100 {
        asked.retain(|room, _| invited.contains(room));
    }
    let known = |room: &OwnedRoomId| asked.get(room).copied();
    let mut next: Vec<_> = invited
        .iter()
        .map(|room| (known(room), room))
        .filter(|(known, _)| {
            known
                .is_none_or(|(often, at)| often < SOON || now.saturating_duration_since(at) > later)
        })
        .collect();
    next.sort_by_key(|(known, _)| *known);
    let next = next.into_iter().take(AT_ONCE);
    let next: BTreeSet<_> = next.map(|(_, room)| room.clone()).collect();
    for room in &next {
        let (often, at) = asked.entry(room.clone()).or_insert((0, now));
        (*often, *at) = (often.saturating_add(1), now);
    }
    next
}

/// An invitation into a chat for two that nobody is in any more: whoever asked has deleted it since, or both had
/// started one, and they went over to this user's. Nobody can take it back, and it leads nowhere.
pub(crate) async fn is_left_over(room: &Room) -> bool {
    if room.state() != RoomState::Invited || !is_direct(room).await {
        return false;
    }
    let ask = get_summary::v1::Request::new(room.room_id().to_owned().into(), Vec::new());
    match room.client().send(ask).await {
        Ok(there) => there.summary.num_joined_members == 0u32.into(),
        // A server with nobody in the chat doesn't know it any more, and says that in different ways.
        Err(error) => {
            tracing::info!("Nobody says who is in a chat: {error}");
            let known = error.client_api_error_kind();
            let asks = !matches!(known, None | Some(ErrorKind::Unrecognized));
            let said = error.as_client_api_error();
            asks && said.is_some_and(|said| [400, 404].contains(&said.status_code.as_u16()))
        }
    }
}

/// One chat that can't be looked at must not keep the news of all others back. It stands in the list
/// as it did, with the number of that look, until this one is done.
async fn look_or(room: &Room, (then, before): &([u64; 2], Value)) -> (Value, Option<[u64; 2]>) {
    let id = room.room_id();
    let as_it_was = || (before.clone(), Some(*then));
    if SLOW.lock().expect("not poisoned").contains(id) {
        return as_it_was();
    }
    let looked = room.clone();
    let mut look = tokio::spawn(async move { Box::pin(look_at(&looked)).await });
    match tokio::time::timeout(LOOKS_FOR, &mut look).await {
        Ok(Ok(chat)) => return (chat, None),
        Ok(Err(_)) => return as_it_was(),
        Err(_) => (),
    }
    let id = id.to_owned();
    SLOW.lock().expect("not poisoned").insert(id.clone());
    tokio::spawn(async move {
        if tokio::time::timeout(GOES_ON, &mut look).await.is_err() {
            look.abort();
        }
        SLOW.lock().expect("not poisoned").remove(&id);
        CAUGHT_UP.lock().expect("not poisoned").push(id);
        CATCHES_UP.notify_one();
    });
    as_it_was()
}

/// How many chats are looked at together, when all are looked at once more.
const LOOKS_AT_ONCE: usize = 4;

/// How each chat stood in the list last, with the number of the look at it. Nothing stands there for
/// one that the list leaves out.
pub(crate) type Listed = BTreeMap<OwnedRoomId, ([u64; 2], Value)>;

/// With `changed`, only these are looked at anew. Each look reads a lot from the disk, and someone with
/// hundreds of chats gets news all the time.
pub(crate) async fn list(
    active: &Active,
    changed: Option<&BTreeSet<OwnedRoomId>>,
) -> Result<Value> {
    // Right after the start nothing is known yet, and every piece of news would look at all of them
    // once more. Whoever comes after the first one goes by what that one found.
    let is_first = || active.listed.lock().expect("not poisoned").is_empty();
    let _turn = match is_first() {
        true => tokio::time::timeout(LOOKS_FOR, active.first_look.lock())
            .await
            .ok(),
        false => None,
    };
    let _turn = _turn.filter(|_| is_first());
    let order = crate::order();
    let mut rooms = active.client.rooms();
    rooms.retain(|room| !room.is_space());
    // An answer that was on its way when a chat was deleted brings it back until it's cleared again.
    let gone = active.deleted_chats().await;
    let before = active.listed.lock().expect("not poisoned").clone();
    let looks = rooms.iter().map(async |room| {
        let id = room.room_id();
        let is_in = matches!(room.state(), RoomState::Joined | RoomState::Invited);
        if !is_in && gone.contains(id) {
            return (Value::Null, None);
        }
        if let Some((_, chat)) = before.get(id)
            && changed.is_some_and(|changed| !changed.contains(id))
        {
            return (chat.clone(), None);
        }
        match before.get(id) {
            Some(before) => look_or(room, before).await,
            None => (Box::pin(look_at(room)).await, None),
        }
    });
    // Each look reads a lot, and only so many reads go on at once. What somebody opens meanwhile would stand
    // behind hundreds of them, so a look at all goes through them a few at a time. Only the first one has to be quick.
    let at_once = if before.is_empty() {
        usize::MAX
    } else {
        LOOKS_AT_ONCE
    };
    let looks: Vec<_> = looks.collect();
    let (mut chats, late): (Vec<_>, Vec<_>) = futures_util::stream::iter(looks)
        .buffered(at_once.min(rooms.len().max(1)))
        .unzip()
        .await;
    let newest = {
        let mut listed = active.listed.lock().expect("not poisoned");
        for ((room, chat), late) in rooms.iter().zip(&mut chats).zip(late) {
            let id = room.room_id();
            let order = late.unwrap_or(order);
            let looked =
                !before.contains_key(id) || changed.is_none_or(|changed| changed.contains(id));
            // Someone else can have looked later, and be done already.
            match listed.get(id) {
                Some((newer, known)) if *newer > order || !looked => *chat = known.clone(),
                _ if !looked => (),
                _ => drop(listed.insert(id.to_owned(), (order, chat.clone()))),
            }
        }
        // It holds what others found meanwhile, so it's newer than any list that is done already,
        // also when it was begun before that one.
        crate::order()
    };
    for (room, chat) in rooms.iter().zip(&mut chats) {
        active.flips.put(room, chat);
        active.reads.take_off(room, chat);
    }
    let mut rooms = chats;
    rooms.retain(|room| !room.is_null());
    rooms.sort_by_key(|room| std::cmp::Reverse(room["at"].as_u64().unwrap_or(0)));
    only_some_invitations(&mut rooms);
    tell_apart(&active.client, &mut rooms).await;
    let comes = rooms.is_empty() && !has_list_come(&active.client).await;
    Ok(json!({ "rooms": rooms, "order": newest, "comes": comes }))
}

/// Anybody with an account can send thousands of them, and the whole list goes out at every change. The next ones come
/// up as these are answered. Those of people with whom the user has a chat always have room.
fn only_some_invitations(rooms: &mut Vec<Value>) {
    /// Of one person. One more than the screen shows, so that it knows that there are more.
    const OF_ONE: usize = 4;
    const OF_ALL: usize = 60;
    let (mut of, mut all) = (HashMap::<String, usize>::new(), 0);
    let chats = rooms.iter().filter(|room| room["invited"] != true);
    let contacts = chats.filter_map(|room| Some(room["contact"].as_str()?.to_owned()));
    let contacts: HashSet<_> = contacts.collect();
    rooms.retain(|room| {
        if room["invited"] != true {
            return true;
        }
        let who = room["inviter"]["user_id"].as_str().unwrap_or_default();
        let of = of.entry(who.to_owned()).or_default();
        *of += 1;
        if contacts.contains(who) {
            return *of <= OF_ONE;
        }
        all += usize::from(*of <= OF_ONE);
        *of <= OF_ONE && all <= OF_ALL
    });
}

/// The server takes a name of 60,000 letters. No name in the app is that long.
fn shortened(name: String) -> String {
    const LONGEST: usize = 255;
    match name.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name,
    }
}

/// Whether this user is in a chat that they belong to as well, or were asked into. Nobody gets there by themselves.
pub(crate) async fn shares_a_chat(client: &Client, user: &UserId) -> bool {
    for room in client.joined_rooms() {
        // A device that has just signed in doesn't have the lists of who is in each chat yet.
        if other_person(&room).await.as_deref() == Some(user) || let_in::is_known(&room, user).await
        {
            return true;
        }
        let member = room.get_member_no_sync(user).await.ok().flatten();
        if member.is_some_and(|one| {
            [MembershipState::Join, MembershipState::Invite].contains(one.membership())
        }) {
            return true;
        }
    }
    false
}

/// What speaks against a question to them: their app shows none from somebody with whom they have no chat.
pub(crate) async fn is_in_no_chat_with(client: &Client, user: &UserId) -> Option<&'static str> {
    let (mut is_asked, mut is_gone) = (false, false);
    for room in client.joined_rooms() {
        match room.get_member_no_sync(user).await.ok().flatten() {
            Some(one) => match one.membership() {
                MembershipState::Join => return None,
                MembershipState::Invite => is_asked = true,
                _ => is_gone = true,
            },
            // It isn't known here yet who is in it. Then it's tried.
            None if !room.are_members_synced() => return None,
            None => (),
        }
    }
    match (is_asked, is_gone) {
        (true, _) => Some("They have to accept your invitation first."),
        (_, true) => Some("They’re in no chat with you any more. Start a new one first."),
        _ => None,
    }
}

/// Whether the server has nothing more to say about a chat that this user was in, or says itself that they
/// went. It only tells once of that, and the answer can get lost with the connection.
pub(crate) async fn is_shut_out(room: &Room) -> bool {
    let ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        StateEventType::RoomMember,
        room.own_user_id().to_string(),
    );
    match room.client().send(ask).await {
        Ok(answer) => {
            let said = answer.event_or_content.get();
            let said = serde_json::from_str::<Value>(said).unwrap_or_default();
            ["leave", "ban"]
                .iter()
                .any(|one| said["membership"] == *one)
        }
        Err(error) => matches!(
            error.client_api_error_kind(),
            Some(ErrorKind::Forbidden | ErrorKind::NotFound)
        ),
    }
}

/// Whether an invitation that still stands here was accepted on another device. Then it's a chat here
/// too from now on. An answer to it can't be undone, so the server has to say it.
pub(crate) async fn accepted_elsewhere(room: &Room) -> Result<bool> {
    let there = room
        .client()
        .send(joined_rooms::v3::Request::new())
        .await?
        .joined_rooms;
    let joined = there.iter().any(|one| one == room.room_id());
    if joined && room.state() == RoomState::Invited {
        room.joined_elsewhere().await?;
    }
    Ok(joined)
}

pub(crate) async fn was_only_an_invitation(room: &Room) -> bool {
    let last = std::ops::Deref::deref(room).latest_event();
    matches!(last, BaseLatest::RemoteInvite { .. }) || was_taken_back(room).await
}

/// Whoever asked this person to come has taken that back.
async fn was_taken_back(room: &Room) -> bool {
    let own = room.own_user_id().as_str();
    let own = room.get_state_event(StateEventType::RoomMember, own).await;
    let Ok(Some(RawAnySyncOrStrippedState::Sync(own))) = own else {
        return false;
    };
    let unsigned = own.get_field::<Value>("unsigned").ok().flatten();
    let content = own.get_field::<Value>("content").ok().flatten();
    content.is_some_and(|content| content["membership"] == "leave")
        && unsigned.is_some_and(|unsigned| unsigned["prev_content"]["membership"] == "invite")
}

/// Whether this user isn't in a chat any more that has something to read. What was said until then is
/// on this device, perhaps nowhere else, so the chat stays until the user deletes it.
pub(crate) async fn is_over(room: &Room) -> bool {
    if !matches!(room.state(), RoomState::Left | RoomState::Banned) {
        return false;
    }
    // Without a message there's nothing to read, as in an invitation that was taken back. The server
    // can send one for a chat that is there already.
    // What others wrote meanwhile can come with it, and was never for this person.
    if was_taken_back(room).await {
        return crate::gone::has_own(room).await;
    }
    let last = std::ops::Deref::deref(room).latest_event();
    !matches!(last, BaseLatest::None | BaseLatest::RemoteInvite { .. })
        || crate::gone::has_messages(room).await
}

/// Nobody could write to them there, nor see what they write.
async fn must_not_be_blocked(client: &Client, user: &UserId) -> Result<()> {
    if client.is_user_ignored(user).await {
        return Err(Error::new(
            "contact_blocked",
            format!("You blocked {user}. Unblock them in Settings first."),
        ));
    }
    Ok(())
}

async fn summary(room: &Room) -> Value {
    let invited = room.state() == RoomState::Invited;
    let over = !invited && room.state() != RoomState::Joined;
    let (preview, at) = long("the last words of a chat", Box::pin(preview(room))).await;
    let quiet = preview.is_null() && room.latest_event_timestamp().is_none();
    let tags = long("the tags of a chat", room.tags())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let is_dm = long("whether a chat is for two", is_direct(room)).await;
    let whom = long("the other person", other_person(room)).await;
    let blocked = match &whom {
        Some(whom) => {
            long("whether someone is blocked", async {
                room.client().is_user_ignored(whom).await
            })
            .await
        }
        None => false,
    };
    // Whoever is blocked can still bring somebody else in, and it would look like a group to write to.
    let is_dm = is_dm || blocked;
    let contact = whom.filter(|_| is_dm);
    let inviter = if invited {
        room.invite_details().await.ok().map(|details| {
            json!({
                "user_id": &details.inviter_id,
                "name": names::of(
                    room,
                    &details.inviter_id,
                    Some(match &details.inviter {
                        Some(inviter) => inviter.name(),
                        None => details.inviter_id.as_str(),
                    }),
                ),
            })
        })
    } else {
        None
    };
    let muted = aside::is_muted(room);

    let left = match &contact {
        Some(contact) if !invited && !over => {
            long("whether someone has left", has_left(room, contact)).await
        }
        _ => false,
    };

    // Nobody is called to a chat that they've blocked.
    let silent = over || blocked;
    let missed = !silent && is_missed_call(room, &preview, at).await;
    let mentions = if silent {
        0
    } else {
        room.num_unread_mentions() + u64::from(missed)
    };

    let name = long("the name of a chat", name(room)).await;
    let own = room.own_user_id();
    let twin = looks::passes_for_more(&name)
        || contact.as_ref().is_some_and(|contact| {
            if !invited {
                names::note_contact(own, contact, &name);
            }
            names::is_of_somebody_else(own, contact, &name)
        });

    json!({
        "id": room.room_id(),
        "name": name,
        "twin": twin,
        "avatar": long("the picture of a chat", avatar(room, contact.as_deref())).await,
        "left": left,
        "blocked": blocked,
        "direct": is_dm,
        "contact": contact,
        "invited": invited,
        "over": over,
        "inviter": inviter,
        "encrypted": room.encryption_state().is_encrypted(),
        // The server takes no word any more on what was read in a chat that is over.
        "unread": if silent { 0 } else { room.num_unread_messages() },
        "mentions": mentions,
        // That one counts as a mention, and isn't one.
        "missed": missed,
        "marked_unread": !over && room.is_marked_unread(),
        "pinned": tags.contains_key(&TagName::Favorite),
        "archived": aside::is(room, What::Archived),
        "muted": muted,
        "in_call": !silent && long("who is in a call", Box::pin(crate::calls::goes_on(room))).await,
        "people": room.active_members_count(),
        "preview": preview,
        "at": at.map(crate::disappearing::sane),
        "quiet": quiet,
    })
}

/// Whether the last thing in a chat is a call that nobody here has seen. It isn't one of the unread
/// messages.
async fn is_missed_call(room: &Room, preview: &Value, at: Option<u64>) -> bool {
    // The chat can stand further up than the call, because of something that has disappeared since.
    let at = preview["said"].as_u64().or(at);
    let declined = preview["content"]["declined_by"].as_array();
    preview["content"]["kind"] == "call"
        && preview["own"] != true
        && !declined.is_some_and(|all| all.iter().any(|user| *user == *room.own_user_id().as_str()))
        && is_after_what_was_read(room, at).await
        && !crate::calls::was_in_one_since(room, at.unwrap_or_default()).await
}

pub(crate) async fn has_missed_call(room: &Room) -> bool {
    let (preview, at) = preview(room).await;
    is_missed_call(room, &preview, at).await
}

async fn is_after_what_was_read(room: &Room, at: Option<u64>) -> bool {
    let Some(last) = room.read_receipts().latest_active else {
        return true;
    };
    let read = crate::disappearing::on_this_device(room, &last.event_id).await;
    let read = read.and_then(|event| event.timestamp().map(|at| at.get().into()));
    read.zip(at).is_none_or(|(read, at): (u64, u64)| read < at)
}

pub(crate) async fn name(room: &Room) -> String {
    shortened(whole_name(room).await)
}

async fn whole_name(room: &Room) -> String {
    // A chat for two has the name of the other person. The app gives it no other, and one that stands on
    // the server could be somebody else's.
    if let Some(contact) = other_person(room).await
        && (is_for_two(room).await || room.client().is_user_ignored(&contact).await)
    {
        if let Some(name) = names::of(room, &contact, None) {
            return name;
        }
        if room.name().is_some_and(|name| !name.is_empty()) {
            let member = room.get_member_no_sync(&contact).await.ok().flatten();
            let name = member.as_ref().and_then(own_name).map(ToOwned::to_owned);
            return name.unwrap_or_else(|| contact.to_string());
        }
    }
    if let Some(name) = let_in::name(room).await
        && other_person(room).await.is_none()
    {
        return name;
    }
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

/// Chats that somebody looks at before all of the people in them are known.
static INCOMPLETE: std::sync::Mutex<BTreeSet<OwnedRoomId>> = std::sync::Mutex::new(BTreeSet::new());

struct WaitsForAll(OwnedRoomId);

impl Drop for WaitsForAll {
    fn drop(&mut self) {
        INCOMPLETE.lock().expect("not poisoned").remove(&self.0);
    }
}

impl Engine {
    /// The page asks again when it hears of it.
    fn say_when_all_are_known(&self, active: &Arc<Active>, room: &Room) {
        let id = room.room_id().to_owned();
        if !INCOMPLETE.lock().expect("not poisoned").insert(id.clone()) {
            return;
        }
        let (engine, account, room) = (self.clone(), Arc::downgrade(active), room.clone());
        // Also when the app locks meanwhile, and this ends in the middle.
        let waits = WaitsForAll(id);
        active.spawn(async move {
            let _waits = waits;
            // With a connection it's here in a moment, and without one nobody can do anything.
            for wait in [1, 2, 4, 8, 15, 30, 60, 60, 60, 120, 120, 300, 300, 600] {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                if account.strong_count() == 0 || room.state() != RoomState::Joined {
                    break;
                }
                let asked = tokio::time::timeout(Duration::from_secs(60), room.sync_members());
                if room.are_members_synced() || matches!(asked.await, Ok(Ok(()))) {
                    engine.emit("trust.identities", json!({ "people": [] }));
                    break;
                }
            }
        });
    }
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

/// The same for whoever only looks. A server that refuses the list could keep a warning away with that.
pub(crate) async fn members_to_look_at(room: &Room) -> Result<Vec<RoomMember>> {
    match members(room).await {
        Ok(all) => Ok(all),
        Err(error) => {
            tracing::warn!("The server doesn't say who is in a chat: {error}");
            Ok(room.members_no_sync(RoomMemberships::ACTIVE).await?)
        }
    }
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
                // The server says no more of a chat that was left on another device. What is known of
                // it here is enough to look at it and to delete it.
                let is_in = matches!(room.state(), RoomState::Joined | RoomState::Invited);
                if is_in && !error.is_for_now() {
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

/// The people have said how long messages stay, and only the server's own setting is missing.
async fn say_how_long(room: Room, seconds: u64) {
    for wait in [2, 5, 10, 30, 60, 300, 900] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        // Somebody can have set it anew meanwhile.
        if timer::said(&room)
            .await
            .ok()
            .flatten()
            .is_none_or(|said| !said.is(seconds))
        {
            return;
        }
        let said = room.send_state_event_raw(DISAPPEARING, "", json!({ "seconds": seconds }));
        match crate::error::soon(said).await {
            Err(error) if error.is_for_now() => (),
            _ => return,
        }
    }
}

/// Two devices can set it at the same moment. The one counts that was signed last, and the server can have got the
/// other one last, which counts as well if it's shorter.
async fn time_it_as_signed(room: Room, seconds: u64) {
    for wait in [6, 30, 300] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let event = disappearing_event(&room).await;
        let there = event.as_ref().map(setting);
        // The word of whoever set a newer one may not be here yet.
        if let (Some(event), Some(there)) = (&event, &there)
            && matches!(timer::is_behind(&room, there).await, Ok(true))
        {
            let id = event["event_id"].as_str();
            let Some(id) = id.and_then(|id| EventId::parse(id).ok()) else {
                continue;
            };
            match timer::catch_up(&room, &id).await {
                Ok(Some(_)) => (),
                // Its key can be late. Until then somebody else set it after this, as far as anybody knows.
                Ok(None) => continue,
                Err(error) => {
                    tracing::info!("Who set how long messages stay isn't here: {error}");
                    continue;
                }
            }
        }
        if !matches!(timer::said(&room).await, Ok(Some(said)) if said.is(seconds)) {
            return;
        }
        if there.and_then(|there| there.seconds).unwrap_or(0) != seconds {
            let content = json!({ "seconds": seconds });
            let said = room.send_state_event_raw(DISAPPEARING, "", content);
            if let Err(error) = crate::error::soon(said).await {
                tracing::info!("The server keeps another time for messages: {error}");
            }
        }
    }
}

/// Two people can give a group a name at the same moment. In the group the one counts that was signed last, and
/// whoever is asked into it reads the one that the server got last.
async fn name_it_as_signed(room: Room) {
    for wait in [6, 30] {
        let Some(name) = let_in::name(&room).await else {
            return;
        };
        tokio::time::sleep(Duration::from_secs(wait)).await;
        // The other name counts, or a newer one. Whoever gave it says it to the server.
        if let_in::name(&room).await.as_ref() != Some(&name) {
            return;
        }
        if room.name().is_some_and(|there| there.trim() != name)
            && let Err(error) = crate::error::soon(room.set_name(name.clone())).await
        {
            tracing::info!("The server keeps another name for a group: {error}");
            continue;
        }
        if let Err(error) = let_in::is_there(&room, Look::Name, Some(&name)).await {
            tracing::warn!("A group's new name is said once more: {error}");
        }
    }
}

/// The people said how long messages stay, and the app was closed before the server heard of it. They go by what was
/// said. But no note in the chat says it, and whoever comes new begins with the server's older one.
pub(crate) async fn time_as_signed_everywhere(account: Weak<Active>) {
    let Some(rooms) = account.upgrade().map(|active| active.client.joined_rooms()) else {
        return;
    };
    for room in rooms {
        if account.strong_count() == 0 {
            return;
        }
        if timer::is_ahead(&room).await.is_none() {
            continue;
        }
        // Another device of this user can have set it, and isn't believed yet.
        if crate::devices::is_any_unclear(&room.client())
            .await
            .unwrap_or(true)
        {
            return;
        }
        // The news of the last minute can still be on its way, and another admin can be about to say the same.
        let wait = rand::random_range(5..20);
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let Some(seconds) = timer::is_ahead(&room).await else {
            continue;
        };
        let said = room.send_state_event_raw(DISAPPEARING, "", json!({ "seconds": seconds }));
        if let Err(error) = crate::error::soon(said).await {
            tracing::info!("The server keeps another time for messages: {error}");
        }
    }
}

/// A group that was renamed without a connection, and the app was closed before the server heard of it. Those who are
/// in the group read the right name. Whoever is asked into it would read the old one.
pub(crate) async fn name_as_signed_everywhere(engine: &Engine, account: Weak<Active>) {
    let Some(rooms) = account.upgrade().map(|active| active.client.joined_rooms()) else {
        return;
    };
    for room in rooms {
        if account.strong_count() == 0 {
            return;
        }
        let mut is_waiting = false;
        for look in [Look::Name, Look::Picture] {
            if let Some(active) = account.upgrade()
                && let Err(error) = sign_what_was_wanted(engine, &active, &room, look).await
            {
                tracing::warn!("A group's new look isn't signed yet: {error}");
                // Until it is, the old one doesn't go to the server.
                is_waiting = true;
            }
            if let_in::is_waiting(&room, look).await
                && let Some(active) = account.upgrade()
            {
                is_waiting |= look == Look::Name;
                let says = let_in::says(&room, look).await;
                engine.say_it_later(&active, &room, look, says, None);
            }
        }
        let Some(name) = let_in::name(&room).await.filter(|_| !is_waiting) else {
            continue;
        };
        if room.name().is_some_and(|there| there.trim() == name)
            || other_person(&room).await.is_some()
            || !let_in::may_set(&room, room.own_user_id(), StateEventType::RoomName).await
        {
            continue;
        }
        // Another device of this user can have renamed it, and isn't believed yet.
        if crate::devices::is_any_unclear(&room.client())
            .await
            .unwrap_or(true)
        {
            return;
        }
        // The news of the last minute can still be on its way, and another admin can be about to say the same.
        let wait = rand::random_range(5..20);
        tokio::time::sleep(Duration::from_secs(wait)).await;
        if let_in::name(&room).await.as_ref() != Some(&name)
            || room.name().is_some_and(|there| there.trim() == name)
        {
            continue;
        }
        if let Err(error) = crate::error::soon(room.set_name(name)).await {
            tracing::info!("The server keeps another name for a group: {error}");
        }
    }
}

/// What somebody called a group, or its picture, while the server hasn't answered to that.
#[derive(Serialize, Deserialize)]
struct Wanted {
    says: Picture,
    press: let_in::Press,
}

fn wanted(room: &Room, look: Look) -> Vec<u8> {
    let what = match look {
        Look::Name => "name",
        Look::Picture => "picture",
    };
    format!("nacre.wanted.{what}.{}", room.room_id()).into_bytes()
}

/// Written down before the server hears it. Without that it's only undone if the app ends at the wrong moment.
async fn want(room: &Room, look: Look, says: &Picture, press: &let_in::Press) {
    let this = json!({ "says": says, "press": press }).to_string();
    let client = room.client();
    let store = client.state_store();
    let saved = store
        .set_custom_value(&wanted(room, look), this.into_bytes())
        .await;
    if let Err(error) = saved {
        tracing::warn!("A group's new look isn't written down: {error}");
    }
}

pub(crate) async fn wants_nothing_more(room: &Room) {
    for look in [Look::Name, Look::Picture] {
        wants_no_more(room, look).await;
    }
}

async fn wants_no_more(room: &Room, look: Look) {
    let client = room.client();
    let store = client.state_store();
    if let Err(error) = store.remove_custom_value(&wanted(room, look)).await {
        tracing::warn!("A group's new look is signed once more: {error}");
    }
}

/// The person reads that it wasn't done. If the app locked at that moment, it goes on after that.
async fn heard_no(room: &Room, look: Look) {
    if !room.client().has_ended() {
        wants_no_more(room, look).await;
    }
}

/// The app ended while the server was asked for a new name or picture. It may have it, and nobody has signed it.
async fn sign_what_was_wanted(
    engine: &Engine,
    active: &Arc<Active>,
    room: &Room,
    look: Look,
) -> Result<()> {
    let client = room.client();
    let store = client.state_store();
    let Some(saved) = store.get_custom_value(&wanted(room, look)).await? else {
        return Ok(());
    };
    let what = match look {
        Look::Name => StateEventType::RoomName,
        Look::Picture => StateEventType::RoomAvatar,
    };
    if let Ok(Wanted { says, press }) = serde_json::from_slice(&saved)
        && other_person(room).await.is_none()
    {
        if !let_in::may_set(room, room.own_user_id(), what).await {
            // Somebody took the role away meanwhile. The person has read nothing of it.
            engine.emit(not_done(look), json!({ "name": let_in::name(room).await }));
            return forget_this(room, look, &saved).await;
        }
        match look {
            Look::Name => let_in::call_it(room, &says.url, false, &press).await?,
            Look::Picture => let_in::picture_it(room, says, false, &press).await?,
        }
        if let Err(error) = let_in::tell(room).await {
            tracing::info!("The others hear of a group's new look later: {error}");
            let_in::tell_later(active, room);
        }
    }
    forget_this(room, look, &saved).await
}

/// All that took a while, and the person can have pressed again since.
async fn forget_this(room: &Room, look: Look, saved: &[u8]) -> Result<()> {
    let client = room.client();
    let key = wanted(room, look);
    if client
        .state_store()
        .get_custom_value(&key)
        .await?
        .as_deref()
        == Some(saved)
    {
        wants_no_more(room, look).await;
    }
    Ok(())
}

fn not_done(look: Look) -> &'static str {
    match look {
        Look::Name => "rooms.not_named",
        Look::Picture => "rooms.not_pictured",
    }
}

/// A new picture of a group, or none, that the server didn't answer to can be said again if this user may give it one.
async fn may_be_later(room: &Room, group: bool, error: Error) -> Result<()> {
    let may = || let_in::may_set(room, room.own_user_id(), StateEventType::RoomAvatar);
    if group && error.is_for_now() && may().await {
        return Ok(());
    }
    heard_no(room, Look::Picture).await;
    Err(error)
}

impl Engine {
    /// The server didn't answer to a group's new name. As with how long messages stay, it's said again until the server
    /// has it: that answer can have got lost, and whoever is asked into the group later reads what the server has.
    fn say_it_later(
        &self,
        active: &Arc<Active>,
        room: &Room,
        look: Look,
        says: Option<String>,
        info: Option<ImageInfo>,
    ) {
        // Only the last one goes on for each.
        type Turns = HashMap<(OwnedUserId, OwnedRoomId, bool), u64>;
        static TURNS: LazyLock<std::sync::Mutex<Turns>> = LazyLock::new(Default::default);
        let place = (
            room.own_user_id().to_owned(),
            room.room_id().to_owned(),
            look == Look::Name,
        );
        let turn = {
            let mut turns = TURNS.lock().expect("not poisoned");
            let turn = turns.entry(place.clone()).or_default();
            *turn += 1;
            *turn
        };
        let is_last = move || TURNS.lock().expect("not poisoned").get(&place) == Some(&turn);
        let (engine, account, room) = (self.clone(), Arc::downgrade(active), room.clone());
        active.spawn(async move {
            for wait in [2, 5, 10, 30, 60, 300]
                .into_iter()
                .chain(std::iter::repeat(900))
            {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                if !is_last()
                    || account.strong_count() == 0
                    || room.state() != RoomState::Joined
                    || !let_in::is_waiting(&room, look).await
                    || let_in::says(&room, look).await != says
                {
                    return;
                }
                let told = match (look, &says) {
                    (Look::Name, name) => {
                        let name = name.clone().unwrap_or_default();
                        crate::error::soon(room.set_name(name)).await.map(drop)
                    }
                    (Look::Picture, Some(url)) => {
                        let url = url.as_str().into();
                        let told = room.set_avatar_url(url, info.clone());
                        crate::error::soon(told).await.map(drop)
                    }
                    (Look::Picture, None) => {
                        crate::error::soon(room.remove_avatar()).await.map(drop)
                    }
                };
                let Err(error) = told else {
                    if let Err(error) = let_in::is_there(&room, look, says.as_deref()).await {
                        tracing::warn!("A group's new look is said once more: {error}");
                    }
                    return;
                };
                if error.is_for_now() {
                    continue;
                }
                if error.code != "forbidden" {
                    return;
                }
                // Somebody took the role away meanwhile. The others don't count it, and here it would stand for good.
                // The news of who did it, and of what else happened, comes at the same time.
                tokio::time::sleep(let_in::NEWS).await;
                match let_in::not_taken(&room, look, says.as_deref()).await {
                    Ok(Some(true)) => (),
                    Ok(Some(false)) => continue,
                    Ok(None) => return,
                    Err(error) => {
                        tracing::warn!("A group has a look that only this device knows: {error}");
                        return;
                    }
                }
                if let Err(error) = let_in::tell(&room).await {
                    tracing::info!("The user's other devices hear of it later: {error}");
                    if let Some(active) = account.upgrade() {
                        let_in::tell_later(&active, &room);
                    }
                }
                // Not what only the server calls it.
                let name = let_in::name(&room).await;
                engine.emit(not_done(look), json!({ "name": name }));
                if let Some(active) = account.upgrade()
                    && let Ok(list) = room_list(&active).await
                {
                    engine.emit("rooms.list", list);
                }
                return;
            }
        });
    }
}

const FOR_TWO: &str = "nacre.for_two.";
/// Before the name of somebody whom only the server's list said it.
const SHOWN: &str = "~";

/// Remember whom this chat is with, now that something is sent to it. Later
/// the server can't make a group of it, or put someone else in their place.
///
/// `shown` is who it was when everything was looked at. By now the server may say something else.
pub(crate) async fn remember_contact(room: &Room, shown: Option<OwnedUserId>) -> Result<()> {
    match (remembered(room).await?, shown) {
        (Some(_), _) => Ok(()),
        // Only the server's list said so.
        (None, Some(contact)) => remember(room, &format!("{SHOWN}{contact}")).await,
        (None, None) => is_a_group(room).await,
    }
}

/// Returns whether it's a chat for two, as far as this device knows.
pub(crate) async fn note_if_for_two(room: &Room) -> Result<bool> {
    Ok(match remembered(room).await? {
        Some(Known::Group) => false,
        Some(_) => true,
        None => match contact(room) {
            Some(contact) if !let_in::knows_people(room).await? => {
                remember(room, &format!("{SHOWN}{contact}")).await?;
                true
            }
            _ => false,
        },
    })
}

/// Remember that this isn't a chat for two. The server could say later that it's one, with somebody of
/// its own, and then nobody would ask any more who let them in.
async fn is_a_group(room: &Room) -> Result<()> {
    remember(room, "").await
}

/// The same when this device knows it by itself, because the chat was started or accepted here. The
/// server could keep the list of such chats back, and then nobody would look who else is in it.
async fn is_with(room: &Room, contact: &UserId) -> Result<()> {
    remember(room, contact.as_str()).await
}

/// What another device of this user should know about it: whom a chat for two is with, and nobody for a group.
pub(crate) async fn known_with(room: &Room) -> Result<Option<String>> {
    Ok(match remembered(room).await? {
        Some(Known::ForTwo(contact)) => Some(contact.into()),
        Some(Known::Group) => Some(String::new()),
        Some(Known::Shown(_)) | None => None,
    })
}

/// A device that has just come has only the server's list to go by, and another one knows better. What this
/// one knows by itself stands.
pub(crate) async fn hear_with(client: &Client, room: &RoomId, with: &str) -> Result<()> {
    if !with.is_empty() && UserId::parse(with).is_err() {
        return Ok(());
    }
    let _turn = WITH_TURN.lock().await;
    if matches!(
        remembered_of(client, room).await?,
        None | Some(Known::Shown(_))
    ) {
        write_down(client, room, with).await?;
    }
    Ok(())
}

async fn write_down(client: &Client, room: &RoomId, with: &str) -> Result<()> {
    let key = format!("{FOR_TWO}{room}");
    let store = client.state_store();
    store
        .set_custom_value(key.as_bytes(), with.as_bytes().to_vec())
        .await?;
    Ok(())
}

/// From the look at what is known to the new word, or the worse one of two could be the last.
static WITH_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn remember(room: &Room, with: &str) -> Result<()> {
    let _turn = WITH_TURN.lock().await;
    match remembered(room).await? {
        None => write_down(&room.client(), room.room_id(), with).await,
        // It's known here by itself from now on.
        Some(Known::Shown(_)) if !with.starts_with(SHOWN) => {
            write_down(&room.client(), room.room_id(), with).await
        }
        _ => Ok(()),
    }
}

/// That chat is deleted. Whoever is asked to it again says anew whom it's with.
pub(crate) async fn forget_contact(client: &Client, room: &RoomId) -> Result<()> {
    let key = format!("{FOR_TWO}{room}");
    client
        .state_store()
        .remove_custom_value(key.as_bytes())
        .await?;
    Ok(())
}

enum Known {
    ForTwo(OwnedUserId),
    /// The same, but only the server's list said so then.
    Shown(OwnedUserId),
    Group,
}

/// What this device wrote down about whom the chat is with.
async fn remembered(room: &Room) -> Result<Option<Known>> {
    remembered_of(&room.client(), room.room_id()).await
}

async fn remembered_of(client: &Client, room: &RoomId) -> Result<Option<Known>> {
    let key = format!("{FOR_TWO}{room}");
    let saved = client
        .state_store()
        .get_custom_value(key.as_bytes())
        .await?;
    Ok(saved
        .and_then(|saved| String::from_utf8(saved).ok())
        .and_then(|saved| match &*saved {
            "" => Some(Known::Group),
            contact => match contact.strip_prefix(SHOWN) {
                Some(shown) => UserId::parse(shown).ok().map(Known::Shown),
                None => UserId::parse(contact).ok().map(Known::ForTwo),
            },
        }))
}

/// The other person of a chat for two. The server's word on it counts only for a chat of which this
/// device knows nothing yet.
pub(crate) async fn with_whom(room: &Room) -> Result<Option<OwnedUserId>> {
    let shown = match remembered(room).await? {
        Some(Known::ForTwo(contact)) => return Ok(Some(contact)),
        Some(Known::Group) => return Ok(None),
        Some(Known::Shown(contact)) => Some(contact),
        None => contact(room),
    };
    // Of a group this device knows who belongs in it, and of a chat for two nobody says so.
    match shown {
        Some(_) if let_in::knows_people(room).await? => Ok(None),
        shown => Ok(shown),
    }
}

/// The other person of a chat for two.
pub(crate) async fn other_person(room: &Room) -> Option<OwnedUserId> {
    with_whom(room).await.unwrap_or_else(|error| {
        tracing::warn!("Nobody can say whom a chat is with: {error}");
        contact(room)
    })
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
///
/// If the device can't look that up right now, it's an error, or they would seem to be alone.
pub(crate) async fn intruders(room: &Room) -> Result<Vec<OwnedUserId>> {
    let Some(contact) = with_whom(room).await? else {
        return Ok(Vec::new());
    };
    let members = room.members_no_sync(RoomMemberships::ACTIVE).await?;
    let others = members.iter().map(|member| member.user_id());
    Ok(others
        .filter(|user| *user != contact && *user != room.own_user_id())
        .map(ToOwned::to_owned)
        .collect())
}

async fn is_for_two(room: &Room) -> bool {
    intruders(room).await.is_ok_and(|all| all.is_empty())
}

/// Who is in this group, or invited to it, and wasn't yet when this message was sent. They don't have
/// its words, and a change of it would bring them.
pub(crate) async fn came_after(
    room: &Room,
    message: &matrix_sdk::ruma::EventId,
    // Before it's asked once more, right before it goes out.
    soon: bool,
) -> Result<Vec<OwnedUserId>> {
    if is_direct(room).await {
        return Ok(vec![]);
    }
    let Some(message) = crate::disappearing::here_for_sure(room, message).await? else {
        return Ok(vec![]);
    };
    // By the clock of this device until the server has given the message back.
    let sent: u64 = message.timestamp().map_or(0, |at| at.get().into());
    let people = match soon {
        true => members_soon(room).await?,
        false => members(room).await?,
    };
    // All these times and the order of the chat are the server's. Whoever let somebody in signed when that was.
    let written = crate::gone::written_at(&message).unwrap_or(sent);
    let let_in = let_in::all_let_in_at(room).await;
    let mut signed = BTreeSet::new();
    for member in people
        .iter()
        .filter(|one| one.user_id() != room.own_user_id())
    {
        let at = let_in.get(member.user_id()).copied().unwrap_or(0);
        if at > written.saturating_add(CLOCKS_DIFFER) {
            signed.insert(member.user_id().to_owned());
        }
    }
    let people = people.into_iter();
    let newer: BTreeMap<OwnedUserId, u64> = people
        .filter(|member| member.user_id() != room.own_user_id())
        .filter_map(|member| {
            let came: u64 = member.event().origin_server_ts()?.get().into();
            Some((member.user_id().to_owned(), came))
        })
        .filter(|(_, came)| came.saturating_add(CLOCKS_DIFFER) > sent)
        .collect();
    let client = room.client();
    let Some(cache) = client.event_cache().filter(|_| !newer.is_empty()) else {
        return Ok(signed.into_iter().collect());
    };
    let mut came = Vec::new();
    // The list of people is newer than the chat for a moment, when both just came.
    for wait in [0, 300, 1000] {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        // These are in the order of the chat.
        let events = cache.newest_events(room.room_id(), NEWEST).await;
        let mut events = events.map_err(crate::disappearing::internal)?;
        let place = events
            .iter()
            .position(|event| event.event_id() == message.event_id());
        if place.is_none() {
            // And these aren't. A message this old didn't come at the same moment as somebody.
            // Only the news about people count, and a large group has far more than those.
            let all = cache
                .stored_events_of_type(room.room_id(), "m.room.member")
                .await;
            events = all.map_err(crate::disappearing::internal)?;
            events.sort_by_key(|event| event.timestamp());
        }
        let events = events.iter().map(|event| {
            let at = event.timestamp().map_or(0, |at| at.get().into());
            let json = event.raw().deserialize_as_unchecked();
            (at, json.unwrap_or_default())
        });
        let is_settled;
        (came, is_settled) = who_came(&newer, sent, place, events);
        if is_settled {
            break;
        }
    }
    signed.extend(came);
    Ok(signed.into_iter().collect())
}

/// More than this isn't between the clock of this device and the server's, in milliseconds. It's known
/// to about a second.
const CLOCKS_DIFFER: u64 = 5_000;
/// Among so many of the newest events a message is looked for.
const NEWEST: usize = 500;

/// Which of these people came after a message. `newer` says when the server gives as the time of the
/// last news about them, `sent` when it was sent, and `place` where it stands among the events of the
/// chat. Also whether all the news are here.
///
/// The order in the chat counts, because clocks differ a little.
fn who_came(
    newer: &BTreeMap<OwnedUserId, u64>,
    sent: u64,
    place: Option<usize>,
    events: impl Iterator<Item = (u64, Value)>,
) -> (Vec<OwnedUserId>, bool) {
    // They could just as well have changed their name since. The first thing that happened after the
    // message says what they were before.
    let mut first: BTreeMap<String, Option<String>> = BTreeMap::new();
    // Who was there or invited before the message, as far as that's here. What came in the time of a gap
    // is missing here together with everything else.
    let mut before: BTreeMap<String, String> = BTreeMap::new();
    for (index, (at, event)) in events.enumerate() {
        let (Some(user), true) = (
            event["state_key"].as_str(),
            event["type"] == "m.room.member",
        ) else {
            continue;
        };
        if place.map_or(at > sent, |place| index > place) {
            let was = event["unsigned"]["prev_content"]["membership"].as_str();
            let was = was.map(ToOwned::to_owned);
            first.entry(user.to_owned()).or_insert(was);
        } else if let Some(membership) = event["content"]["membership"].as_str() {
            before.insert(user.to_owned(), membership.to_owned());
        }
    }
    let soon = sent.saturating_add(CLOCKS_DIFFER);
    let is_settled = newer.iter().all(|(user, came)| {
        first.contains_key(user.as_str()) || before.contains_key(user.as_str()) && *came <= soon
    });
    let came = newer.iter().filter(|(user, came)| {
        let was_here = before.get(user.as_str()).map(String::as_str);
        match first.get(user.as_str()) {
            Some(was) => match was.as_deref().or(was_here) {
                Some("join") => false,
                Some("invite") => was_here != Some("invite"),
                _ => true,
            },
            // Nothing happened to them since, unless the news of it isn't here yet.
            None if matches!(was_here, Some("join" | "invite")) => **came > soon,
            None => **came > sent,
        }
    });
    (came.map(|(user, _)| user.clone()).collect(), is_settled)
}

/// Whether this is a chat for two, and only two are in it. The server's word on it counts until
/// something was sent there, see `remember_contact`.
pub(crate) async fn is_direct(room: &Room) -> bool {
    if matches!(remembered(room).await, Ok(Some(Known::Group))) {
        return false;
    }
    let known = other_person(room).await.is_some() || room.is_direct().await.unwrap_or(false);
    known && is_for_two(room).await
}

async fn avatar(room: &Room, contact: Option<&UserId>) -> Option<String> {
    let of_room = room.avatar_url().map(|avatar| avatar.to_string());
    let Some(contact) = contact else {
        return let_in::picture(room, of_room).await;
    };
    let member = room.get_member_no_sync(contact).await.ok().flatten();
    let theirs = member.and_then(|member| Some(member.avatar_url()?.to_string()));
    names::picture_of(room.own_user_id(), contact, of_room.or(theirs))
}

/// The name of an event for what is written down about it. Its ID alone isn't one: the server can give
/// an event of another chat the same. The length says where the chat's ID ends.
pub(crate) fn place_of(room: &RoomId, event: &EventId) -> String {
    format!("{}.{room}{event}", room.as_str().len())
}

/// The newest message was deleted because its time was over.
async fn has_ended(room: &Room) -> bool {
    let BaseLatest::Remote(event) = std::ops::Deref::deref(room).latest_event() else {
        return false;
    };
    let Some(id) = event.event_id() else {
        return false;
    };
    let end = ended::end_of(room, id).await;
    end.is_some_and(|end| end <= crate::disappearing::now())
}

/// What the server says that somebody is called. Whoever invites or removes them can write any words there.
pub(crate) fn own_name(member: &RoomMember) -> Option<&str> {
    let is_theirs = member.event().sender() == member.user_id();
    member.display_name().filter(|_| is_theirs)
}

/// What somebody in a chat is called, and whether somebody else there is called the same.
pub(crate) async fn called(room: &Room, user: &UserId) -> (Option<String>, bool) {
    let member = room.get_member_no_sync(user).await.ok().flatten();
    let of_server = member.as_ref().and_then(own_name);
    let name = names::of(room, user, of_server);
    let twin = user != room.own_user_id() && has_a_twin(room, user, name.as_deref()).await;
    (name, twin)
}

/// Whether somebody else in this group has a name that looks like that one, or it looks like something else yet.
async fn has_a_twin(room: &Room, user: &UserId, name: Option<&str>) -> bool {
    look_for_a_twin(room, user, name, Duration::ZERO).await
}

/// The same for the list of chats, which asks after every message. To read a group of three hundred takes long.
async fn had_a_twin(room: &Room, user: &UserId, name: Option<&str>) -> bool {
    look_for_a_twin(room, user, name, LOOKS_LAST).await
}

/// Who looks how in a group.
type LooksThere = Arc<Vec<(OwnedUserId, String)>>;

#[derive(Default)]
struct Looks {
    /// What was read before that doesn't count.
    since: Option<Instant>,
    /// With when it was read, or when it ended.
    rooms: HashMap<OwnedRoomId, (Instant, Option<LooksThere>)>,
}

/// By account.
static LOOKS_THERE: LazyLock<std::sync::Mutex<HashMap<OwnedUserId, Looks>>> =
    LazyLock::new(Default::default);
const LOOKS_LAST: Duration = Duration::from_secs(300);

/// Somebody has a new name, or the account was closed.
pub(crate) fn forget_looks(own: &UserId) {
    let mut all = LOOKS_THERE.lock().expect("not poisoned");
    let since = Some(Instant::now());
    let rooms = HashMap::new();
    all.insert(own.to_owned(), Looks { since, rooms });
}

fn forget_looks_in(room: &Room) {
    let mut all = LOOKS_THERE.lock().expect("not poisoned");
    let looks = all.entry(room.own_user_id().to_owned()).or_default();
    let over = (Instant::now(), None);
    looks.rooms.insert(room.room_id().to_owned(), over);
}

async fn look_for_a_twin(room: &Room, user: &UserId, name: Option<&str>, last: Duration) -> bool {
    let Some(name) = name else {
        return false;
    };
    let own = room.own_user_id();
    if looks::passes_for_more(name) || names::is_of_a_contact(own, user, name) {
        return true;
    }
    if room.active_members_count() <= 2 {
        return false;
    }
    let name = looks::fold(name);
    let known = {
        let all = LOOKS_THERE.lock().expect("not poisoned");
        let known = all.get(own).and_then(|all| all.rooms.get(room.room_id()));
        known.and_then(|(at, looks)| looks.clone().filter(|_| at.elapsed() < last))
    };
    let there = match known {
        Some(there) => there,
        None => {
            let began = Instant::now();
            let people = room.members_no_sync(RoomMemberships::ACTIVE).await;
            let people = people.unwrap_or_default();
            let there = people.iter().filter_map(|member| {
                let theirs = names::of(room, member.user_id(), own_name(member))?;
                Some((
                    member.user_id().to_owned(),
                    looks::fold(&theirs).to_string(),
                ))
            });
            let there = Arc::new(there.collect::<Vec<_>>());
            if !last.is_zero() {
                let mut all = LOOKS_THERE.lock().expect("not poisoned");
                let looks = all.entry(own.to_owned()).or_default();
                let ended = looks.rooms.get(room.room_id());
                if looks.since.is_none_or(|since| began > since)
                    && ended.is_none_or(|(at, _)| began > *at)
                {
                    let now = (began, Some(there.clone()));
                    looks.rooms.insert(room.room_id().to_owned(), now);
                }
            }
            there
        }
    };
    there
        .iter()
        .any(|(other, theirs)| other != user && *theirs == *name)
}

/// The chat of these two, and whether both are in it.
///
/// Two people can have two: both had begun one. The one where both are is the one where they talk, and
/// of two of these the one that was used last.
async fn chat_with(client: &Client, user: &UserId) -> Option<(Room, bool)> {
    let mut best = None::<(bool, u64, Room)>;
    for room in client.joined_rooms() {
        // The server keeps the list of who a chat is with. So what this device wrote down comes first,
        // and then who is really in it.
        if other_person(&room).await.as_deref() == Some(user)
            && room.encryption_state().is_encrypted()
            && is_for_two(&room).await
            && !has_left(&room, user).await
        {
            let member = room.get_member_no_sync(user).await.ok().flatten();
            let joined = member.is_some_and(|it| *it.membership() == MembershipState::Join);
            let at = room
                .latest_event_timestamp()
                .map_or(0, |at| at.get().into());
            let at = ended::last_that_ended(&room).await.unwrap_or(0).max(at);
            if best
                .as_ref()
                .is_none_or(|(both, last, _)| (joined, at) > (*both, *last))
            {
                best = Some((joined, at, room));
            }
        }
    }
    best.map(|(both, _, room)| (room, both))
}

async fn preview(room: &Room) -> (Value, Option<u64>) {
    let recency = room.latest_event_timestamp().map(|at| at.get().into());
    let (unprotected, edited, forwarded, over) = match std::ops::Deref::deref(room).latest_event() {
        BaseLatest::Remote(event) => (
            event.encryption_info().is_none(),
            timeline::changes(event.raw()).is_some(),
            timeline::is_passed_on(event.raw()),
            crate::disappearing::is_over(event.raw())
                || crate::gone::is_from_before(
                    crate::gone::deleted_until(room).await,
                    event.raw(),
                    event
                        .timestamp()
                        .filter(|_| event.encryption_info().is_some())
                        .map(|at| at.get().into()),
                )
                || crate::disappearing::edits_what_is_over(room, event.raw()).await,
        ),
        // A change that still waits. What it changes can be over by now.
        BaseLatest::LocalIsSending(local)
        | BaseLatest::LocalCannotBeSent(local)
        | BaseLatest::LocalHasBeenSent { value: local, .. } => (
            false,
            false,
            false,
            crate::disappearing::changes_what_is_over(room, local.content.raw().0, local.timestamp)
                .await,
        ),
        _ => (false, false, false, false),
    };
    let reader = Reader::of(room);
    let (mut value, at) = match RoomExt::latest_event(room).await {
        LatestEventValue::Remote {
            timestamp,
            sender,
            is_own,
            profile,
            content,
        } => {
            let mut content = timeline::content(&content, &reader);
            if edited && content["kind"] == "message" {
                content["edited"] = json!(true);
            }
            if forwarded && content["kind"] == "message" {
                content["forwarded"] = json!(true);
            }
            if content["kind"] == "deleted"
                && let BaseLatest::Remote(event) = std::ops::Deref::deref(room).latest_event()
                && let Some(id) = event.event_id()
                && !ended::is_proven(room, id).await
            {
                content["unproven"] = json!(true);
            }
            // Words that reached us without encryption are never shown.
            let over = over || content["kind"] == "deleted" && has_ended(room).await;
            let content = if reader.hides(&sender, &content) {
                json!({ "kind": "blocked" })
            } else if unprotected && (content["kind"] == "message" || content["kind"] == "call") {
                json!({ "kind": "unprotected" })
            } else if over {
                json!({ "kind": "disappeared" })
            } else {
                content
            };
            let name = match &profile {
                TimelineDetails::Ready(profile) => profile.display_name.as_deref(),
                _ => None,
            };
            let name = names::of(room, &sender, name);
            let is_twin = !is_own && had_a_twin(room, &sender, name.as_deref()).await;
            let mut value = json!({
                "own": is_own, "sender": sender, "name": name, "twin": is_twin, "content": content,
            });
            // For a notification that shows it: something newer can hide that it was deleted.
            if !is_own
                && value["content"]["kind"] == "message"
                && let BaseLatest::Remote(event) = std::ops::Deref::deref(room).latest_event()
            {
                value["event"] = json!(event.event_id());
            }
            let mut at: u64 = timestamp.get().into();
            // New words for what was said last week don't make it today's.
            if let Some(first) = said_first(room).await {
                value["changed_at"] = json!(crate::disappearing::sane(at));
                at = first;
            }
            (value, Some(at))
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
            let content = if over {
                json!({ "kind": "disappeared" })
            } else {
                timeline::content(&content, &reader)
            };
            (
                json!({ "own": true, "state": state, "content": content }),
                Some(timestamp.get().into()),
            )
        }
        // On a new device nothing is known of a chat in which nobody wrote for a month. The server deleted it.
        _ => (Value::Null, recency.or(came_in(room).await)),
    };
    // The newest that somebody wrote isn't here any more. A chat that was used yesterday isn't as old as what is
    // left in it, nor as the day on which this person came into it.
    if let Some(sent) = ended::last_that_ended(room).await
        && at.is_none_or(|at| at < sent)
    {
        // A call that nobody took isn't over because of what was written after it.
        if is_missed_call(room, &value, at).await {
            value["said"] = json!(at);
            return (value, Some(sent));
        }
        // Nor is what this person wrote and nobody got.
        if ["sending", "failed"]
            .iter()
            .any(|state| value["state"] == *state)
        {
            value.get_mut("content").map(only_a_line);
            return (value, Some(sent));
        }
        let gone = json!({ "own": false, "content": { "kind": "disappeared" } });
        return (gone, Some(sent));
    }
    value.get_mut("content").map(only_a_line);
    (value, at)
}

/// The list shows one line of it, and goes to the page as a whole with every message that comes: of a long
/// text only the beginning, and nothing with which a file is opened.
fn only_a_line(content: &mut Value) {
    let Some(content) = content.as_object_mut() else {
        return;
    };
    content.remove("reply");
    if let Some(Value::String(text)) = content.get_mut("text")
        && let Some((end, _)) = text.char_indices().nth(1000)
    {
        text.truncate(end);
    }
    if let Some(file) = content.get_mut("file") {
        *file = json!({ "name": file["name"] });
    }
}

/// When the message was written whose change is the newest thing in a chat.
async fn said_first(room: &Room) -> Option<u64> {
    let BaseLatest::Remote(event) = std::ops::Deref::deref(room).latest_event() else {
        return None;
    };
    let first = timeline::changes(event.raw())?;
    let first = crate::disappearing::on_this_device(room, &first).await?;
    first.timestamp().map(|at| at.get().into())
}

/// When this person came into a chat.
async fn came_in(room: &Room) -> Option<u64> {
    let kind = StateEventType::RoomMember;
    let own = room
        .get_state_event(kind, room.own_user_id().as_str())
        .await;
    use matrix_sdk_base::deserialized_responses::RawAnySyncOrStrippedState::Sync;
    let Ok(Some(Sync(own))) = own else {
        return None;
    };
    // A new name or picture is written into every chat, and they were there before.
    let unsigned = own.get_field::<Value>("unsigned").ok().flatten();
    if unsigned.is_some_and(|unsigned| unsigned["prev_content"]["membership"] == "join") {
        let begun = room.get_state_event(StateEventType::RoomCreate, "").await;
        let Ok(Some(Sync(begun))) = begun else {
            return None;
        };
        return begun.get_field("origin_server_ts").ok().flatten();
    }
    own.get_field("origin_server_ts").ok().flatten()
}

/// The server lets nobody change the role of whoever made the group, nor of someone who stands as high
/// as they do themselves. Only their own they can always give up.
fn may_change_role_of(me: Option<&RoomMember>, member: &RoomMember) -> bool {
    let Some(me) = me.filter(|me| me.can_send_state(StateEventType::RoomPowerLevels)) else {
        return false;
    };
    match (me.power_level(), member.power_level()) {
        (_, UserPowerLevel::Infinite) => false,
        (UserPowerLevel::Infinite, _) => true,
        (mine, theirs) => theirs < mine || me.user_id() == member.user_id(),
    }
}

/// Whether they may do anything that only admins do in the app. An admin can lower what it takes for that, and seem
/// to be none.
fn is_admin(member: &RoomMember) -> bool {
    let high = match member.normalized_power_level() {
        UserPowerLevel::Infinite => true,
        UserPowerLevel::Int(level) => level >= Int::from(50),
        _ => false,
    };
    high || member.can_kick()
        || member.can_ban()
        || member.can_redact_other()
        || member.can_send_state(StateEventType::RoomPowerLevels)
        || member.can_send_state(StateEventType::RoomName)
}

/// Who has to become admin when this person goes, because no other admin would be left: whoever
/// joined first. Nobody could rename the group, take someone out or name an admin ever again.
/// Someone I've blocked only gets it if nobody else is there.
async fn heir(room: &Room, members: &[RoomMember]) -> Option<OwnedUserId> {
    if room.state() != RoomState::Joined || is_direct(room).await {
        return None;
    }
    let own = room.own_user_id();
    let me = members.iter().find(|member| member.user_id() == own)?;
    let there = |member: &&RoomMember| {
        member.user_id() != own && *member.membership() == MembershipState::Join
    };
    if !me.can_send_state(StateEventType::RoomPowerLevels)
        || members
            .iter()
            .filter(there)
            .any(|member| member.can_send_state(StateEventType::RoomPowerLevels))
    {
        return None;
    }
    let all = members.iter().filter(there);
    let all = join_all(all.map(async |member| (since(room, member).await, member.user_id()))).await;
    Some(all.into_iter().min()?.1.to_owned())
}

/// Whoever stands first in line to become admin has the smallest.
async fn since(room: &Room, member: &RoomMember) -> impl Ord + use<> {
    let at = member.event().origin_server_ts();
    let mut at = at.map(|at| u64::from(at.get()));
    // A new name or picture is written into every chat, and they were there before.
    if let MemberEvent::Sync(SyncRoomMemberEvent::Original(event)) = member.event().as_ref()
        && let Some(before) = &event.unsigned.prev_content
        && before.membership == MembershipState::Join
    {
        let let_in = let_in::let_in_at(room, member.user_id()).await;
        at = Some(let_in).filter(|at| *at > 0).or(at);
    }
    (
        member.is_ignored(),
        at.is_none(),
        at,
        member.user_id().to_owned(),
    )
}

/// The same, going by what the server says now. This device may not know yet that the other admin
/// left, or gave the role up. Those in `gone` are about to leave.
async fn heir_now(room: &Room, gone: &[OwnedUserId]) -> Option<OwnedUserId> {
    match after_this_one(room, gone).await {
        After::Nobody | After::AnotherAdmin => None,
        After::Heir(user) => Some(user),
    }
}

/// Whether a group would be without an admin if this one gives the role up. Another one can leave at the same
/// moment: they say so first, and whoever gives the role up says it too. So one of the two sees the other.
async fn leaves_nobody(room: &Room) -> Result<bool> {
    // Without an answer nobody knows, and this one can press it again.
    let gone = soon(Box::pin(which_admins_go(room, None, true))).await?;
    Ok(match Box::pin(after_this_one(room, &gone)).await {
        After::AnotherAdmin => false,
        After::Heir(_) => true,
        // Only the two of them, and the other one goes.
        After::Nobody => !gone.is_empty(),
    })
}

/// Somebody can accept an invitation at the moment when it's taken back, and this device doesn't know it yet.
async fn has_come_in(room: &Room, user: &UserId) -> bool {
    let ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        StateEventType::RoomMember,
        user.to_string(),
    );
    let Ok(answer) = soon(async { room.client().send(ask).await }).await else {
        return false;
    };
    let said: Option<Value> = serde_json::from_str(answer.event_or_content.get()).ok();
    said.is_some_and(|said| said["membership"] == "join")
}

/// Nobody has come into this group yet, and its only member goes. Whoever accepts later would hear that the
/// invitation isn't good any more.
async fn take_back_invitations(room: &Room) {
    if room.joined_members_count() > 1 || is_direct(room).await {
        return;
    }
    let Ok(members) = members(room).await else {
        return;
    };
    let own = room.own_user_id();
    let is_other = |member: &&RoomMember| member.user_id() != own;
    let is = |state: MembershipState| {
        move |member: &&RoomMember| is_other(member) && *member.membership() == state
    };
    if members
        .iter()
        .any(|member| is(MembershipState::Join)(&member))
    {
        return;
    }
    // Several at once: whoever leaves waits for it, and not for long.
    let asked = members.iter().filter(is(MembershipState::Invite));
    futures_util::stream::iter(asked)
        .for_each_concurrent(8, |member| async move {
            // They can have come meanwhile, and then it's their group.
            if !let_in::is_asked(room, member.user_id()).await {
                return;
            }
            if let Err(error) = room.kick_user(member.user_id(), None).await {
                tracing::warn!("An invitation into a group with nobody in it stays: {error}");
            }
        })
        .await;
}

/// The people in a chat, as its list of members shows them. The SDK's list of bare names is one of its own, and
/// whoever can write into the app's folder could put somebody on it whom nobody is shown.
pub(crate) async fn who_is_here(room: &Room) -> Result<Vec<OwnedUserId>> {
    let members = room.members_no_sync(RoomMemberships::JOIN).await?;
    let here = members
        .iter()
        .filter(|member| *member.membership() == MembershipState::Join);
    Ok(here.map(|member| member.user_id().to_owned()).collect())
}

/// Who looks after a group once this user has left it.
enum After {
    /// Or it's none of their business, or nobody knows.
    Nobody,
    AnotherAdmin,
    Heir(OwnedUserId),
}

async fn after_this_one(room: &Room, gone: &[OwnedUserId]) -> After {
    if room.state() != RoomState::Joined || is_direct(room).await {
        return After::Nobody;
    }
    let Ok(members) = members(room).await else {
        return After::Nobody;
    };
    let there = joined_members::v3::Request::new(room.room_id().to_owned());
    let (list, there) = tokio::join!(newest_roles(room), room.client().send(there));
    let (Ok(list), Ok(there)) = (list, there) else {
        return heir(room, &members)
            .await
            .map_or(After::Nobody, After::Heir);
    };
    let own = room.own_user_id();
    let known = |user: &UserId| members.iter().find(|member| member.user_id() == user);
    let may = |user: &UserId| {
        let made_it = |member: &RoomMember| member.power_level() == UserPowerLevel::Infinite;
        may_change_roles(&list, user) || known(user).is_some_and(made_it)
    };
    if !may(own) {
        return After::Nobody;
    }
    let mut others: Vec<_> = there.joined.into_keys().collect();
    // The server goes on showing somebody who said that they left while their line was bad.
    let left = let_in::were_taken_out(room, &others).await;
    let left = left.unwrap_or_default();
    others.retain(|user| user != own && !gone.contains(user) && !left.contains(user));
    if others.iter().any(|user| may(user)) {
        return After::AnotherAdmin;
    }
    // Whoever is there the longest, and those last whom this device doesn't know yet.
    let heirs = others.iter().map(async |user| {
        let since = match known(user) {
            Some(member) => Some(since(room, member).await),
            None => None,
        };
        (since.is_none(), since, user)
    });
    let heir = join_all(heirs).await.into_iter().min();
    heir.map_or(After::Nobody, |(_, _, user)| After::Heir(user.clone()))
}

/// A chat that is being left. It's tried again for a while, so nothing else begins to leave it as well.
pub(crate) struct Leaving(Arc<Active>, OwnedRoomId);

impl Leaving {
    fn begin(active: &Arc<Active>, room: &Room) -> Self {
        let id = room.room_id().to_owned();
        active.leaving.lock().unwrap().insert(id.clone());
        Self(active.clone(), id)
    }
}

impl Drop for Leaving {
    fn drop(&mut self) {
        self.0.leaving.lock().unwrap().remove(&self.1);
    }
}

/// Who may do what is one list, and it only goes out as a whole. So the server is asked for the newest
/// one. What this device knows can be older than what it did itself a moment ago, or than what another
/// admin did while it had no connection, and that would be undone.
async fn set_level(room: &Room, user: &UserId, level: i64) -> Result<()> {
    let roles = roles_of(room);
    let mut wishes = roles.lock().await;
    let own = match change_roles(room, user, level).await {
        Ok(own) => own,
        // Only the answer can have got lost.
        Err(error) if error.may_have_worked() => match newest_roles(room).await {
            Ok(list) if level_in(&list, user) == level => return Ok(()),
            _ => return Err(error),
        },
        Err(error) => return Err(error),
    };
    let (written, all) = ((room.clone(), user.to_owned(), own.clone()), roles.clone());
    tokio::spawn(async move {
        let _turn = all.lock().await;
        let (room, user, own) = written;
        match write_over_nobody(&room, &user, level, &own).await {
            Ok(false) => (),
            Ok(true) => tracing::info!("Another admin changed the roles at the same moment"),
            Err(error) => tracing::info!("Nobody knows what this change wrote over: {error}"),
        }
    });
    // Another admin can have asked for the list at the same moment, and written theirs after this one.
    // Whoever is made or unmade twice in a row is looked at once, for the last wish.
    let key = (room.room_id().to_owned(), user.to_owned());
    if wishes
        .insert(key.clone(), (level, Instant::now(), own))
        .is_none()
    {
        let (room, roles) = (room.clone(), roles.clone());
        tokio::spawn(async move {
            for _ in 0..8 {
                // The other one looks again as well, and shouldn't do it at the same moment.
                let apart = Duration::from_millis(rand::random_range(0..2000));
                tokio::time::sleep(ROLES_SETTLE + apart).await;
                let mut wishes = roles.lock().await;
                let Some((level, since, own)) = wishes.get(&key).cloned() else {
                    return;
                };
                // Changed once more just now, and the other one may still write.
                if since.elapsed() < ROLES_SETTLE {
                    continue;
                }
                let user = &key.1;
                let settled = match newest_roles(&room).await {
                    Ok(list) if level_in(&list, user) == level => true,
                    Ok(list) if !may_oneself(&room, &list, "m.room.power_levels").await => true,
                    Ok(_) => match was_meant(&room, user, &own).await {
                        Some(true) => true,
                        // The server doesn't say, or can't be reached. Then it's better to look
                        // once more than to give back a role that somebody took away.
                        None => false,
                        // I gave it up, and so did the other admin at the same moment. Whoever
                        // still has it now keeps it: nobody could make an admin ever again.
                        Some(false)
                            if level == 0
                                && user == room.own_user_id()
                                && heir_now(&room, &[]).await.is_some() =>
                        {
                            true
                        }
                        Some(false) => {
                            match change_roles(&room, user, level).await {
                                Ok(own) => drop(wishes.insert(key.clone(), (level, since, own))),
                                Err(error) => {
                                    tracing::warn!("A role was undone by another change: {error}");
                                }
                            }
                            false
                        }
                    },
                    Err(error) => {
                        tracing::info!("Couldn't look at the roles again: {error}");
                        false
                    }
                };
                // In the same turn, or a wish that comes right now would go with this one.
                if settled {
                    wishes.remove(&key);
                    return;
                }
            }
            roles.lock().await.remove(&key);
        });
    }
    Ok(())
}

type Roles = tokio::sync::Mutex<BTreeMap<(OwnedRoomId, OwnedUserId), (i64, Instant, OwnedEventId)>>;

/// Roles that were given a moment ago in this group. One change after the other, too. But no group waits for
/// another: somebody can be about to leave it as its only admin.
fn roles_of(room: &Room) -> Arc<Roles> {
    static ALL: std::sync::Mutex<BTreeMap<OwnedRoomId, Arc<Roles>>> =
        std::sync::Mutex::new(BTreeMap::new());
    let mut all = ALL.lock().expect("not poisoned");
    all.entry(room.room_id().to_owned()).or_default().clone()
}

/// What the server would say as well.
const NOT_YOURS_TO_CHANGE: &str = "Only an admin can change that, and you aren’t one any more.";
/// By then, whoever changed the list at the same moment has written theirs.
const ROLES_SETTLE: Duration = Duration::from_secs(2);

async fn change_roles(room: &Room, user: &UserId, level: i64) -> Result<OwnedEventId> {
    let mut now = crate::error::soon(newest_roles(room)).await?;
    for _ in 0..3 {
        let new = with_level(now.clone(), user, level)
            .ok_or_else(|| Error::new("internal", "The server’s list of roles can’t be read"))?;
        let sent = room.send_state_event_raw("m.room.power_levels", "", new);
        match crate::error::soon(sent).await {
            // Another admin made somebody one meanwhile. This list would take it from them, which only whoever made
            // the group may do.
            Err(error) if error.code == "forbidden" => {
                let newer = crate::error::soon(newest_roles(room)).await?;
                if newer == now {
                    return Err(error);
                }
                now = newer;
            }
            sent => return Ok(sent?.event_id),
        }
    }
    Err(Error::new(
        "internal",
        "Somebody else is changing the roles right now. Try again in a moment.",
    ))
}

/// On a slow line, seconds can lie between asking for the list and writing it. Another admin who changed it
/// meanwhile has looked already whether theirs holds, and doesn't look again. So whoever wrote over it puts it
/// back. Returns whether that was needed.
async fn write_over_nobody(room: &Room, user: &UserId, level: i64, own: &EventId) -> Result<bool> {
    let event = async |id: &EventId| -> Result<Value> {
        let ask = get_room_event::v3::Request::new(room.room_id().to_owned(), id.to_owned());
        let answer = crate::error::soon(room.client().send(ask)).await?;
        Ok(serde_json::from_str(answer.event.json().get())?)
    };
    let mine = event(own).await?;
    let before = mine["unsigned"]["replaces_state"].as_str();
    let Some(before) = before.and_then(|id| EventId::parse(id).ok()) else {
        return Ok(false);
    };
    let before = event(&before).await?["content"].take();
    let both = with_level(before, user, level);
    let Some(both) = both.filter(|both| *both != mine["content"]) else {
        return Ok(false);
    };
    // Somebody has put it right by now, or changed it again.
    if crate::error::soon(newest_roles(room)).await? != mine["content"] {
        return Ok(false);
    }
    let sent = room.send_state_event_raw("m.room.power_levels", "", both);
    crate::error::soon(sent).await?;
    Ok(true)
}

/// Whether somebody gave this person another role after `own`, and not just wrote a list that they had
/// asked for before it. Every change is about one thing. A list that changes something else as well takes
/// back what its writer didn't know. And if two reach the server at the same moment, `own` can be a list
/// that never counted: then no other one was written on top of it.
async fn was_meant(room: &Room, user: &UserId, own: &EventId) -> Option<bool> {
    let mut ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        StateEventType::RoomPowerLevels,
        String::new(),
    );
    ask.format = get_state_event_for_key::v3::StateEventFormat::Event;
    let answer = room.client().send(ask).await.ok()?;
    let mut one: Value = serde_json::from_str(answer.event_or_content.get()).ok()?;
    let mut meant = None;
    for _ in 0..8 {
        if one["event_id"].as_str()? == own.as_str() {
            return Some(meant == Some(true));
        }
        let Some(id) = one["unsigned"]["replaces_state"].as_str() else {
            return Some(false);
        };
        let ask =
            get_room_event::v3::Request::new(room.room_id().to_owned(), EventId::parse(id).ok()?);
        let answer = room.client().send(ask).await.ok()?;
        let before: Value = serde_json::from_str(answer.event.json().get()).ok()?;
        let (new, old) = (&one["content"], &before["content"]);
        let was = level_in(old, user);
        if meant.is_none() && level_in(new, user) != was {
            let as_before = with_level(new.clone(), user, was);
            meant = Some(as_before == with_level(old.clone(), user, was));
        }
        one = before;
    }
    Some(false)
}

/// What it takes to do something in a group, as the app sets it up: the first of these if there's none of them yet. The
/// server has the same list, see hosting/server/nacre_events.py.
const LEVELS: [(&str, &[i64]); 8] = [
    ("users_default", &[0]),
    ("events_default", &[0]),
    ("state_default", &[50]),
    ("ban", &[50]),
    ("kick", &[50]),
    ("redact", &[50]),
    ("invite", &[0, 50]),
    ("historical", &[100]),
];
const EVENTS: [(&str, &[i64]); 14] = [
    (CALL_MEMBER, &[0]),
    (let_in::PEOPLE, &[0]),
    (DISAPPEARING, &[50, 0]),
    ("m.room.avatar", &[50]),
    ("m.room.canonical_alias", &[50]),
    ("m.room.encryption", &[100]),
    ("m.room.guest_access", &[100]),
    ("m.room.history_visibility", &[100]),
    ("m.room.join_rules", &[100]),
    ("m.room.name", &[50]),
    ("m.room.power_levels", &[100]),
    ("m.room.server_acl", &[100]),
    ("m.room.tombstone", &[100, 150]),
    ("m.room.topic", &[50]),
];

/// Who may do what, as it should be. An admin can have changed it so that others can't write, call or say whom they
/// let in, or so that somebody may do what admins do and seems to be none. Whoever is `gone` has no role any more, or
/// they'd have it again as soon as anybody lets them in.
///
/// `mine` is the level of this user, or nothing if there's no limit. The server refuses a list that changes more.
fn as_it_should_be(mut list: Value, mine: Option<i64>, gone: &[OwnedUserId]) -> Value {
    let may = |level: i64| mine.is_none_or(|mine| level <= mine);
    let put_right = |of: &mut serde_json::Map<String, Value>, what: &str, good: &[i64]| {
        let Some(now) = of.get(what) else { return };
        let level = now.as_i64();
        if !level.is_some_and(|level| good.contains(&level))
            && may(level.unwrap_or(0))
            && may(good[0])
        {
            of.insert(what.to_owned(), good[0].into());
        }
    };
    let Some(all) = list.as_object_mut() else {
        return list;
    };
    for (what, good) in LEVELS {
        put_right(all, what, good);
    }
    let events = all.entry("events").or_insert(json!({}));
    if let Some(events) = events.as_object_mut() {
        // An app from before there were words made the group, and in it only admins can say whom they let in.
        events.entry(let_in::PEOPLE).or_insert(0.into());
        // Without a level of its own that's only for admins as well.
        events.entry(CALL_MEMBER).or_insert(0.into());
        for (kind, good) in EVENTS {
            put_right(events, kind, good);
        }
        events.retain(|kind, level| {
            EVENTS.iter().any(|(known, _)| kind == known) || !may(level.as_i64().unwrap_or(0))
        });
    }
    if let Some(users) = all.get_mut("users").and_then(Value::as_object_mut) {
        // Nobody can take a role away from somebody who stands as high as they do.
        let below = |level: i64| mine.is_none_or(|mine| level < mine);
        users.retain(|user, level| {
            let level = level.as_i64().unwrap_or(0);
            let is_gone = gone.iter().any(|one| one.as_str() == user);
            !below(level) || !is_gone && level == 100
        });
    }
    list
}

/// The other settings of a group that an admin can change, and nobody sees: whether whoever knows its address comes in
/// by themselves, or reads along who writes and who is in a call. And that it's encrypted at all, which an admin can
/// delete, and then nobody who is new can write anything.
fn is_as_it_should_be(kind: &StateEventType, content: &Value) -> bool {
    match kind {
        StateEventType::RoomJoinRules => content["join_rule"] == "invite",
        // With "shared", whoever was taken out goes on seeing who writes.
        StateEventType::RoomHistoryVisibility => ["invited", "joined"]
            .iter()
            .any(|one| content["history_visibility"] == *one),
        StateEventType::RoomEncryption => content["algorithm"].is_string(),
        _ => true,
    }
}

/// An admin's app puts a group right in which another admin, or an older app, set something that the app never does.
pub(crate) async fn put_right(room: &Room) -> Result<()> {
    /// Another admin can go on and on. It isn't done more often than this.
    const NOT_SO_OFTEN: Duration = Duration::from_secs(5 * 60);
    static DONE: LazyLock<Mutex<HashMap<OwnedRoomId, Instant>>> = LazyLock::new(Default::default);
    let Ok(levels) = room.power_levels().await else {
        return Ok(());
    };
    let own = room.own_user_id();
    if !levels.user_can_send_state(own, StateEventType::RoomPowerLevels) {
        return Ok(());
    }
    let mine = match levels.for_user(own) {
        UserPowerLevel::Int(level) => Some(level.into()),
        _ => None,
    };
    // After a time away this device can still think of somebody that they left, though they came again.
    let mut gone = Vec::new();
    if room.are_members_synced() {
        let all = room
            .members_no_sync(RoomMemberships::LEAVE | RoomMemberships::BAN)
            .await?;
        let has_role = |user: &UserId| levels.users.contains_key(user);
        for user in all.iter().map(|member| member.user_id()) {
            if has_role(user) && let_in::is_out(room, user).await {
                gone.push(user.to_owned());
            }
        }
    }
    let known = async |kind: StateEventType| {
        let raw = room.get_state_event(kind, "").await.ok()??;
        let RawAnySyncOrStrippedState::Sync(raw) = raw else {
            return None;
        };
        raw.get_field::<Value>("content").ok()?
    };
    let roles = known(StateEventType::RoomPowerLevels).await;
    let are_wrong = roles.is_some_and(|now| as_it_should_be(now.clone(), mine, &gone) != now);
    let mut wrong = Vec::new();
    for (kind, content) in [
        (
            StateEventType::RoomJoinRules,
            json!({ "join_rule": "invite" }),
        ),
        (
            StateEventType::RoomHistoryVisibility,
            json!({ "history_visibility": "invited" }),
        ),
        (StateEventType::RoomEncryption, encryption()),
    ] {
        if levels.user_can_send_state(own, kind.clone())
            && known(kind.clone())
                .await
                .is_some_and(|now| !is_as_it_should_be(&kind, &now))
        {
            wrong.push((kind, content));
        }
    }
    if !are_wrong && wrong.is_empty() {
        return Ok(());
    }
    {
        let mut done = DONE.lock().expect("not poisoned");
        let id = room.room_id();
        if done
            .get(id)
            .is_some_and(|last| last.elapsed() < NOT_SO_OFTEN)
        {
            return Ok(());
        }
        done.insert(id.to_owned(), Instant::now());
    }
    tracing::warn!("Somebody set up a group in a way that the app never does. That's put right");
    for (kind, content) in wrong {
        room.send_state_event_raw(&kind.to_string(), "", content)
            .await?;
    }
    if are_wrong {
        // Not while this user changes a role.
        let roles = roles_of(room);
        let _turn = roles.lock().await;
        let now = newest_roles(room).await?;
        let good = as_it_should_be(now.clone(), mine, &gone);
        if good != now {
            room.send_state_event_raw("m.room.power_levels", "", good)
                .await?;
        }
    }
    Ok(())
}

async fn newest_roles(room: &Room) -> Result<Value> {
    let ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        StateEventType::RoomPowerLevels,
        String::new(),
    );
    let answer = room.client().send(ask).await?;
    Ok(serde_json::from_str(answer.event_or_content.get())?)
}

/// Whether that list lets someone change it.
fn may_change_roles(list: &Value, user: &UserId) -> bool {
    may_set(list, user, "m.room.power_levels")
}

async fn may_oneself(room: &Room, list: &Value, what: &str) -> bool {
    // Whoever made a chat may do everything there, and in newer ones no list says so.
    let made_it = || async {
        let own = room.get_member_no_sync(room.own_user_id()).await.ok()??;
        Some(own.power_level() == UserPowerLevel::Infinite)
    };
    may_set(list, room.own_user_id(), what) || made_it().await == Some(true)
}

fn may_set(list: &Value, user: &UserId, what: &str) -> bool {
    let needs = list["events"][what].as_i64();
    level_in(list, user) >= needs.or(list["state_default"].as_i64()).unwrap_or(50)
}

fn level_in(list: &Value, user: &UserId) -> i64 {
    let has = list["users"][user.as_str()].as_i64();
    has.or(list["users_default"].as_i64()).unwrap_or(0)
}

fn with_level(mut list: Value, user: &UserId, level: i64) -> Option<Value> {
    let usual = list.get("users_default").and_then(Value::as_i64);
    let users = list.as_object_mut()?.entry("users").or_insert(json!({}));
    let users = users.as_object_mut()?;
    if level == usual.unwrap_or(0) {
        users.remove(user.as_str());
    } else {
        users.insert(user.to_string(), level.into());
    }
    Some(list)
}

/// Say that this admin goes, and look which others said the same.
///
/// If two go at the same moment, each would leave the group to the other. The server puts one of the two
/// words before the other, and whoever looks after saying their own can't miss the first one.
///
/// `heir` was made an admin by this device just now. They can give it up at once, and that counts. `stays`: this one only gives the role up, and nobody can take that word
/// back without the role. So it doesn't count against them once they have it again.
async fn which_admins_go(
    room: &Room,
    heir: Option<&UserId>,
    stays: bool,
) -> Result<Vec<OwnedUserId>> {
    let there = joined_members::v3::Request::new(room.room_id().to_owned());
    let (list, there) = tokio::join!(newest_roles(room), room.client().send(there));
    let (list, there) = (list?, there?);
    let own = room.own_user_id();
    // Whoever made the group may do everything, and in newer ones no list says so.
    let members = members(room).await?;
    let made_it = |user: &UserId| {
        let known = members.iter().find(|member| member.user_id() == user);
        known.is_some_and(|member| member.power_level() == UserPowerLevel::Infinite)
    };
    let is_other =
        |user: &OwnedUserId| user != own && (may_change_roles(&list, user) || made_it(user));
    let admins: Vec<_> = there.joined.into_keys().filter(is_other).collect();
    if admins.is_empty() || !may_oneself(room, &list, GOES).await {
        return Ok(Vec::new());
    }
    let now = crate::clock::there();
    let says = match stays {
        true => json!({ "at": now, "stays": true }),
        false => json!({ "at": now }),
    };
    room.send_state_event_raw(GOES, own.as_str(), says).await?;
    // By the server's clock for both. Two devices don't have to agree on what time it is.
    let since = match heir {
        Some(_) => roles_changed_at(room).await?,
        None => 0,
    };
    let when = async |user: OwnedUserId| {
        let mut ask = get_state_event_for_key::v3::Request::new(
            room.room_id().to_owned(),
            GOES.into(),
            user.to_string(),
        );
        ask.format = get_state_event_for_key::v3::StateEventFormat::Event;
        let word = match room.client().send(ask).await {
            Ok(word) => word,
            // They never said so.
            Err(error)
                if (error.as_client_api_error())
                    .is_some_and(|said| said.status_code.as_u16() == 404) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(Error::from(error)),
        };
        let word: Value = serde_json::from_str(word.event_or_content.get())?;
        // Without a time in it they took it back.
        let goes = word["content"]["at"].is_u64();
        let at = word["origin_server_ts"].as_u64();
        let is_from_before = heir == Some(&*user)
            && word["content"]["stays"] == true
            && at.is_some_and(|at| at <= since);
        let at = at.filter(|_| goes && !is_from_before);
        Ok(at.map(|at| (user, at)))
    };
    let (mine, all) = tokio::join!(when(own.to_owned()), join_all(admins.into_iter().map(when)));
    let all = all.into_iter().collect::<Result<Vec<_>>>()?;
    let mine = mine?.map_or(now, |(_, at)| at);
    // One from long ago is from somebody who has come back, or who couldn't leave.
    let goes = |(user, at): (OwnedUserId, u64)| (at.abs_diff(mine) < GOES_FOR).then_some(user);
    Ok(all.into_iter().flatten().filter_map(goes).collect())
}

/// When somebody last got or lost a role, by the server's clock.
async fn roles_changed_at(room: &Room) -> Result<u64> {
    let mut ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        StateEventType::RoomPowerLevels,
        String::new(),
    );
    ask.format = get_state_event_for_key::v3::StateEventFormat::Event;
    let word = room.client().send(ask).await.map_err(Error::from)?;
    let word: Value = serde_json::from_str(word.event_or_content.get())?;
    Ok(word["origin_server_ts"].as_u64().unwrap_or(0))
}

/// It didn't work, and this admin is still there. Another one who leaves in the next minutes would make somebody
/// else an admin otherwise.
pub(crate) async fn stay_after_all(room: &Room) {
    // What didn't work was often the connection. After two minutes the word doesn't count any more anyway.
    for pause in [0, 5, 15, 40] {
        tokio::time::sleep(Duration::from_secs(pause)).await;
        match take_back_that_one_goes(room).await {
            Err(error) if error.is_for_now() => (),
            _ => return,
        }
    }
}

async fn take_back_that_one_goes(room: &Room) -> Result<()> {
    let own = room.own_user_id();
    let ask = get_state_event_for_key::v3::Request::new(
        room.room_id().to_owned(),
        GOES.into(),
        own.to_string(),
    );
    let said = room.client().send(ask).await?;
    let said: Value = serde_json::from_str(said.event_or_content.get())?;
    if said["at"].is_u64() {
        room.send_state_event_raw(GOES, own.as_str(), json!({}))
            .await?;
    }
    Ok(())
}

/// Leaves a group with an admin, before the only one goes. It's no reason to stay if that fails.
/// The server lets everybody else add only so many people in an hour.
async fn may_add_as_many_as_they_like(room: &Room) -> bool {
    let me = room.get_member_no_sync(room.own_user_id()).await;
    me.is_ok_and(|me| me.is_none_or(|me| is_admin(&me)))
}

/// Returns whom it made one.
async fn hand_over(room: &Room, gone: &[OwnedUserId]) -> Option<OwnedUserId> {
    let user = heir_now(room, gone).await?;
    if let Err(error) = set_level(room, &user, 100).await {
        tracing::warn!("The group is left without an admin: {error}");
        return None;
    }
    Some(user)
}

/// The same for a group that is left later, because there was no connection the first time. Nobody else
/// could give anyone the rights of an admin after that.
pub(crate) async fn hand_over_later(room: &Room) -> Option<OwnedUserId> {
    let over = Box::pin(hand_over(room, &[]));
    let over = tokio::time::timeout(Duration::from_secs(8), over).await;
    over.ok().flatten()
}

/// Whoever leaves gives their role back, once somebody else has it. Otherwise they have it again as soon as anybody
/// lets them in, and no other admin can take it from them.
async fn step_back(room: &Room, gone: &[OwnedUserId]) {
    // Alone they keep it: whoever was only asked in so far can let them in again, and nobody else has it.
    if !matches!(after_this_one(room, gone).await, After::AnotherAdmin) {
        return;
    }
    let (own, roles) = (room.own_user_id(), roles_of(room));
    let _turn = roles.lock().await;
    let Ok(Ok(list)) = tokio::time::timeout(Duration::from_secs(4), newest_roles(room)).await
    else {
        return;
    };
    if level_in(&list, own) != 100 || list["users"].get(own.as_str()).is_none() {
        return;
    }
    if let Err(error) = change_roles(room, own, 0).await {
        tracing::info!("Whoever leaves this group keeps their role in it: {error}");
    }
}

pub(crate) async fn step_back_later(room: &Room, heir: Option<OwnedUserId>) {
    let back = async {
        if let Ok(gone) = Box::pin(which_admins_go(room, heir.as_deref(), false)).await {
            Box::pin(hand_over(room, &gone)).await;
            Box::pin(step_back(room, &gone)).await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(8), back).await;
}

/// The same for every group, before an account goes. The password has to be right already.
/// Gives those where the other admins heard that this one goes.
pub(crate) async fn hand_all_over(client: &Client, password: &str) -> Result<Vec<Room>> {
    let rooms = client.joined_rooms();
    let after = join_all(rooms.iter().map(|room| after_this_one(room, &[]))).await;
    let (mut left_alone, mut shared) = (Vec::new(), Vec::new());
    for (room, after) in rooms.iter().zip(after) {
        match after {
            After::Heir(_) => left_alone.push(room),
            After::AnotherAdmin => shared.push(room),
            After::Nobody => (),
        }
    }
    if left_alone.is_empty() && shared.is_empty() {
        return Ok(Vec::new());
    }
    let told = shared.iter().map(|room| (*room).clone()).collect();
    crate::account::check_password(client, password).await?;
    join_all(left_alone.into_iter().map(|room| hand_over(room, &[]))).await;
    // The other admin can go at the same moment, and then each would leave the group to the other.
    let shared = join_all(shared.into_iter().map(async |room| {
        if let Ok(gone) = Box::pin(which_admins_go(room, None, false)).await {
            hand_over(room, &gone).await;
        }
    }));
    let _ = tokio::time::timeout(Duration::from_secs(8), shared).await;
    Ok(told)
}

/// While the chat is being read in anew its roles can be missing for a moment, and then nobody would be an admin.
async fn roles_are_here(room: &Room) {
    let mut problem = None;
    for _ in 0..5 {
        match room.power_levels().await {
            Ok(_) => return,
            Err(_) if room.state() != RoomState::Joined => return,
            Err(error) => problem = Some(error),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if let Some(error) = problem {
        tracing::warn!("The roles in a chat aren't known: {error}");
    }
}

async fn info(room: &Room) -> Result<Value> {
    roles_are_here(room).await;
    let members = members_to_look_at(room).await?;
    let own = room.own_user_id();
    let me = members.iter().find(|member| member.user_id() == own);
    let can = |check: fn(&matrix_sdk::room::RoomMember) -> bool| me.is_some_and(check);
    let client = room.client();
    // Read once for all of them. Without it nobody counts as verified.
    let differs = crate::trust::all_different(&client).await.ok();
    let differs = |user: &UserId| {
        (differs.as_ref()).is_none_or(|all| all.get(user).is_some_and(|(different, _)| *different))
    };

    let people = join_all(members.iter().map(|member| {
        let client = client.clone();
        let different = differs(member.user_id());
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
                "name": names::of(room, member.user_id(), own_name(member))
                    .unwrap_or_else(|| member.user_id().localpart().to_owned()),
                "avatar": names::picture_of(
                    room.own_user_id(),
                    member.user_id(),
                    member.avatar_url().map(ToString::to_string),
                ),
                "admin": is_admin(member),
                "role_stays": !may_change_role_of(me, member),
                "invited": *member.membership() == MembershipState::Invite,
                "me": member.user_id() == own,
                "keys": keys.filter(|_| member.user_id() != own),
                "different": different,
                "verified": !different
                    && identity.is_some_and(|identity| identity.is_verified())
                    && !keys.is_some_and(Keys::stop_sending),
                "blocked": member.user_id() != own && client.is_user_ignored(member.user_id()).await,
            })
        }
    }))
    .await;

    Ok(json!({
        "id": room.room_id(),
        "name": name(room).await,
        // Otherwise some of the people are still missing here.
        "complete": room.are_members_synced() || room.state() != RoomState::Joined,
        "direct": is_direct(room).await,
        "encrypted": room.encryption_state().is_encrypted(),
        "disappearing": disappearing(room).await,
        "people": people,
        "heir": heir(room, &members).await,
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
    let said = timer::said(room).await.unwrap_or_else(|error| {
        tracing::warn!("How long messages stay is only the server's word now: {error}");
        None
    });
    timer::what_counts(disappearing_at_the_server(room).await, said)
}

pub(crate) async fn disappearing_at_the_server(room: &Room) -> Option<timer::AtTheServer> {
    disappearing_event(room).await.as_ref().map(setting)
}

async fn disappearing_event(room: &Room) -> Option<Value> {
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
    Some(event)
}

fn setting(event: &Value) -> timer::AtTheServer {
    let seconds = event["content"]["seconds"].as_u64();
    let seconds = seconds.filter(|seconds| *seconds > 0);
    timer::AtTheServer {
        seconds: seconds.map(|seconds| seconds.min(crate::disappearing::LONGEST)),
        at: event["origin_server_ts"].as_u64(),
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::user_id;
    use serde_json::json;

    /// A stranger sends one invitation after the other, and each leads to another look at all of them.
    #[test]
    fn the_server_isnt_asked_about_thousands_of_invitations() {
        use std::time::{Duration, Instant};
        let room = |number| matrix_sdk::ruma::RoomId::parse(format!("!{number}:x")).unwrap();
        let all: Vec<_> = (0..2000).map(room).collect();
        let (mut asked, mut times) = (Default::default(), 0);
        let now = Instant::now();
        for _ in 0..100 {
            times += super::next_to_ask(&mut asked, &all, now).len();
        }
        assert_eq!(times, 1000);
        // A new one comes first. And each one a few times, until it's late.
        let (new, mut all) = (room(5000), all[..20].to_vec());
        all.push(new.clone());
        assert!(super::next_to_ask(&mut asked, &all, now).contains(&new));
        let often = (0..50).map(|_| super::next_to_ask(&mut asked, &all, now).len());
        assert!(often.sum::<usize>() < 80);
        assert!(super::next_to_ask(&mut asked, &all, now).is_empty());
        let later = now + Duration::from_secs(7 * 60 * 60);
        assert_eq!(super::next_to_ask(&mut asked, &all, later).len(), 10);
    }

    #[test]
    fn another_group_is_no_correction_of_the_one_before() {
        let (ann, ben) = (user_id!("@ann:x").to_owned(), user_id!("@ben:x").to_owned());
        let lost = super::Lost {
            user: None,
            name: Some("Family".to_owned()),
            people: vec![ann.clone()],
            before: Default::default(),
            at: std::time::Instant::now(),
        };
        assert!(lost.is_corrected_to("The family", std::slice::from_ref(&ann)));
        assert!(lost.is_corrected_to("Family", &[ann.clone(), ben.clone()]));
        assert!(!lost.is_corrected_to("Family", &[ann]));
        assert!(!lost.is_corrected_to("Work", &[ben]));
    }

    #[test]
    fn the_list_of_chats_holds_only_what_its_line_shows() {
        let mut long = json!({
            "kind": "message", "type": "file", "text": "అ".repeat(20_000), "reply": { "event": "$1" },
            "file": { "name": "plan.pdf", "source": { "url": "mxc://x/1" }, "waveform": [1, 2] },
        });
        super::only_a_line(&mut long);
        let text = "అ".repeat(1000);
        let short = json!({ "kind": "message", "type": "file", "text": text, "file": { "name": "plan.pdf" } });
        assert_eq!(long, short);
        let mut nothing = json!(null);
        super::only_a_line(&mut nothing);
        assert!(nothing.is_null());
    }

    /// An admin who goes can leave a group in which nobody writes, or in which somebody is an admin without a word.
    #[test]
    fn an_admin_puts_right_what_another_one_changed() {
        use super::as_it_should_be;
        let (friend, gone) = ("@friend:x", user_id!("@gone:x").to_owned());
        let good = json!({
            "users": { "@ann:x": 100 }, "users_default": 0, "events_default": 0, "state_default": 50,
            "ban": 50, "kick": 50, "redact": 50, "invite": 0, "historical": 100,
            "events": { "io.github.orion2809.people": 0, "org.matrix.msc3401.call.member": 0, "m.room.name": 50,
                "m.room.tombstone": 150, "io.github.orion2809.disappearing": 50 },
        });
        let one = std::slice::from_ref(&gone);
        assert_eq!(as_it_should_be(good.clone(), Some(100), one), good);
        let mut bad = good.clone();
        for what in ["ban", "kick", "redact", "state_default"] {
            bad[what] = 49.into();
        }
        bad["events_default"] = 100.into();
        bad["events"]["io.github.orion2809.people"] = 100.into();
        bad["events"]["org.matrix.msc3401.call.member"] = 100.into();
        bad["events"]["m.room.name"] = "50".into();
        bad["events"]["m.room.encrypted"] = 100.into();
        bad["users"][friend] = 49.into();
        assert_eq!(as_it_should_be(bad.clone(), Some(100), one), good);
        // The server refuses a list in which an admin changes more than they may.
        bad["users"]["@high:x"] = 100.into();
        bad["users"][gone.as_str()] = 100.into();
        bad["kick"] = 150.into();
        let now = as_it_should_be(bad.clone(), Some(100), one);
        assert_eq!(
            (&now["kick"], &now["users"]["@gone:x"]),
            (&json!(150), &json!(100))
        );
        assert_eq!(now["users"].get(friend), None);
        // Whoever made the group may.
        let now = as_it_should_be(bad, None, one);
        assert_eq!(
            (&now["kick"], now["users"].get("@gone:x")),
            (&json!(50), None)
        );
        assert_eq!(now["users"]["@high:x"], 100);
        // An app from before there were words.
        let mut old = good.clone();
        let events = old["events"].as_object_mut().unwrap();
        events.remove("io.github.orion2809.people");
        events.remove("org.matrix.msc3401.call.member");
        assert_eq!(as_it_should_be(old, None, &[]), good);
    }

    #[test]
    fn nobody_fills_the_list_with_invitations() {
        let one =
            |who: &str, invited: bool| json!({ "invited": invited, "inviter": { "user_id": who } });
        let mut rooms = vec![one("@spam:x", true); 5000];
        rooms.push(one("@ann:x", true));
        rooms.extend((0..200).map(|n| one(&format!("@spam{n}:x"), true)));
        rooms.push(one("", false));
        // Somebody the user knows, further down.
        rooms.push(json!({ "invited": false, "contact": "@cid:x" }));
        rooms.push(one("@cid:x", true));
        super::only_some_invitations(&mut rooms);
        let of = |who: &str| {
            rooms
                .iter()
                .filter(|room| room["inviter"]["user_id"] == who)
                .count()
        };
        assert_eq!(
            (
                of("@spam:x"),
                of("@ann:x"),
                of(""),
                of("@cid:x"),
                rooms.len()
            ),
            (4, 1, 1, 1, 63)
        );
        assert_eq!(super::shortened("ä".repeat(60_000)).chars().count(), 256);
        assert_eq!(super::shortened("Garden".to_owned()), "Garden");
    }

    /// Synapse only says `M_UNKNOWN` then.
    #[test]
    fn a_group_that_begins_too_large_says_what_helps() {
        let answer = || crate::Error::new("server", "The server answered: M_UNKNOWN");
        let said = super::too_many_at_once(answer(), 61);
        assert_eq!(said.code, "too_many_at_once");
        assert!(said.message.contains("Start with 50"));
        let said = super::too_many_at_once(answer(), 3);
        assert!(said.message.contains("wait a while"));
        assert_eq!(super::too_many_at_once(answer(), 0).code, "server");
        let offline = crate::Error::new("offline", "The server can’t be reached.");
        assert_eq!(super::too_many_at_once(offline, 61).code, "offline");
    }

    /// The clock of this device is a second behind the server's, or before it.
    #[test]
    fn who_came_after_a_message_goes_by_the_order_in_the_chat() {
        let ann = user_id!("@ann:x");
        let member = |at: u64, now: &str, was: Option<&str>| {
            let was = was.map(|was| json!({ "membership": was }));
            let event = json!({
                "type": "m.room.member", "state_key": ann, "content": { "membership": now },
                "unsigned": { "prev_content": was },
            });
            (at, event)
        };
        let message = |at: u64| (at, json!({ "type": "m.room.message", "content": {} }));
        let came = |last: u64, sent: u64, events: Vec<(u64, serde_json::Value)>| {
            let place = events
                .iter()
                .position(|(_, one)| one["type"] == "m.room.message");
            let newer = [(ann.to_owned(), last)].into();
            let (came, is_settled) = super::who_came(&newer, sent, place, events.into_iter());
            assert!(is_settled);
            !came.is_empty()
        };
        let there = [
            member(9_000, "invite", None),
            member(10_000, "join", Some("invite")),
        ];
        for sent in [9_500, 10_500, 11_500] {
            // She was there, whatever the clocks say.
            let mut all = there.to_vec();
            all.push(message(sent));
            assert!(!came(10_000, sent, all), "{sent}");
            // She wasn't.
            let mut all = there.to_vec();
            all.insert(0, message(sent));
            assert!(came(10_000, sent, all), "{sent}");
        }
        // She was invited before, and she has a new name since.
        let [invited, joined] = there;
        assert!(!came(
            10_000,
            9_900,
            vec![invited, message(9_900), joined.clone()]
        ));
        let renamed = member(20_000, "join", Some("join"));
        assert!(!came(
            20_000,
            11_000,
            vec![joined.clone(), message(11_000), renamed]
        ));
        // She left, and came back since.
        let back = member(20_000, "join", Some("leave"));
        let left = member(10_500, "leave", Some("join"));
        assert!(came(
            20_000,
            11_000,
            vec![joined, left, message(11_000), back]
        ));
    }

    use super::{address, all_at_once, in_short, may_change_roles, with_level};
    use crate::Error;

    #[test]
    fn a_role_changes_and_the_rest_of_the_list_stays() {
        let list =
            json!({ "users": { "@ann:x": 100, "@ben:x": 100 }, "users_default": 0, "new": [1] });
        let more = with_level(list.clone(), user_id!("@zoe:x"), 100).unwrap();
        assert_eq!(
            more["users"],
            json!({ "@ann:x": 100, "@ben:x": 100, "@zoe:x": 100 })
        );
        assert_eq!(more["new"], json!([1]));
        let less = with_level(list, user_id!("@ben:x"), 0).unwrap();
        assert_eq!(less["users"], json!({ "@ann:x": 100 }));
        assert!(with_level(json!("?"), user_id!("@ben:x"), 0).is_none());
        assert!(may_change_roles(&more, user_id!("@zoe:x")));
        assert!(!may_change_roles(&less, user_id!("@ben:x")));
        let strict = json!({ "users": { "@ben:x": 60 }, "events": { "m.room.power_levels": 100 } });
        assert!(!may_change_roles(&strict, user_id!("@ben:x")));
    }

    #[test]
    fn an_address_is_understood_however_someone_writes_it() {
        for typed in [
            "@zara:example.org",
            " @Zara:Example.org ",
            "zara:example.org",
            "https://matrix.to/#/@zara:example.org",
            "https://matrix.to/#/%40zara%3Aexample.org?via=example.org",
            "My address is @zara:example.org, write to me",
        ] {
            assert_eq!(address(typed).unwrap(), "@zara:example.org", "{typed}");
        }
        assert_eq!(
            address("zara:example.org:8448").unwrap(),
            "@zara:example.org:8448"
        );
        for typed in [
            "@zara:example.org.",
            "<@zara:example.org>",
            "(@zara:example.org),",
            "“@zara:example.org”!",
            "\u{200e}@zara:example.org\u{200e}",
            "\u{2068}zara:example.org\u{2069}",
        ] {
            assert_eq!(address(typed).unwrap(), "@zara:example.org", "{typed}");
        }
        assert!(all_at_once(Vec::new()).is_ok());
        let two = ["a", "b"].map(|words| Error::new("contact_blocked", words));
        assert_eq!(all_at_once(two.into()).unwrap_err().message, "a b");
        for typed in [
            "",
            "zara",
            "@zara",
            "zara:",
            ":example.org",
            "Zara: hello there",
            "@zara:example.org or @ben:example.org",
            "https://example.org",
        ] {
            assert_eq!(address(typed), None, "{typed}");
        }
        for typed in [
            "zara@example.org",
            " Write to me: zara@Example.org.",
            "(zara@example.org)",
            "\u{200b}zara@example.org",
        ] {
            let (found, _) = in_short(typed, "example.org");
            assert_eq!(found.as_deref(), Some("@zara:example.org"), "{typed}");
        }
        for typed in ["@zara", "@Zara.", "I’m @zara there"] {
            let (_, alone) = in_short(typed, "example.org");
            assert_eq!(alone.unwrap(), "@zara:example.org", "{typed}");
        }
        for typed in [
            "zara",
            "@",
            "zara@mail.example",
            "@zara or @ben",
            "@zara:example.org",
        ] {
            assert_eq!(in_short(typed, "example.org"), (None, None), "{typed}");
        }
    }
}
