//! Messages that delete themselves.
//!
//! Every message carries its own time inside the encryption. When it's over,
//! the device that sent the message deletes it for everyone. All devices stop
//! showing it on time by themselves. If the sender's stays offline, what the
//! server has goes with its other old messages: nobody else deletes it there,
//! because that would tell the sender when they're online.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use matrix_sdk::{
    Room,
    deserialized_responses::TimelineEvent,
    ruma::{
        EventId, MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, RoomId,
        events::relation::RelationType, serde::Raw,
    },
    send_queue::LocalEchoContent,
};
use matrix_sdk_base::crypto::olm::WRITTEN;
use matrix_sdk_ui::sync_service::State as SyncState;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    Active, Engine, Error, Result,
    endings::{Kept, Which},
};

/// Inside the encrypted message: seconds until it disappears.
pub(crate) const EXPIRES_IN: &str = "io.github.orion2809.expires_in";
/// Nobody waits longer than a year, and sums with it can't overflow.
pub(crate) const LONGEST: u64 = 366 * 24 * 60 * 60;
/// An hour, for clocks that nobody is sure of.
const GRACE: u64 = 60 * 60 * 1000;
const DAY: u64 = 24 * 60 * 60 * 1000;
const TRY_AGAIN: Duration = Duration::from_secs(30);
/// So long after its end the server is asked to delete a message.
const A_LITTLE_LATER: Duration = Duration::from_secs(8);
const TOLD_NOBODY: &str = "told_nobody";
const NOT_SOON: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Ending {
    pub(crate) room: OwnedRoomId,
    /// Milliseconds since 1970.
    at: u64,
    own: bool,
    /// Someone took it back. This is the rest of that work, if it was cut short.
    #[serde(default)]
    taken_back: bool,
    /// The user heard that it didn't work. So it goes on only if the server did get it.
    #[serde(default)]
    if_begun: bool,
    /// Nothing of it is left on this device.
    #[serde(default)]
    emptied: bool,
    /// Its edits. Once they're emptied nothing says any more what they belonged to.
    #[serde(default)]
    edits: Vec<OwnedEventId>,
    /// The end by the server's clock, for when this device's clock was set meanwhile.
    #[serde(default)]
    there: Option<u64>,
    /// How far the server's clock was ahead of the one here when this was written down, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ahead: Option<i64>,
    /// Since when this device's clock says that it's over and the server's doesn't.
    #[serde(default)]
    doubt: Option<u64>,
    /// This device's clock was wrong by days when this was worked out, so both ends are.
    #[serde(default)]
    unclear: bool,
    /// The server has done its part. Only the others have to hear of it.
    #[serde(default)]
    untold: bool,
    /// They have, and only something that it said before is still at the server.
    #[serde(default)]
    told: bool,
}

/// How far the server's clock is ahead, for an [`Ending`] of a message that was written then.
///
/// If whoever wrote it had the same time as this device, a server that is off by hours has just begun with that.
fn ahead_for(written: Option<u64>) -> i64 {
    unless_they_agree(now(), written, crate::clock::usually_ahead())
}

fn unless_they_agree(now: u64, written: Option<u64>, ahead: i64) -> i64 {
    const SOON: u64 = 5 * 60 * 1000;
    let agree = written.is_some_and(|written| written.abs_diff(now) < SOON);
    if agree && ahead.unsigned_abs() > GRACE {
        0
    } else {
        ahead
    }
}

impl Ending {
    fn taken_back(room: &Room) -> Self {
        Self {
            room: room.room_id().to_owned(),
            at: now(),
            own: true,
            taken_back: true,
            if_begun: false,
            emptied: false,
            edits: vec![],
            there: None,
            ahead: None,
            doubt: None,
            unclear: false,
            untold: false,
            told: false,
        }
    }

    /// Whether the server's clock says that it's over too, or nobody has to ask it.
    ///
    /// Not if it says so only because it went on by hours since the message came. A server could empty what nobody
    /// has read yet with one false time, and have the writer's own app delete it for everybody.
    fn agrees(&self, now: u64, there: Option<u64>) -> bool {
        // The clocks differ a little, and the server tells its time in whole seconds.
        const A_LITTLE: u64 = 60_000;
        let Some(end) = self.there else { return true };
        let as_then = self.ahead.map(|ahead| now.saturating_add_signed(ahead));
        there.is_some_and(|there| end <= as_then.unwrap_or(there).min(there) + A_LITTLE)
    }

    /// Whether it's over whatever this device's clock shows. Whoever holds the device could set that back, and
    /// what was to go in an hour would stay for weeks. `latest` can be too late by as much as a server may be wrong.
    fn is_surely_over(&self, latest: u64) -> bool {
        !self.unclear
            && self
                .there
                .is_some_and(|end| end.saturating_add(DAY + 2 * GRACE) <= latest)
    }

    /// Whether to leave the message alone for now, though this device's clock says that it's over.
    /// The server can't put the end off for more than a day.
    ///
    /// A clock that jumps twice would end that day at once. So the app has to have run for an hour as well since it
    /// began to doubt, which is `ran`.
    fn is_doubtful(&mut self, now: u64, there: Option<u64>, latest: u64, ran: Duration) -> bool {
        if self.emptied || self.agrees(now, there) || self.is_surely_over(latest) {
            return false;
        }
        // If it's set back a little, that's another day.
        let since = self.doubt.filter(|since| *since <= now);
        let since = *self.doubt.insert(since.unwrap_or(now));
        now < since.saturating_add(DAY) || ran < Duration::from_millis(GRACE)
    }
}

