//! How long messages stay in a chat, as the people in it said.
//!
//! The setting stands on the server, which can write anything there. If it said “off” in a chat where
//! messages go after a day, everyone would go on writing, and nothing would go any more. So whoever
//! sets it also says it inside the encryption, and each message in the chat says it again. The server
//! alone can only make messages go earlier, and everyone sees that above the text box.

use matrix_sdk::{
    Client, Room,
    deserialized_responses::EncryptionInfo,
    ruma::{
        EventId, OwnedUserId, RoomId, UserId,
        events::{AnySyncTimelineEvent, StateEventType},
        serde::Raw,
    },
};
use matrix_sdk_base::deserialized_responses::RawAnySyncOrStrippedState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Result,
    clock::{is_to_come, to_sign, words_until},
    disappearing::LONGEST,
    rooms::DISAPPEARING,
};

/// In the content of each message in a chat where somebody has set it.
pub(crate) const TIMER: &str = "io.github.orion2809.timer";
/// An event with nothing else in it, for when it was set anew.
const NEW_TIMER: &str = "io.github.orion2809.new_timer";
/// Followed by the chat.
const SAID: &str = "nacre.timer.";
/// Followed by the chat. What was said there until then counts no more.
const OVER: &str = "nacre.timer.over.";
/// Followed by the chat. What was said there one after the other.
const ALL_SAID: &str = "nacre.timers.";
/// Nobody needs more to know why an old message is gone.
const MOST_KEPT: usize = 40;
/// More than this isn't believed, in milliseconds. A word from the future could never be changed.
const CLOCKS_DIFFER: u64 = 10 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Said {
    /// After so long a message goes. Zero if they stay.
    seconds: u64,
    /// Since when, in milliseconds since 1970. Each message says it again.
    at: u64,
}

impl Said {
    pub(crate) fn is(&self, seconds: u64) -> bool {
        self.seconds == seconds
    }

    /// The later one counts. Of two from the same moment it has to be the same one for everybody, whichever the
    /// server hands out first: the shorter time.
    fn order(&self) -> (u64, u64) {
        let seconds = if self.seconds == 0 {
            u64::MAX
        } else {
            self.seconds.min(u64::MAX - 1)
        };
        (self.at, u64::MAX - seconds)
    }

    fn is_news(&self, before: Option<&Self>, now: u64) -> bool {
        self.at <= now.saturating_add(CLOCKS_DIFFER)
            && before.is_none_or(|before| {
                // One from days to come was believed by mistake.
                before.order() < self.order() || before.at > now.saturating_add(CLOCKS_DIFFER)
            })
    }
}

fn key(room: &RoomId) -> Vec<u8> {
    format!("{SAID}{room}").into_bytes()
}

/// What the people in this chat said last.
pub(crate) async fn said(room: &Room) -> Result<Option<Said>> {
    said_in(&room.client(), room.room_id()).await
}

async fn said_in(client: &Client, room: &RoomId) -> Result<Option<Said>> {
    let saved = client.state_store().get_custom_value(&key(room)).await?;
    let saved: Option<Said> = match saved {
        Some(saved) => Some(serde_json::from_slice(&saved)?),
        None => None,
    };
    Ok(saved.filter(|said| !is_to_come(said.at)))
}

async fn all_said(client: &Client, room: &RoomId) -> Vec<Said> {
    all_for_sure(client, room).await.unwrap_or_default()
}

async fn all_for_sure(client: &Client, room: &RoomId) -> Result<Vec<Said>> {
    let key = format!("{ALL_SAID}{room}").into_bytes();
    let saved = client.state_store().get_custom_value(&key).await?;
    let saved = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
    Ok(saved.unwrap_or_default())
}

/// Only what explains why something is gone, so nothing fails if it can't be saved.
async fn keep(client: &Client, room: &RoomId, new: impl IntoIterator<Item = Said>) {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = TURN.lock().await;
    let Ok(mut all) = all_for_sure(client, room).await else {
        return;
    };
    let before = all.len();
    for said in new {
        if !all.iter().any(|one| one.at == said.at) {
            all.push(said);
        }
    }
    if all.len() == before {
        return;
    }
    all.sort_by_key(|said| said.at);
    all.drain(..all.len().saturating_sub(MOST_KEPT));
    if let Ok(all) = serde_json::to_vec(&all) {
        let key = format!("{ALL_SAID}{room}").into_bytes();
        let _ = client.state_store().set_custom_value(&key, all).await;
    }
}