/// What is going to disappear, kept in the encrypted store.
#[derive(Default)]
pub(crate) struct Endings {
    list: tokio::sync::Mutex<Option<Kept>>,
    changed: tokio::sync::Notify,
    /// What someone is taking back right now.
    at_work: std::sync::Mutex<HashSet<Which>>,
    /// Held while the server is asked what it did while this device was away.
    online: Arc<tokio::sync::Mutex<()>>,
    /// Held while the server is asked to delete what has gone from here.
    server: Arc<tokio::sync::Mutex<()>>,
    /// When to ask it again.
    again: std::sync::Mutex<HashMap<Which, Instant>>,
    /// Since when this run of the app doubts that they're over.
    doubted: std::sync::Mutex<HashMap<Which, Instant>>,
}

impl Endings {
    fn is_at_work(&self, which: &Which) -> bool {
        self.at_work.lock().expect("not poisoned").contains(which)
    }

    /// How long until the server is asked again, or nothing if it's time.
    fn when(&self, which: &Which) -> Option<Duration> {
        let again = self.again.lock().expect("not poisoned");
        let left = again.get(which)?.saturating_duration_since(Instant::now());
        (!left.is_zero()).then_some(left)
    }

    /// How long this run of the app has doubted that it's over.
    fn doubted(&self, which: &Which) -> Duration {
        let mut doubted = self.doubted.lock().expect("not poisoned");
        let since = doubted.entry(which.clone()).or_insert_with(Instant::now);
        since.elapsed()
    }

    fn is_sure_of(&self, which: &Which) {
        self.doubted.lock().expect("not poisoned").remove(which);
    }

    fn note_when(&self, which: &Which, again: Option<Duration>) {
        let mut all = self.again.lock().expect("not poisoned");
        match again {
            Some(again) => drop(all.insert(which.clone(), Instant::now() + again)),
            None => drop(all.remove(which)),
        }
    }
}

struct AtWork<'a>(&'a Endings, Which);

impl<'a> AtWork<'a> {
    fn on(endings: &'a Endings, which: Which) -> Self {
        let mut all = endings.at_work.lock().expect("not poisoned");
        all.insert(which.clone());
        Self(endings, which)
    }
}

impl Drop for AtWork<'_> {
    fn drop(&mut self) {
        self.0.at_work.lock().expect("not poisoned").remove(&self.1);
    }
}

pub(crate) fn now() -> u64 {
    millis(SystemTime::now())
}

/// Since 1970.
pub(crate) fn millis(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_millis() as u64
}

/// The time of an event, for the interface. The server writes it, and one that
/// no calendar knows would stop the interface from drawing anything.
pub(crate) fn sane(at: u64) -> u64 {
    // If the clock here was set back, a new message isn't from days to come.
    let now = crate::clock::words_until();
    // Clocks differ a little.
    if at > now + 24 * 60 * 60 * 1000 {
        now
    } else {
        at
    }
}

/// When a message was sent. The server could give a time from long ago, and then it would go before
/// anybody has read it. Its sender's own devices would even sign its deletion, for everyone. So it
/// counts from the later one of what the server says and what stands inside the encryption.
fn sent(event: &Value) -> Option<u64> {
    let at = sane(event["origin_server_ts"].as_u64()?);
    Some(
        event[WRITTEN]
            .as_u64()
            .map_or(at, |written| at.max(sane(written))),
    )
}

/// When this message disappears by the clock of this device, in milliseconds since 1970.
pub(crate) fn expires_at<T>(event: &Raw<T>) -> Option<u64> {
    let json: Value = event.deserialize_as_unchecked().ok()?;
    // Zero means none, as in the setting of a chat. It would only make a noise otherwise, and never show.
    let seconds = json["content"][EXPIRES_IN].as_u64()?.min(LONGEST);
    let seconds = Some(seconds).filter(|seconds| *seconds > 0)?;
    let end = sent(&json)? + seconds * 1000;
    Some(crate::clock::here(end))
}

/// The same, and by the server's clock.
pub(crate) fn ends<T>(event: &Raw<T>) -> Option<(u64, u64)> {
    let json: Value = event.deserialize_as_unchecked().ok()?;
    let seconds = json["content"][EXPIRES_IN].as_u64()?.min(LONGEST);
    Some((expires_at(event)?, sent(&json)? + seconds * 1000))
}

pub(crate) fn is_over<T>(event: &Raw<T>) -> bool {
    expires_at(event).is_some_and(|at| at <= now())
}

/// An edit carries no time of its own. The first version has it. If that isn't here, the time that
/// holds in this chat counts.
pub(crate) async fn edits_what_is_over<T>(room: &Room, event: &Raw<T>) -> bool {
    let json: Value = event.deserialize_as_unchecked().unwrap_or_default();
    let relation = &json["content"]["m.relates_to"];
    let first = relation["event_id"]
        .as_str()
        .filter(|_| relation["rel_type"] == "m.replace")
        .and_then(|id| EventId::parse(id).ok());
    let Some(first) = first else { return false };
    if let Some(first) = on_this_device(room, &first).await {
        return is_over(first.raw()) || is_deleted(first.raw());
    }
    let sent = sent(&json).unwrap_or(0);
    let seconds = crate::rooms::disappearing(room).await;
    seconds.is_some_and(|seconds| sent + seconds * 1000 <= crate::clock::there())
}

/// The same for a change that hasn't left this device.
pub(crate) async fn changes_what_is_over<T>(
    room: &Room,
    content: &Raw<T>,
    at: MilliSecondsSinceUnixEpoch,
) -> bool {
    let mut content: Value = content.deserialize_as_unchecked().unwrap_or_default();
    // The list of chats has only the new words, with the message that they are for.
    if let Some(first) = content["nacre.changes"].as_str() {
        content["m.relates_to"] = json!({ "rel_type": "m.replace", "event_id": first });
    }
    match Raw::new(&json!({ "content": content, "origin_server_ts": at })) {
        Ok(event) => edits_what_is_over(room, &event).await,
        Err(_) => false,
    }
}