/// After how many seconds a message went that was written at this time, or zero if they stayed then.
/// Nothing if this device doesn't know.
pub(crate) async fn held_at(room: &Room, written: u64) -> Option<u64> {
    held_in(&all_said(&room.client(), room.room_id()).await, written)
}

fn held_in(all: &[Said], written: u64) -> Option<u64> {
    let last = all.iter().rev().find(|said| said.at <= written)?;
    Some(last.seconds.min(LONGEST))
}

async fn note(room: &Room, said_now: Said) -> Result<bool> {
    hear(&room.client(), room.room_id(), said_now).await
}

/// Whoever changes what was said last takes turns.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// That doesn't count here any more, unless something newer was said. Older messages and this user's other devices
/// still say it.
async fn unlearn(room: &Room, known: &Said) -> Result<()> {
    let _turn = TURN.lock().await;
    if said(room).await?.as_ref() == Some(known) {
        let store = room.client();
        let store = store.state_store();
        let over = serde_json::to_vec(&known.at)?;
        store
            .set_custom_value(&over_key(room.room_id()), over)
            .await?;
        store.remove_custom_value(&key(room.room_id())).await?;
    }
    Ok(())
}

fn over_key(room: &RoomId) -> Vec<u8> {
    format!("{OVER}{room}").into_bytes()
}

/// Up to when nothing counts that was said in this chat, see [`unlearn`].
async fn over_until(client: &Client, room: &RoomId) -> Result<u64> {
    let saved = client
        .state_store()
        .get_custom_value(&over_key(room))
        .await?;
    let until = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
    Ok(until.unwrap_or(0))
}

/// The same if another device of this user knows it. The chat may not be here yet.
pub(crate) async fn hear(client: &Client, room: &RoomId, said_now: Said) -> Result<bool> {
    let _turn = TURN.lock().await;
    let before = said_in(client, room).await?;
    if !said_now.is_news(before.as_ref(), words_until())
        || said_now.at <= over_until(client, room).await?
    {
        return Ok(false);
    }
    keep(client, room, before.into_iter().chain([said_now.clone()])).await;
    let said_now = serde_json::to_vec(&said_now)?;
    client
        .state_store()
        .set_custom_value(&key(room), said_now)
        .await?;
    Ok(true)
}

/// The chat was here before anybody said it. What stood there then counts as said, or the server could switch
/// it off.
pub(crate) async fn start(room: &Room) -> Result<()> {
    let setting = room
        .get_state_event(StateEventType::from(DISAPPEARING), "")
        .await?;
    let Some(RawAnySyncOrStrippedState::Sync(setting)) = setting else {
        return Ok(());
    };
    let at = setting.get_field::<u64>("origin_server_ts").ok().flatten();
    let at = at.unwrap_or(1);
    let content = setting.get_field::<Value>("content").ok().flatten();
    let content = content.unwrap_or_default();
    let seconds = content["seconds"].as_u64().unwrap_or(0);
    // Also that they stay: somebody else's app can still have an older word.
    if said(room).await?.is_none() {
        note(room, Said { seconds, at }).await?;
    }
    Ok(())
}

/// This user sets it. The others hear it before the server writes down its setting. If they can't, it
/// doesn't hold here either: they would go by the older time, and nothing would say so.
pub(crate) async fn set(room: &Room, seconds: u64) -> Result<()> {
    let over = over_until(&room.client(), room.room_id()).await?;
    let last = said(room).await?.map_or(over, |last| last.at);
    let said = Said {
        seconds,
        at: to_sign().max(last.saturating_add(1)),
    };
    let told = room.send_raw(NEW_TIMER, json!({ TIMER: &said }));
    crate::error::soon(told).await?;
    note(room, said).await?;
    Ok(())
}

/// For somebody who is asked back. They still know what was said when they were taken out, and can't
/// read what was said while they were away. Without it their messages would go after the old time, for
/// everybody.
pub(crate) async fn say_again(room: &Room) {
    let Ok(Some(said)) = said(room).await else {
        return;
    };
    if !may_set_it_here(room).await {
        return;
    }
    let told = room.send_raw(NEW_TIMER, json!({ TIMER: &said }));
    if let Err(error) = crate::error::soon(told).await {
        tracing::info!("Somebody who was asked back hears how long messages stay later: {error}");
    }
}

/// Somebody was taken out, and has just accepted to be in it again. What was said meanwhile can't be read here,
/// and only an admin could say it again. So they begin with what stands there, as everybody does who comes new.
///
/// Only the server says what that is, so it isn't noted as if somebody had said it: this user's messages would tell the
/// others, and the server could switch it off for everybody. What they knew is forgotten instead, and the next word of
/// whoever may set it counts.
pub(crate) async fn begin_again(room: Room) {
    // Nobody is taken out of a chat for two.
    if crate::rooms::other_person(&room).await.is_some() {
        return;
    }
    // Nobody who is new here knows anything, and what they hear from now on holds.
    let Ok(Some(known)) = said(&room).await else {
        return;
    };
    for wait in [1, 3, 10, 30] {
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        let setting = crate::rooms::disappearing_at_the_server(&room).await;
        let (Some(setting), Ok(Some(said))) = (setting, said(&room).await) else {
            continue;
        };
        if said != known {
            return;
        }
        if !matches!(is_behind(&room, &setting).await, Ok(true)) {
            continue;
        }
        // The server can show a chat as an invitation that this user never left.
        if !matches!(
            crate::let_in::was_asked_back_since(&room, known.at).await,
            Ok(true)
        ) {
            continue;
        }
        if let Err(error) = unlearn(&room, &known).await {
            tracing::warn!("The older time for messages stays in a chat: {error}");
        }
        return;
    }
}

/// What holds as the people said it, if the server has an older setting that says something else.
pub(crate) async fn is_ahead(room: &Room) -> Option<u64> {
    let said = said(room).await.ok()??;
    let there = crate::rooms::disappearing_at_the_server(room).await;
    let there = there.unwrap_or(AtTheServer {
        seconds: None,
        at: None,
    });
    let is_older = there.at.is_none_or(|at| at < said.at);
    let differs = there.seconds.unwrap_or(0) != said.seconds;
    (is_older && differs && may_set_it_here(room).await).then_some(said.seconds)
}

/// Look at what messages say about it. Only who may set it is believed.
pub(crate) async fn read<'a>(
    room: &Room,
    events: impl IntoIterator<Item = (&'a Raw<AnySyncTimelineEvent>, Option<&'a EncryptionInfo>)>,
) -> Result<bool> {
    let all = events.into_iter().filter_map(|(event, info)| {
        let content: Value = event.get_field("content").ok()??;
        let said = Said::deserialize(&content[TIMER]).ok()?;
        Some((info?, said))
    });
    let all: Vec<_> = all.collect();
    if all.is_empty() {
        return Ok(false);
    }
    let mut newest = said(room).await?;
    let over = over_until(&room.client(), room.room_id()).await?;
    let mut is_news = false;
    // Messages from before the last change say what held then. A new device has it only from them.
    let known = all_said(&room.client(), room.room_id()).await;
    let mut looked_at: Vec<u64> = known.iter().map(|said| said.at).collect();
    let mut earlier = Vec::new();
    for (info, said) in all {
        if said.at <= over || newest.as_ref().is_some_and(|newest| said.at < newest.at) {
            if !looked_at.contains(&said.at) {
                looked_at.push(said.at);
                if crate::names::is_from_them(&room.client(), info).await
                    && may_say(room, &info.sender, &said).await
                {
                    earlier.push(said);
                }
            }
            continue;
        }
        if said.is_news(newest.as_ref(), words_until())
            && crate::names::is_from_them(&room.client(), info).await
            && may_say(room, &info.sender, &said).await
        {
            earlier.extend(newest.replace(said));
            is_news = true;
        }
    }
    if !earlier.is_empty() {
        // Without the newest, an earlier one would seem to hold until now.
        let all = earlier.into_iter().chain(newest.clone());
        keep(&room.client(), room.room_id(), all).await;
    }
    match newest.filter(|_| is_news) {
        Some(said) => note(room, said).await,
        None => Ok(false),
    }
}

/// Somebody could set it, and isn't an admin any more by the time this device hears of it. What they set still
/// stands at the server, which took it from them then.
async fn may_say(room: &Room, user: &UserId, said: &Said) -> bool {
    if may_set(room, user).await {
        return true;
    }
    let setting = StateEventType::from(DISAPPEARING);
    let Ok(Some(RawAnySyncOrStrippedState::Sync(stands))) = room.get_state_event(setting, "").await
    else {
        return false;
    };
    let by = stands.get_field::<OwnedUserId>("sender").ok().flatten();
    let content = stands.get_field::<Value>("content").ok().flatten();
    let seconds = content.unwrap_or_default()["seconds"].as_u64();
    by.as_deref() == Some(user)
        && seconds.unwrap_or(0) == said.seconds
        && crate::let_in::belongs(room, user).await
}