/// This device's own copy of a message. Asking the server for one that isn't here would tell it which
/// messages belong together, or what someone was looking for.
pub(crate) async fn on_this_device(room: &Room, event: &EventId) -> Option<TimelineEvent> {
    here_for_sure(room, event).await.ok().flatten()
}

/// The same for whoever goes by it that a message isn't here. If it can't be read right now, nobody knows.
pub(crate) async fn here_for_sure(room: &Room, event: &EventId) -> Result<Option<TimelineEvent>> {
    let client = room.client();
    let cache = client.event_cache();
    let cache = cache.ok_or_else(|| internal("There’s no event cache"))?;
    let (cache, _guard) = cache.room(room.room_id()).await.map_err(internal)?;
    cache.find_event(event).await.map_err(internal)
}

/// The edits of a message that aren't deleted yet.
///
/// Anyone can say that they edited it. The sender can't delete what others wrote. And this device
/// signs that its owner deletes the event, so the server can't be the one who says which: what isn't
/// from inside the encryption doesn't count.
pub(crate) async fn edits_of(room: &Room, event: &EventId) -> Result<Vec<OwnedEventId>> {
    let client = room.client();
    let cache = client.event_cache();
    let cache = cache.ok_or_else(|| internal("There’s no event cache"))?;
    let (cache, _guard) = cache.room(room.room_id()).await.map_err(internal)?;
    let related = cache
        .find_event_with_relations(event, Some(vec![RelationType::Replacement]))
        .await
        .map_err(internal)?;
    let Some((message, edits)) = related else {
        return Ok(vec![]);
    };
    let is_real = |edit: &TimelineEvent| {
        let encrypted = edit.encryption_info();
        encrypted.is_some_and(|info| Some(&info.sender) == message.sender().as_ref())
            && edit.sender() == message.sender()
            && !is_deleted(edit.raw())
    };
    let edits = edits.into_iter().filter(is_real);
    Ok(edits
        .filter_map(|edit| edit.event_id().map(ToOwned::to_owned))
        .collect())
}

/// The reactions to this message that are here. What somebody answered with says something about it.
pub(crate) async fn reactions_to(room: &Room, event: &EventId) -> Result<Vec<OwnedEventId>> {
    let client = room.client();
    let cache = client.event_cache();
    let cache = cache.ok_or_else(|| internal("There’s no event cache"))?;
    let (cache, _guard) = cache.room(room.room_id()).await.map_err(internal)?;
    let related = cache
        .find_event_with_relations(event, Some(vec![RelationType::Annotation]))
        .await
        .map_err(internal)?;
    let all = related.map(|(_, all)| all).unwrap_or_default();
    // Of one that isn't open yet only the server says what it belongs to, and it would be gone for good.
    let all = all
        .into_iter()
        .filter(|one| one.encryption_info().is_some() && !is_deleted(one.raw()));
    Ok(all
        .filter_map(|one| one.event_id().map(ToOwned::to_owned))
        .collect())
}

/// No server forgets a message sooner than this.
const SURELY_KEPT: u64 = 30_000;

/// Whether the server may have forgotten this event.
pub(crate) async fn is_old(room: &Room, event: &EventId) -> bool {
    let sent = on_this_device(room, event)
        .await
        .and_then(|known| known.timestamp());
    sent.is_none_or(|sent| crate::clock::there().saturating_sub(sent.get().into()) > SURELY_KEPT)
}

/// Delete a message for everyone, with every earlier version of it. The server
/// can't tell which events are edits, so this device has to.
///
/// An error is about the message itself. `false` means that an earlier version
/// of it is still there and that trying again can help.
///
/// The server forgets messages after some weeks, and what it says about one
/// that it has forgotten changes nothing on the other devices. So they're
/// told `by_hand`, when it wasn't just the time of the message that is over.
async fn delete_on_the_server(
    room: &Room,
    event: &EventId,
    is_gone: bool,
    edits: &[OwnedEventId],
    by_hand: bool,
) -> Result<bool> {
    // Without it the others wouldn't believe that the message was deleted.
    let keys = room.client().encryption().cross_signing_status().await;
    if !keys.is_some_and(|keys| keys.has_self_signing) {
        return Err(Error::new(
            "device_not_approved",
            "Approve this device first.",
        ));
    }
    let mut nobody_heard = false;
    // On a second try the message itself may be gone already.
    if !is_gone {
        let answer = room.redact(event, None, None).await.map_err(Error::from);
        let told = match &answer {
            Err(error) if error.code != "not_found" => false,
            _ => {
                let told = match by_hand && is_old(room, event).await {
                    true => room.tell_deletion_if_forgotten(event).await,
                    false => Ok(false),
                };
                nobody_heard = told.as_ref().is_err_and(crate::timeline::is_refused);
                nobody_heard || told?
            }
        };
        if !told {
            answer?;
        }
    }
    let mut all = true;
    for edit in edits {
        if let Err(error) = room.redact(edit, None, None).await.map_err(Error::from)
            && !is_final(&error)
        {
            tracing::info!("An earlier version couldn't be deleted yet: {error}");
            all = false;
        }
    }
    if nobody_heard {
        return Err(Error::new(
            TOLD_NOBODY,
            "It’s gone from this device. The others hear of it once something can be sent to this chat again.",
        ));
    }
    Ok(all)
}