/// Who has the right to it, only the server says. But whoever has it also has to belong in the chat, or
/// the server could give it to somebody whom it made up.
async fn may_set(room: &Room, user: &UserId) -> bool {
    if user == room.own_user_id() {
        return true;
    }
    if !crate::let_in::belongs(room, user).await {
        return false;
    }
    let levels = room.power_levels().await.ok();
    levels.is_some_and(|all| all.user_can_send_state(user, StateEventType::from(DISAPPEARING)))
}

async fn may_set_it_here(room: &Room) -> bool {
    let levels = room.power_levels().await.ok();
    let setting = StateEventType::from(DISAPPEARING);
    levels.is_some_and(|all| all.user_can_send_state(room.own_user_id(), setting))
}

/// The setting as it stands on the server.
pub(crate) struct AtTheServer {
    pub(crate) seconds: Option<u64>,
    /// When it was written, if the server says so.
    pub(crate) at: Option<u64>,
}

/// What counts: what the people said, or what the server says if that's shorter.
///
/// If they said it after the server wrote its setting, the news of the new one aren't here yet. Then a
/// message that is written right after the user switched it off would still go.
pub(crate) fn what_counts(server: Option<AtTheServer>, said: Option<Said>) -> Option<u64> {
    let server = server.filter(|server| {
        let is_older = |said: &Said| server.at.is_some_and(|at| at < said.at);
        !said.as_ref().is_some_and(is_older)
    });
    let server = server.and_then(|server| server.seconds);
    let said = said.map(|said| said.seconds.min(LONGEST));
    let said = said.filter(|seconds| *seconds > 0);
    [server, said].into_iter().flatten().min()
}

/// Not more than some times in an hour for each chat.
pub(crate) fn may_catch_up(room: &RoomId) -> bool {
    use matrix_sdk::ruma::OwnedRoomId;
    use std::{
        collections::BTreeMap,
        time::{Duration, Instant},
    };
    const MOST: u32 = 20;
    static LATELY: std::sync::Mutex<BTreeMap<OwnedRoomId, (Instant, u32)>> =
        std::sync::Mutex::new(BTreeMap::new());
    let mut lately = LATELY.lock().expect("not poisoned");
    lately.retain(|_, (since, _)| since.elapsed() < Duration::from_secs(60 * 60));
    let now = (Instant::now(), 0);
    let (_, often) = lately.entry(room.to_owned()).or_insert(now);
    *often += 1;
    *often <= MOST
}

/// The server has a newer setting than what people said here, as far as this device knows. Whoever set
/// it said so right before that, and this device may have been away then. Without it messages would go
/// too early for as long as nobody writes who may set it. Without any word there, nothing is known.
pub(crate) async fn catch_up(room: &Room, setting: &EventId) -> Result<Option<bool>> {
    let around = room.event_with_context(setting, false, 10u32.into(), None);
    let around = crate::error::soon(around).await?;
    let events: Vec<_> = around
        .events_before
        .into_iter()
        .chain(around.events_after)
        .collect();
    let events = events
        .iter()
        .map(|event| (event.raw(), event.encryption_info().map(|info| &**info)));
    let said_then = events.clone().filter(|(event, _)| {
        let content: Option<Value> = event.get_field("content").ok().flatten();
        content.is_some_and(|content| content.get(TIMER).is_some())
    });
    let (words, closed) = (
        said_then.count(),
        events.clone().filter(|(_, info)| info.is_none()).count(),
    );
    let found = read(room, events).await?;
    if !found {
        tracing::warn!(
            words,
            closed,
            "Somebody set how long messages stay, and nobody's word for it is here"
        );
    }
    Ok((words > 0).then_some(found))
}

/// Whether that's worth a look.
pub(crate) async fn is_behind(room: &Room, setting: &AtTheServer) -> Result<bool> {
    let Some(said) = said(room).await? else {
        return Ok(false);
    };
    let is_newer = setting.at.is_some_and(|at| at > said.at);
    Ok(is_newer && setting.seconds.unwrap_or(0) != said.seconds)
}

/// Nothing is left of a chat that was deleted.
pub(crate) async fn forget(room: &Room) {
    let client = room.client();
    let _ = client
        .state_store()
        .remove_custom_value(&key(room.room_id()))
        .await;
    let all = format!("{ALL_SAID}{}", room.room_id()).into_bytes();
    let _ = client.state_store().remove_custom_value(&all).await;
    let over = over_key(room.room_id());
    let _ = client.state_store().remove_custom_value(&over).await;
}

#[cfg(test)]
mod tests {
    use super::{AtTheServer, Said, held_in, what_counts};

    #[test]
    fn a_time_from_days_to_come_doesnt_stay() {
        let now = 1_000_000_000;
        let said = |at| Said { seconds: 60, at };
        let to_come = said(now + 48 * 3_600_000);
        assert!(!to_come.is_news(None, now));
        assert!(said(now).is_news(Some(&to_come), now));
        assert!(!said(now).is_news(Some(&said(now + 1)), now));
    }

    #[test]
    fn an_old_message_went_after_the_time_of_then() {
        let all = [(20, 100), (0, 200), (604_800, 300)];
        let all = all.map(|(seconds, at)| Said { seconds, at });
        assert_eq!(held_in(&all, 99), None);
        assert_eq!(held_in(&all, 100), Some(20));
        assert_eq!(held_in(&all, 250), Some(0));
        assert_eq!(held_in(&all, 900), Some(604_800));
        assert_eq!(held_in(&[], 900), None);
    }

    #[test]
    fn the_server_alone_can_only_make_it_shorter() {
        let said = |seconds| Some(Said { seconds, at: 10 });
        for at in [None, Some(10), Some(11)] {
            let shorter = |seconds, said| what_counts(Some(AtTheServer { seconds, at }), said);
            assert_eq!(shorter(None, None), None);
            assert_eq!(shorter(Some(60), None), Some(60));
            assert_eq!(shorter(None, said(60)), Some(60));
            assert_eq!(shorter(Some(3600), said(60)), Some(60));
            assert_eq!(shorter(Some(30), said(60)), Some(30));
            assert_eq!(shorter(None, said(0)), None);
            assert_eq!(shorter(Some(60), said(0)), Some(60));
        }
        assert_eq!(what_counts(None, said(60)), Some(60));
        // The user has just said something else.
        let older = |seconds| {
            let at = Some(9);
            Some(AtTheServer { seconds, at })
        };
        assert_eq!(what_counts(older(Some(2)), said(0)), None);
        assert_eq!(what_counts(older(Some(2)), said(60)), Some(60));
        assert_eq!(what_counts(older(Some(3600)), said(60)), Some(60));
        assert_eq!(what_counts(older(None), said(60)), Some(60));
        assert_eq!(what_counts(older(Some(60)), None), Some(60));
    }

    #[test]
    fn the_newest_word_counts_and_none_from_tomorrow() {
        let said = |at| Said { seconds: 60, at };
        let now = 100_000_000;
        assert!(said(5).is_news(None, now));
        assert!(said(6).is_news(Some(&said(5)), now));
        assert!(!said(5).is_news(Some(&said(5)), now));
        assert!(!said(4).is_news(Some(&said(5)), now));
        let [off, short, long] = [0, 60, 3_600].map(|seconds| Said { seconds, at: 5 });
        for (more, less) in [(&short, &long), (&short, &off), (&long, &off)] {
            assert!(more.is_news(Some(less), now) && !less.is_news(Some(more), now));
        }
        assert!(!said(now + 3_600_000).is_news(None, now));
    }

    mod order {
        use super::super::{CLOCKS_DIFFER, Said, held_in};
        use crate::dice::Dice;

        const NOW: u64 = 1_000;

        /// As in `hear`, without the store.
        fn last(words: Vec<Said>) -> Option<Said> {
            let mut known: Option<Said> = None;
            for said in words {
                if said.is_news(known.as_ref(), NOW) {
                    known = Some(said);
                }
            }
            known
        }

        #[test]
        fn how_long_messages_stay_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0031);
            for case in 0..5_000 {
                let some = 2 + dice.roll(5);
                let mut all: Vec<_> = (0..some)
                    .map(|_| Said {
                        seconds: dice.one_of(&[0, 60, 3_600, 86_400]),
                        at: 1 + dice.roll(4),
                    })
                    .collect();
                if dice.roll(4) == 0 {
                    // From days to come: nobody believes it, whenever it comes.
                    let at = NOW + CLOCKS_DIFFER + 1;
                    all.push(Said { seconds: 5, at });
                }
                let first = last(dice.shuffled(&all));
                assert_eq!(first, last(dice.shuffled(&all)), "{case}: {all:?}");
                assert!(first.is_some_and(|said| said.at <= NOW));
            }
        }

        /// One who may set it says two times of the same moment. For some the messages would stay, and for others go.
        #[test]
        fn the_longest_time_isnt_the_same_as_none() {
            let [stay, longest] = [0, u64::MAX].map(|seconds| Said { seconds, at: 5 });
            let first = last(vec![stay.clone(), longest.clone()]);
            let other = last(vec![longest, stay]);
            let held = |said: Option<Said>| held_in(said.as_slice(), 9);
            assert_eq!(held(first), held(other));
        }
    }
}