/// Whether the server will give the same answer next time.
fn is_final(error: &Error) -> bool {
    ["forbidden", "not_found"].contains(&error.code)
}

pub(crate) fn is_deleted<T>(event: &Raw<T>) -> bool {
    let content = event.get_field::<Value>("content").ok().flatten();
    content.is_some_and(|content| content.as_object().is_some_and(Map::is_empty))
}

/// Whether this device's own copy of a message was deleted.
pub(crate) async fn is_deleted_here(room: &Room, event: &EventId) -> bool {
    let known = on_this_device(room, event).await;
    known.is_some_and(|known| is_deleted(known.raw()))
}

pub(crate) fn internal(error: impl ToString) -> Error {
    crate::error::unforeseen(error.to_string())
}

impl Active {
    /// Timers stand still while a device sleeps, so it looks at once when it's back.
    pub(crate) fn look_at_endings(&self) {
        self.endings.changed.notify_one();
    }
}

impl Engine {
    pub(crate) fn watch_disappearing(&self, active: &Arc<Active>) {
        /// Each message that ends wakes this up, and the server would get several questions for each.
        const ASKED_AGAIN: u64 = 15 * 60 * 1000;
        let (engine, weak) = (self.clone(), Arc::downgrade(active));
        active.spawn(async move {
            let asked = Arc::new(AtomicU64::new(0));
            loop {
                let Some(active) = weak.upgrade() else { return };
                let wait = engine.end_what_is_over(&active).await;
                let question = crate::own::next_question(&active.client).await;
                let wait = question.map_or(wait, |question| wait.min(question));
                let pause = question.map_or(ASKED_AGAIN, |one| one.as_millis() as u64);
                // Not here: the server can take long for it, and what ends meanwhile would stay.
                if matches!(active.sync.state().get(), SyncState::Running)
                    && now().abs_diff(asked.load(Ordering::Relaxed))
                        > pause.min(ASKED_AGAIN) - 10_000
                    && let Ok(turn) = active.endings.online.clone().try_lock_owned()
                {
                    let (engine, weak, asked) =
                        (engine.clone(), Arc::downgrade(&active), asked.clone());
                    active.spawn(async move {
                        let _turn = turn;
                        if let Some(active) = weak.upgrade() {
                            // What didn't work is tried again with the next look.
                            if engine.note_online(&active).await {
                                asked.store(now(), Ordering::Relaxed);
                            }
                        }
                    });
                }
                let endings = active.endings.clone();
                drop(active);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => (),
                    _ = endings.changed.notified() => (),
                }
            }
        });
    }

    /// Delete what is due. Returns how long to sleep.
    async fn end_what_is_over(&self, active: &Arc<Active>) -> Duration {
        let mut wait = Duration::from_secs(60 * 60);
        let mut gone = Vec::new();
        let mut due = Vec::new();
        let mut at_the_server = Vec::new();
        // The list of chats goes by this device's clock alone, and has to hear when that is right.
        let mut tell = false;
        let latest = crate::clock::latest();
        active
            .change_endings(|all| {
                let mut later = Vec::new();
                let now = now();
                for (which, ending) in all.iter() {
                    if ending.at <= now || ending.is_surely_over(latest) {
                        due.push((which.clone(), ending.clone()));
                        continue;
                    }
                    wait = wait.min(Duration::from_millis(ending.at - now));
                    if ending.doubt.is_some() {
                        later.push((which.clone(), ending.clone()));
                    }
                }
                tell = !later.is_empty();
                for (which, mut ending) in later {
                    ending.doubt = None;
                    // The hour begins anew with the next doubt.
                    active.endings.is_sure_of(&which);
                    all.insert(which.1, ending);
                }
            })
            .await;
        for (which, mut ending) in due {
            let id = &which.1;
            if active.endings.is_at_work(&which) {
                continue;
            }
            if ending.unclear && !crate::clock::is_far_off() {
                active.reckon_anew(id, &mut ending).await;
                if let Some(left) = ending.at.checked_sub(now()).filter(|left| *left > 0) {
                    wait = wait.min(Duration::from_millis(left));
                    continue;
                }
            }
            // What is emptied here can't be brought back. A clock that is wrong for a moment, with
            // a battery that was empty or a date set by hand, is no reason for that.
            let before = ending.doubt;
            let ran = active.endings.doubted(&which);
            if ending.is_doubtful(now(), crate::clock::there_for_sure(), latest, ran) {
                if ending.doubt != before {
                    active.put_ending(&which.0, id, Some(ending)).await;
                    tell = true;
                }
                wait = wait.min(TRY_AGAIN);
                continue;
            }
            active.endings.is_sure_of(&which);
            let Some(room) = active.client.get_room(&ending.room) else {
                active.forget_files_of(&ending.room, id).await;
                gone.push(which);
                continue;
            };
            // First everything goes from this device. The server can take half a minute for each.
            if !ending.if_begun && !ending.emptied {
                match active.empty_and_note(&room, id, &mut ending).await {
                    Ok(()) => (),
                    Err(error) => {
                        tracing::warn!("A message that is over is still here: {error}");
                        wait = wait.min(TRY_AGAIN);
                        continue;
                    }
                }
            }
            match active.endings.when(&which) {
                Some(later) => wait = wait.min(later),
                None => at_the_server.push((room, which, ending)),
            }
        }
        // Not here, or what ends meanwhile would wait for it.
        // One's own first: only this device sees to those.
        at_the_server.sort_by_key(|(_, _, ending)| !ending.own);
        // Those of others in parts, so that one's own that are over meanwhile don't wait for all of them.
        let own = at_the_server.partition_point(|(_, _, ending)| ending.own);
        at_the_server.truncate(own + 50);
        if !at_the_server.is_empty()
            && let Ok(turn) = active.endings.server.clone().try_lock_owned()
        {
            let (engine, weak) = (self.clone(), Arc::downgrade(active));
            active.spawn(async move {
                let _turn = turn;
                for (room, which, ending) in at_the_server {
                    let Some(active) = weak.upgrade() else { return };
                    let again = engine
                        .end_at_the_server(&active, &room, &which.1, ending)
                        .await;
                    active.endings.note_when(&which, again);
                    if again.is_none() {
                        active.put_ending(&which.0, &which.1, None).await;
                    }
                }
                if let Some(active) = weak.upgrade() {
                    active.look_at_endings();
                }
            });
        }
        if !gone.is_empty() {
            active
                .change_endings(|all| gone.iter().for_each(|(room, id)| all.remove(room, id)))
                .await;
        }
        if tell && let Ok(list) = crate::rooms::room_list(active).await {
            self.emit("rooms.list", list);
        }
        wait
    }

    /// Returns when to try again, or nothing once it's done.
    async fn end_at_the_server(
        &self,
        active: &Active,
        room: &Room,
        id: &EventId,
        mut ending: Ending,
    ) -> Option<Duration> {
        if ending.if_begun {
            match room.event(id, None).await {
                Ok(event) if is_deleted(event.raw()) => (),
                Ok(_) => return None,
                Err(error) => return (!is_final(&error.into())).then_some(TRY_AGAIN),
            }
            if !ending.emptied
                && let Err(error) = active.empty_and_note(room, id, &mut ending).await
            {
                tracing::warn!("A message that is over is still here: {error}");
                return Some(TRY_AGAIN);
            }
        }
        // What others wrote is their device's to delete there, or the server's own after its days. If this one did
        // it, they'd see when it's online: a message that nobody sees here is enough to ask for that.
        if !ending.own {
            return None;
        }
        // Where it's still open it would say for a moment that somebody deleted it: clocks differ by some seconds. Here
        // it's gone already.
        if !ending.taken_back && !ending.untold {
            // With a clock that was set back since, it's over for longer than it seems.
            let over = now().checked_sub(ending.at).map(Duration::from_millis);
            if let Some(over) = over.filter(|over| *over < A_LITTLE_LATER) {
                return Some(A_LITTLE_LATER - over);
            }
        }
        if ending.untold {
            // Whoever isn't there any more can tell nobody.
            let goes_on = now().saturating_sub(ending.at) < 30 * DAY
                && room.state() == matrix_sdk::RoomState::Joined;
            let before = (ending.told, ending.edits.len());
            let mut next = None;
            // Each try would leave another deletion at the server otherwise.
            if !ending.told {
                // Whoever started over on another device has to be approved first, and signs nothing until then.
                let can_say = room.client().encryption().cross_signing_status().await;
                let can_say = can_say.is_some_and(|keys| keys.has_self_signing);
                next = match room.tell_deletion_if_forgotten(id).await {
                    Ok(told) if told || can_say => {
                        ending.told = true;
                        None
                    }
                    Ok(_) => Some(NOT_SOON),
                    Err(error) if crate::timeline::is_refused(&error) => Some(NOT_SOON),
                    Err(error) => {
                        tracing::info!("The others hear later that a message was deleted: {error}");
                        Some(TRY_AGAIN)
                    }
                };
            }
            // What it said before can still be at the server.
            let mut left = Vec::new();
            for edit in std::mem::take(&mut ending.edits) {
                if let Err(error) = room.redact(&edit, None, None).await.map_err(Error::from)
                    && !is_final(&error)
                {
                    left.push(edit);
                }
            }
            if !left.is_empty() {
                next = Some(TRY_AGAIN);
            }
            ending.edits = left;
            if (ending.told, ending.edits.len()) != before {
                active.put_ending(room.room_id(), id, Some(ending)).await;
            }
            return next.filter(|_| goes_on);
        }
        match delete_on_the_server(room, id, false, &ending.edits, ending.taken_back).await {
            Ok(true) => None,
            Err(error) if is_final(&error) => None,
            Ok(false) => Some(TRY_AGAIN),
            // This user has something to settle there first, and maybe never does.
            Err(error) if error.code == TOLD_NOBODY => {
                ending.untold = true;
                let at = ending.at;
                active.put_ending(room.room_id(), id, Some(ending)).await;
                (now().saturating_sub(at) < 30 * DAY).then_some(NOT_SOON)
            }
            Err(error) => {
                tracing::info!("A message couldn't be deleted yet: {error}");
                Some(TRY_AGAIN)
            }
        }
    }
}

impl Active {
    /// This device's clock was set, or the server's was heard for the first time. What ends then can end
    /// earlier. That it isn't over yet, the server's clock says anyway.
    ///
    /// `set_back` is by how much, in milliseconds. Without that the messages would stay for so much longer, see
    /// [`Ending::agrees`]. That it was set forward can't be told from a device that slept.
    pub(crate) async fn reckon_endings_anew(&self, set_back: i64) {
        self.change_endings(|all| {
            if set_back > 0 {
                let set = |(id, one): (&Which, &Ending)| {
                    let ahead = Some(one.ahead?.saturating_add(set_back));
                    Some((
                        id.1.clone(),
                        Ending {
                            ahead,
                            ..one.clone()
                        },
                    ))
                };
                for (id, ending) in all.iter().filter_map(set).collect::<Vec<_>>() {
                    all.insert(id, ending);
                }
            }
            let earlier = |((_, id), ending): (&Which, &Ending)| {
                let at = crate::clock::here(ending.there?);
                let ending = ending.clone();
                (at < ending.at).then(|| (id.clone(), Ending { at, ..ending }))
            };
            for (id, ending) in all.iter().filter_map(earlier).collect::<Vec<_>>() {
                all.insert(id, ending);
            }
        })
        .await;
        self.endings.changed.notify_one();
    }

    /// Empties it here, and remembers that it's done.
    async fn empty_and_note(&self, room: &Room, id: &EventId, ending: &mut Ending) -> Result<()> {
        // Its edits are written down first. Once they're empty, nothing says any more that they belong to it, and the
        // app can be closed in the middle.
        let before = ending.edits.len();
        for edit in edits_of(room, id).await? {
            if !ending.edits.contains(&edit) {
                ending.edits.push(edit);
            }
        }
        if ending.edits.len() != before {
            let ending = ending.clone();
            self.change_endings(|all| all.insert(id.to_owned(), ending))
                .await;
        }
        self.empty_here(room, id, ending).await?;
        let ending = ending.clone();
        self.change_endings(|all| all.insert(id.to_owned(), ending))
            .await;
        Ok(())
    }

    /// Take what a message said off this device, with its edits and files.
    async fn empty_here(&self, room: &Room, id: &EventId, ending: &mut Ending) -> Result<()> {
        if !ending.taken_back {
            crate::ended::remember(room, id, ending.at).await;
        }
        let are_gone = self.forget_files_of(room.room_id(), id).await;
        self.drop_what_waits_for(room, id).await;
        for edit in edits_of(room, id).await? {
            if !ending.edits.contains(&edit) {
                ending.edits.push(edit);
            }
        }
        let mut events = ending.edits.clone();
        events.extend(reactions_to(room, id).await?);
        events.push(id.to_owned());
        self.empty_copies(room, &events).await?;
        ending.emptied = are_gone;
        Ok(())
    }

    pub(crate) async fn empty_copies(&self, room: &Room, events: &[OwnedEventId]) -> Result<()> {
        // The record of the chat has its newest message too, and is made again only while someone
        // listens. After a start nobody does until the chat has news or is opened.
        if let Some(latest) = self.client.latest_events().await {
            let heard = latest.listen_to_room(room.room_id()).await;
            heard.map_err(internal)?;
        }
        let cache = self.client.event_cache();
        let cache = cache.ok_or_else(|| internal("There’s no event cache"))?;
        let (cache, _guard) = cache.room(room.room_id()).await.map_err(internal)?;
        cache.empty_our_copies(events).await.map_err(internal)
    }

    /// The clock is right again, so the message itself says when it ends.
    async fn reckon_anew(&self, id: &EventId, ending: &mut Ending) {
        let Some(room) = self.client.get_room(&ending.room) else {
            return;
        };
        let Some(event) = on_this_device(&room, id).await else {
            return;
        };
        let Some((at, there)) = ends(event.raw()) else {
            return;
        };
        (ending.at, ending.there) = (at, Some(there));
        ending.ahead = Some(ahead_for(None));
        (ending.unclear, ending.doubt) = (false, None);
        self.put_ending(&ending.room, id, Some(ending.clone()))
            .await;
    }

    /// A change that got here when this device's clock said that its message is over. It ends the way the
    /// message does: not before the server's clock says so too.
    pub(crate) async fn end_with<T>(&self, room: &Room, edit: &EventId, first: &Raw<T>, own: bool) {
        let Some((at, there)) = ends(first) else {
            return;
        };
        if self.ending_of(room.room_id(), edit).await.is_some() {
            return;
        }
        let ending = Ending {
            room: room.room_id().to_owned(),
            at,
            own,
            taken_back: false,
            if_begun: false,
            emptied: false,
            edits: vec![],
            there: Some(there),
            ahead: Some(ahead_for(None)),
            doubt: None,
            unclear: crate::clock::is_far_off(),
            untold: false,
            told: false,
        };
        self.put_ending(room.room_id(), edit, Some(ending)).await;
        self.endings.changed.notify_one();
    }

    /// Call `save_endings` after the last one.
    pub(crate) async fn remember_ending<T>(&self, room: &Room, id: &EventId, event: &Raw<T>) {
        let Some(at) = expires_at(event) else { return };
        if self.ending_of(room.room_id(), id).await.is_some() {
            return;
        }
        let json: Value = event.deserialize_as_unchecked().unwrap_or_default();
        let seconds = json["content"][EXPIRES_IN]
            .as_u64()
            .unwrap_or(0)
            .min(LONGEST);
        let there = sent(&json).unwrap_or(0);
        let ending = Ending {
            room: room.room_id().to_owned(),
            // The server writes the time of sending. It can't put the end off.
            at: at.min(now() + seconds * 1000),
            own: json["sender"] == json!(room.own_user_id()),
            taken_back: false,
            if_begun: false,
            emptied: false,
            edits: vec![],
            there: Some(there + seconds * 1000),
            ahead: Some(ahead_for(json[WRITTEN].as_u64())),
            doubt: None,
            unclear: crate::clock::is_far_off(),
            untold: false,
            told: false,
        };
        crate::ended::remember(room, id, ending.at).await;
        // A change of one that is older doesn't make it the newest.
        if crate::timeline::changes(event).is_none() {
            let newest = (id, there, ending.at);
            crate::ended::remember_newest(&self.client, &ending.room, newest).await;
        }
        self.with_endings(async |all| all.insert(id.to_owned(), ending))
            .await;
        self.endings.changed.notify_one();
    }

    /// Delete a message with all its versions because the user says so. That takes several requests,
    /// so it's written down first: if the app ends in between, the next start goes on.
    pub(crate) async fn take_back(&self, room: &Room, id: &EventId) -> Result<()> {
        let mut rest = Ending::taken_back(room);
        let at_work = AtWork::on(&self.endings, (room.room_id().to_owned(), id.to_owned()));
        rest.edits = edits_of(room, id).await?;
        // If it can't be written down, it's still worth a try.
        let before = self.ending_of(room.room_id(), id).await;
        self.put_ending(room.room_id(), id, Some(rest.clone()))
            .await;
        let is_gone = is_deleted_here(room, id).await;
        let result = delete_on_the_server(room, id, is_gone, &rest.edits, true).await;
        if result.is_ok() {
            self.drop_what_waits_for(room, id).await;
        }
        match &result {
            Ok(true) => {
                self.forget_files_of(room.room_id(), id).await;
                // The server can keep the news of it back. What was said goes from here all the same.
                let left = match self.empty_here(room, id, &mut rest).await {
                    Ok(()) => None,
                    Err(error) => {
                        tracing::warn!("A deleted message is still here: {error}");
                        Some(rest)
                    }
                };
                self.put_ending(room.room_id(), id, left).await;
            }
            Ok(false) => {
                self.forget_files_of(room.room_id(), id).await;
            }
            Err(error) if error.code == TOLD_NOBODY => {
                self.forget_files_of(room.room_id(), id).await;
                if let Err(error) = self.empty_here(room, id, &mut rest).await {
                    tracing::warn!("A deleted message is still here: {error}");
                }
                // It goes on from there, also with what didn't work here.
                rest.untold = true;
                self.put_ending(room.room_id(), id, Some(rest)).await;
            }
            // The app locked meanwhile. Nobody hears that it didn't work, so it goes on after that as if the app had ended.
            Err(_) if self.client.has_ended() => return result.map(|_| ()),
            // An answer that didn't get here says nothing about what the server did.
            Err(error) if error.may_have_worked() && before.is_none() => {
                rest.if_begun = true;
                self.put_ending(room.room_id(), id, Some(rest)).await;
            }
            Err(error) => {
                let mut before = before;
                // If the server did it all the same, nobody would find the changes any more that have to go with it.
                if let Some(before) = before.as_mut().filter(|_| error.may_have_worked()) {
                    rest.edits.retain(|one| !before.edits.contains(one));
                    before.edits.append(&mut rest.edits);
                }
                self.put_ending(room.room_id(), id, before).await;
            }
        }
        drop(at_work);
        self.endings.changed.notify_one();
        result.map(|_| ())
    }

    /// Somebody takes their own reactions back. They're written down first: they're gone from the screen at once, and if
    /// the app ends before the server has heard it, everybody would see them again.
    pub(crate) async fn taking_back<T>(
        &self,
        room: &Room,
        ids: &[OwnedEventId],
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let place = room.room_id();
        let _at_work: Vec<_> = ids
            .iter()
            .map(|id| AtWork::on(&self.endings, (place.to_owned(), id.clone())))
            .collect();
        for id in ids {
            self.put_ending(place, id, Some(Ending::taken_back(room)))
                .await;
        }
        let result = work.await;
        // Nobody reads it if the app locked at that moment.
        if result.is_ok() || !self.client.has_ended() {
            for id in ids {
                self.put_ending(place, id, None).await;
            }
        }
        result
    }

    /// A change that got out although its message is gone, for example from a device that didn't
    /// know. Its words are still on the server and with everyone else, so it goes there too.
    pub(crate) async fn take_back_late_change(&self, room: &Room, id: &EventId) {
        self.put_ending(room.room_id(), id, Some(Ending::taken_back(room)))
            .await;
        self.endings.changed.notify_one();
    }

    /// Changes of a message, and reactions to it, that weren't sent yet. When the message is gone,
    /// nobody should get them any more.
    pub(crate) async fn drop_what_waits_for(&self, room: &Room, id: &EventId) {
        self.drop_waiting(room, id, |_, _| true).await;
    }

    /// Changes of a message that were refused, and would go out by themselves later.
    pub(crate) async fn drop_refused_changes(&self, room: &Room, id: &EventId) {
        let change = |kind: &str, refused| refused && kind != "m.reaction";
        self.drop_waiting(room, id, change).await;
    }

    /// `which` hears what kind it is, and whether it was refused.
    async fn drop_waiting(&self, room: &Room, id: &EventId, which: impl Fn(&str, bool) -> bool) {
        let waiting = match room.send_queue().subscribe().await {
            Ok((waiting, _)) => waiting,
            Err(error) => {
                return tracing::warn!("Couldn't look at what waits to be sent: {error}");
            }
        };
        for one in waiting {
            if let LocalEchoContent::Event {
                serialized_event,
                send_handle,
                send_error,
            } = one.content
                && let (content, kind) = serialized_event.raw()
                && which(kind, send_error.is_some())
                && let Ok(content) = content.deserialize_as_unchecked::<Value>()
                && crate::sent::belongs_to_another(kind, &content)
                && content["m.relates_to"]["event_id"] == *id.as_str()
                && let Err(error) = send_handle.abort().await
            {
                tracing::warn!("A change of a message that is gone still waits: {error}");
            }
        }
    }

    async fn put_ending(&self, room: &RoomId, id: &EventId, ending: Option<Ending>) {
        self.change_endings(|all| match ending {
            Some(ending) => all.insert(id.to_owned(), ending),
            None => all.remove(room, id),
        })
        .await;
    }

    /// In a chat that is deleted nothing has to disappear any more.
    pub(crate) async fn forget_endings_in(&self, room: &RoomId) {
        crate::ended::forget_newest(&self.client, room).await;
        self.change_endings(|all| all.retain(|ending| ending.room != room))
            .await;
    }

    async fn ending_of(&self, room: &RoomId, id: &EventId) -> Option<Ending> {
        self.with_endings(async |all| all.get(room, id).cloned())
            .await
    }

    /// Returns whether all of it is saved.
    async fn change_endings(&self, change: impl FnOnce(&mut Kept)) -> bool {
        self.with_endings(async |all| {
            change(all);
            all.save(&self.client).await
        })
        .await
    }

    pub(crate) async fn save_endings(&self) -> bool {
        self.change_endings(|_| ()).await
    }

    async fn with_endings<T>(&self, with: impl AsyncFnOnce(&mut Kept) -> T) -> T {
        let mut list = self.endings.list.lock().await;
        if list.is_none() {
            *list = Some(Kept::load(&self.client).await);
        }
        with(list.get_or_insert_default()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_that_is_wrong_for_a_moment_empties_nothing() {
        let end = 1_000 * DAY;
        let mut ending = Ending {
            room: OwnedRoomId::try_from("!room:example.org").unwrap(),
            at: end,
            own: false,
            taken_back: false,
            if_begun: false,
            emptied: false,
            edits: vec![],
            there: Some(end),
            ahead: Some(0),
            doubt: None,
            unclear: false,
            untold: false,
            told: false,
        };
        // Both clocks agree.
        assert!(
            !ending
                .clone()
                .is_doubtful(end, Some(end), end, Duration::ZERO)
        );
        // This one is nine days ahead, or the server hasn't said anything yet.
        let real = end - 7 * DAY;
        let (long, moment) = (Duration::from_secs(3600), Duration::from_secs(30));
        assert!(ending.is_doubtful(end + 2 * DAY, Some(real), real, long));
        assert!(ending.clone().is_doubtful(end + 2 * DAY, None, 0, long));
        // It's set back a little, or jumps once more.
        assert!(
            ending
                .clone()
                .is_doubtful(end + DAY, Some(real), real, long)
        );
        assert!(
            ending
                .clone()
                .is_doubtful(end + 9 * DAY, Some(real), real, moment)
        );
        // Whatever the server says a day later, it's over.
        assert!(!ending.clone().is_doubtful(end + 3 * DAY, Some(0), 0, long));
        // And if the clock here was set back, the server's time says so.
        assert!(!ending.is_surely_over(end + DAY) && ending.is_surely_over(end + 2 * DAY));
        assert!(
            !ending
                .clone()
                .is_doubtful(real, None, end + 2 * DAY, moment)
        );
        // The server's clock went on by a day all at once, and then it's over at the same time for both.
        let early = end - 20 * 60 * 60 * 1000;
        let mut jumped = ending.clone();
        jumped.doubt = None;
        assert!(jumped.is_doubtful(early, Some(early + DAY), early + DAY, long));
        // This device's clock was behind by that from the beginning.
        let mut behind = ending.clone();
        (behind.doubt, behind.ahead) = (None, Some(DAY as i64));
        assert!(!behind.is_doubtful(early, Some(early + DAY), early + DAY, long));
        // Nor was it if the server began with that right before the message came: the two who write have the same time.
        let (now, day) = (early, DAY as i64);
        assert_eq!(unless_they_agree(now, Some(now - 1_000), day), 0);
        assert_eq!(unless_they_agree(now, Some(now + DAY), day), day);
        assert_eq!(unless_they_agree(now, None, day), day);
        assert_eq!(unless_they_agree(now, Some(now), 60_000), 60_000);
        // Not if it was reckoned with a clock that was wrong by days.
        ending.unclear = true;
        assert!(!ending.is_surely_over(end + 2 * DAY));
        // What someone took back doesn't wait for a time.
        ending.there = None;
        assert!(!ending.is_doubtful(end, None, end, Duration::ZERO));
    }

    #[test]
    fn a_time_that_no_calendar_knows_becomes_now() {
        assert_eq!(sane(1_000), 1_000);
        let soon = now() + 60_000;
        assert_eq!(sane(soon), soon);
        for at in [9_007_199_254_740_991, u64::MAX] {
            assert!((now() - 1_000..=now()).contains(&sane(at)));
        }
    }

    #[test]
    fn a_message_ends_when_its_time_is_over() {
        let event = |ts: u64| {
            Raw::new(&json!({ "origin_server_ts": ts, "content": { EXPIRES_IN: 30 } })).unwrap()
        };
        assert_eq!(expires_at(&event(1_000)), Some(31_000));
        assert!(is_over(&event(1_000)));
        assert!(!is_over(&event(now())));
        let far = event(9_007_199_254_740_991);
        assert!(expires_at(&far).unwrap() <= now() + 30_000);
        let huge = json!({ "origin_server_ts": 1_000, "content": { EXPIRES_IN: u64::MAX } });
        let huge = Raw::new(&huge).unwrap();
        assert_eq!(expires_at(&huge), Some(1_000 + LONGEST * 1000));
        // Zero means none.
        let none = json!({ "origin_server_ts": 1_000, "content": { EXPIRES_IN: 0 } });
        assert_eq!(expires_at(&Raw::new(&none).unwrap()), None);
        // The server gives an older time than the message itself, or a later one.
        for (at, written) in [(1_000, now()), (now(), 1_000)] {
            let content = json!({ EXPIRES_IN: 30 });
            let event = json!({ "origin_server_ts": at, WRITTEN: written, "content": content });
            assert!(!is_over(&Raw::new(&event).unwrap()), "{event}");
        }
        let plain = Raw::new(&json!({ "origin_server_ts": 1, "content": {} })).unwrap();
        assert!(!is_over(&plain));
    }
}
