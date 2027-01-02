//! Tells the user when a device was added to their account. Whoever has the password and the recovery
//! key, or an open phone for a minute, can approve a device of their own, and then reads everything
//! without a sign of it.

use std::{
    collections::{BTreeMap, BTreeSet},
    pin::pin,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use matrix_sdk::{
    Client,
    encryption::{identities::Device, symmetric_backup::SymmetricBackup},
    ruma::{DeviceId, DeviceKeyAlgorithm, OwnedDeviceId, UserId},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Active, Engine, Result,
    clock::{self, Moment, to_sign},
    disappearing::{internal, now},
    lists::Doubts,
    trust::own_other_devices,
};

pub(crate) const KNOWN: &[u8] = b"nacre.own_devices";
/// Whoever holds this device right now may be the one who approved the other. So the question comes
/// when they are likely to have given it back.
const LATER: u64 = 60 * 60 * 1000;

/// The clock of this device can be set by whoever holds it. They could make the hour pass, and answer the
/// question themselves.
fn moment() -> u64 {
    // Never earlier than what the server has shown: it could turn its clock back a little each time.
    clock::there_for_sure().map_or_else(clock::there_at_least, |there| there.max(clock::latest()))
}

/// Since when this app has seen each of them wait, by a clock that nobody can set.
static WAITING: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

/// Has it waited for so long since then? By the server's clock, as long as it's sure. And if the server
/// doesn't tell the time, or a wrong one, by how long this app has been running.
fn has_waited(mark: &str, since: u64, later: u64) -> bool {
    let mut waiting = WAITING.lock().expect("not poisoned");
    let seen = *waiting.entry(mark.to_owned()).or_insert_with(Instant::now);
    let there = clock::there_for_sure()
        .unwrap_or_default()
        .max(clock::latest());
    is_over(since, later, there, seen.elapsed())
}

/// The user knows it, so the next time begins anew.
fn waits_no_more(mark: &str) {
    WAITING.lock().expect("not poisoned").remove(mark);
}

fn is_over(since: u64, later: u64, there: u64, ran: Duration) -> bool {
    later == 0 || since.saturating_add(later) <= there || ran >= Duration::from_millis(later)
}
/// When a new device couldn't be reached.
const TELL_AGAIN: Duration = Duration::from_secs(20);
/// Those that were removed, here or on another device of this user, and when.
pub(crate) const REMOVED: &[u8] = b"nacre.own_devices.removed";
/// Those of them that were removed here, and when that began by the clock of this device alone.
pub(crate) const REMOVED_HERE: &[u8] = b"nacre.own_devices.removed_here";
/// Since when, by the first word about it after the user last said that it's theirs.
const SINCE: &[u8] = b"nacre.own_devices.out_since";
/// Those that the user removed here, until this device has told the others what counts.
const TO_CONFIRM: &[u8] = b"nacre.own_devices.to_confirm";
/// By the name of a device: the marks of the others that said it was removed, since the user last said that it's theirs,
/// and whether the user is said to have done it on that one. Otherwise it only passed it on.
pub(crate) const OUT_BY: &[u8] = b"nacre.own_devices.out_by";
/// Those of them that had said so when the user said that it's theirs, how often that was, and when it was last.
pub(crate) const DENIED: &[u8] = b"nacre.own_devices.denied";
/// All that the user ever knew, also those that signed out since.
const EVER_CLEAR: &[u8] = b"nacre.own_devices.ever_clear";
/// Nobody has had that many either.
const MOST_CLEAR: usize = 1000;
/// In milliseconds. Another device says when it removed one, by its own clock.
const CLOCKS_DIFFER: u64 = 10 * 60 * 1000;
/// Those that were there when this device began to look. Only the server said so.
const FIRST: &[u8] = b"nacre.own_devices.first";
/// Those of them that another device of the user doesn't know.
pub(crate) const DOUBTED: &[u8] = b"nacre.own_devices.doubted";
/// Nobody has had that many. Another device can say anything.
const MOST_OUT: usize = 1000;
/// Those that the user wants to remove, until it's known whether the server did it.
const REMOVING: &[u8] = b"nacre.own_devices.removing";
/// Those whose removal was cut short, or whose answer got lost, and whether the server still lists them.
const CUT: &[u8] = b"nacre.own_devices.cut";
/// Those that are being shut out here right now. It's done in several steps.
const HALF: &[u8] = b"nacre.own_devices.half";
/// By each other device of this user that said so: the ones that it knows.
const HEARD: &[u8] = b"nacre.own_devices.heard";
/// What is known of those that are out has changed, and the lists aren't looked through yet.
const DOUBTS_DUE: &[u8] = b"nacre.own_devices.doubts_due";
/// By each other device of this user that said so: those who told it something about people and chats, and whom the
/// user knew. This device may never have seen them, because they signed out before it came.
const VOUCHED: &[u8] = b"nacre.own_devices.vouched";

/// The approved devices that were seen so far. Those the user doesn't know about yet have the time
/// when they were first seen here.
#[derive(Default, Debug, PartialEq, Serialize, Deserialize)]
struct Known(BTreeMap<String, Option<u64>>);

impl Known {
    /// What was there when this device began to look is no news. `is_out` says which ones the user has removed: nobody is
    /// asked about those any more, and the day on which they came says nothing about another one.
    fn look(
        known: Option<Self>,
        approved: Vec<String>,
        now: u64,
        is_out: impl Fn(&str) -> bool,
    ) -> Self {
        let Some(Self(mut all)) = known else {
            return Self(approved.into_iter().map(|one| (one, None)).collect());
        };
        for since in all.values_mut().flatten() {
            // The clock was set back.
            *since = now.min(*since);
        }
        // Whoever signs in as another one every now and then doesn't get out of the question.
        let open = all.iter().filter(|(mark, _)| !is_out(mark));
        let since = open.filter_map(|(_, since)| *since).min().unwrap_or(now);
        for one in approved {
            all.entry(one).or_insert(Some(since));
        }
        Self(all)
    }

    /// Another device of this user knows only `these`. Of those that were there first, the user is asked
    /// about the rest.
    fn compare(&mut self, first: &mut Marks, by: &str, these: &Marks, now: u64) {
        let rest = first.extract_if(.., |one| one != by && !these.contains(one));
        for one in rest {
            if let Some(since) = self.0.get_mut(&one) {
                since.get_or_insert(now);
            }
        }
    }

    /// The user knows it, or it was there first.
    fn is_clear(&self, device: &str) -> bool {
        self.0.get(device) == Some(&None)
    }

    /// The server says that these don't exist any more. One that comes back is news again: it was
    /// signed out, or the server hid it just while the user looked at the list.
    fn gone(&mut self, devices: &[String]) {
        self.0
            .retain(|one, since| since.is_some() || !devices.contains(one));
    }

    /// Whoever sees one of these from now on is asked whether they know it.
    fn ask_about(&mut self, ids: &[OwnedDeviceId], now: u64) {
        for (one, since) in &mut self.0 {
            if ids.iter().any(|gone| gone == id_in(one)) {
                // Whoever says so again and again would put the question off.
                since.get_or_insert(now);
            }
        }
    }

    fn added(&self, device: &str) -> Option<u64> {
        self.0.get(device).copied().flatten()
    }

    /// The same by its name, whatever its key.
    fn asked_since(&self, id: &OwnedDeviceId) -> Option<u64> {
        let these = self.0.iter().filter(|(mark, _)| id == id_in(mark));
        these.filter_map(|(_, since)| *since).min()
    }
}

type Marks = BTreeSet<String>;

/// Its key has no blank, but whoever makes a device picks its name. “LOST x” isn't “LOST”, and mustn't count as
/// known because that one was removed.
pub(crate) fn id_in(mark: &str) -> &str {
    mark.rsplit_once(' ').map_or(mark, |(id, _)| id)
}

/// The server says what a device is called, and could give two of them each other's name. This is made from the
/// device itself, and each one shows its own.
pub(crate) fn code(mark: &str) -> String {
    const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let hash = Sha256::digest(format!("nacre device {mark}"));
    // So many that nobody finds a device of their own with the same ones: they could try as many as they like.
    let letters = |some: &[u8]| -> String {
        let some = some.iter();
        some.map(|one| char::from(LETTERS[usize::from(one % 32)]))
            .collect()
    };
    let four: Vec<_> = hash[..16].chunks(4).map(letters).collect();
    four.join(" ")
}

/// Someone can sign in with the name of a device that is gone. Its key is another one.
pub(crate) fn mark(device: &Device) -> String {
    let key = device.get_key(DeviceKeyAlgorithm::Ed25519);
    let key = key.map(|key| key.to_base64()).unwrap_or_default();
    format!("{} {key}", device.device_id())
}

async fn load<T: DeserializeOwned>(client: &Client, key: &[u8]) -> Result<Option<T>> {
    let saved = client.state_store().get_custom_value(key).await?;
    // What can't be read isn't the same as nothing: a device that is one to ask about would be fine then.
    Ok(match saved {
        Some(saved) => Some(serde_json::from_slice(&saved)?),
        None => None,
    })
}

async fn put(client: &Client, key: &[u8], value: &impl Serialize) -> Result<()> {
    let value = serde_json::to_vec(value)?;
    client.state_store().set_custom_value(key, value).await?;
    Ok(())
}

async fn saved(client: &Client) -> Result<Option<Known>> {
    load(client, KNOWN).await
}

/// Whether this device was removed here. Its keys are forgotten once the server doesn't show it any more,
/// its name isn't.
pub(crate) async fn is_out(client: &Client, user: &UserId, device: &DeviceId) -> bool {
    let encryption = client.encryption();
    if Some(user) == client.user_id() {
        let out = encryption.who_is_kept_out().await;
        if !out.is_ok_and(|out| !out.iter().any(|one| one == device)) {
            return true;
        }
    }
    let device = encryption.get_device(user, device).await;
    !device.is_ok_and(|device| device.is_none_or(|device| !device.is_blacklisted()))
}

/// Those of these devices of the user that may hear something now, and the names of the others: they were
/// removed since somebody looked, or may be on their way out. Or the one that approved them was removed meanwhile, and
/// the user hasn't said yet whether they're theirs.
pub(crate) async fn may_hear<'a>(
    client: &Client,
    devices: Vec<&'a Device>,
) -> Result<(Vec<&'a Device>, Vec<OwnedDeviceId>)> {
    let leaving = on_their_way_out(client).await?;
    let unclear = unclear(client).await?;
    let (mut may, mut not) = (Vec::new(), Vec::new());
    for device in devices {
        let id = device.device_id();
        if leaving.iter().any(|one| one == id)
            || unclear(&mark(device))
            || is_out(client, device.user_id(), id).await
        {
            not.push(id.to_owned());
        } else {
            may.push(device);
        }
    }
    Ok((may, not))
}

/// Whether any device of this user was removed.
pub(crate) async fn is_any_out(client: &Client) -> Result<bool> {
    Ok(!kept_out(client).await?.is_empty() || !removed(client).await?.is_empty())
}

/// Whether all of these, by their marks, were removed.
pub(crate) async fn are_all_out(client: &Client, marks: &Marks) -> Result<bool> {
    let (out, removed) = (kept_out(client).await?, removed(client).await?);
    let is_out = |mark: &String| {
        let id = id_in(mark);
        removed.keys().any(|one| one.as_str() == id) || out.iter().any(|one| one.as_str() == id)
    };
    Ok(marks.iter().all(is_out))
}

/// Those whose removal waits for the server.
pub(crate) async fn on_their_way_out(client: &Client) -> Result<Vec<OwnedDeviceId>> {
    Ok(begun(client).await?.into_keys().collect())
}

/// Whether a device of this user, by its mark, is one that they haven't said yes to, while another one was
/// removed. Whoever has that one can approve more of them. So it's told nothing and isn't believed.
pub(crate) async fn unclear(client: &Client) -> Result<impl Fn(&str) -> bool + use<>> {
    let removed = removed(client).await?;
    let out = kept_out(client).await?;
    let known = saved(client).await?;
    Ok(move |mark: &str| {
        let is_any_out = !removed.is_empty() && !out.contains(<&DeviceId>::from(id_in(mark)));
        is_any_out && known.as_ref().is_some_and(|known| !known.is_clear(mark))
    })
}

/// Whether the user still has to say of one of their devices whether it's theirs. What it says isn't believed until
/// then. If it is theirs, what this one knows can be out of date, so that isn't said to others in place of it.
pub(crate) async fn is_any_unclear(client: &Client) -> Result<bool> {
    let unclear = unclear(client).await?;
    let all = own_other_devices(client).await?;
    Ok(all.iter().any(|device| unclear(&mark(device))))
}

/// Whether a device of this user, by its mark, was there before this one, while none that has said anything
/// here knows it, or another one doesn't. Only the server says then that it wasn't removed, so it doesn't get
/// the key of a backup.
pub(crate) async fn unheard(client: &Client) -> Result<impl Fn(&str) -> bool + use<>> {
    let first: Marks = load(client, FIRST).await?.unwrap_or_default();
    let heard: BTreeMap<String, Marks> = load(client, HEARD).await?.unwrap_or_default();
    let doubted: Marks = load(client, DOUBTED).await?.unwrap_or_default();
    let known = saved(client).await?.unwrap_or_default();
    Ok(move |mark: &str| {
        let is_named = heard.values().any(|these| these.contains(mark));
        // Until the user says that it's theirs.
        let is_doubted = doubted.contains(mark) && !known.is_clear(mark);
        first.contains(mark) && !is_named || is_doubted
    })
}

/// When an approved device was first seen here, if the user hasn't said that they know it.
pub(crate) async fn added(client: &Client) -> Result<impl Fn(&Device) -> Option<u64> + use<>> {
    let known = saved(client).await?.unwrap_or_default();
    Ok(move |device: &Device| known.added(&mark(device)))
}

/// How long the question about a new device waits. Not at all once another one was removed: whoever has
/// that one still has the keys to approve a third, and they'd get everything until somebody asks. The
/// removed one itself can still be on the server's list for a moment.
async fn later(client: &Client) -> Result<impl Fn(&DeviceId) -> u64 + use<>> {
    let removed = removed(client).await?;
    let out = kept_out(client).await?;
    Ok(move |device: &DeviceId| {
        if removed.is_empty() || out.contains(device) {
            LATER
        } else {
            0
        }
    })
}

/// The devices to ask the user about.
pub(crate) async fn to_ask_about(client: &Client) -> Result<Vec<Value>> {
    let added = added(client).await?;
    let later = later(client).await?;
    let cut = cut(client).await?;
    let mut all = Vec::new();
    let there = own_other_devices(client).await?;
    // Who says that the user removed it. That one can be the false one.
    let out_by: SaidBy = load(client, OUT_BY).await?.unwrap_or_default();
    let says_so = |id: &DeviceId| {
        let by = out_by.get(id)?;
        let all = there.iter();
        let mut all = all.filter_map(|one| Some((one, *by.get(&mark(one))?)));
        // Rather the one that says it itself.
        let first = all.clone().find(|(_, is_first_hand)| *is_first_hand);
        let (one, is_first_hand) = first.or_else(|| all.next())?;
        let name = one.display_name().map(crate::trust::tidy);
        Some(json!({ "name": name, "code": code(&mark(one)), "heard": !is_first_hand }))
    };
    for device in &there {
        // The user wanted it gone, and only this device knows. Everybody else still writes to it.
        if cut.get(device.device_id()) == Some(&true) {
            let name = device.display_name().map(crate::trust::tidy);
            let mark = mark(device);
            all.push(json!({ "id": device.device_id(), "code": code(&mark), "mark": mark, "name": name, "at": now(), "cut": true }));
            continue;
        }
        let mark = mark(device);
        let is_due = |at: &u64| has_waited(&mark, *at, later(device.device_id()));
        if let Some(at) = added(device).filter(is_due) {
            let name = device.display_name().map(crate::trust::tidy);
            let out_by = says_so(device.device_id());
            all.push(json!({ "id": device.device_id(), "code": code(&mark), "mark": mark, "name": name, "at": at, "out_by": out_by }));
        }
    }
    // One that isn't there any more could read everything while it was.
    let there: Marks = there.iter().map(mark).collect();
    // After starting over it isn't approved any more, and still signed in.
    let own = client.user_id().expect("signed in");
    let listed = client.encryption().get_user_devices(own).await;
    let listed = listed.map_err(internal)?;
    let listed: Marks = listed.devices().map(|device| mark(&device)).collect();
    let out = kept_out(client).await?;
    for (mark, at) in saved(client).await?.unwrap_or_default().0 {
        let id = <&DeviceId>::from(id_in(&mark));
        let is_due = at.is_some_and(|at| has_waited(&mark, at, later(id)));
        if is_due && !there.contains(&mark) && !out.contains(id) {
            let gone = !listed.contains(&mark);
            all.push(json!({ "id": id, "code": code(&mark), "mark": mark, "name": null, "at": at, "gone": gone, "left_out": !gone }));
        }
    }
    Ok(all)
}

/// The user said that this one isn't theirs, and it's gone by itself. What it said since it came doesn't count.
/// One that is still signed in has to be removed, which takes the password: if it heard of this before, it could
/// do the same to this one first.
pub(crate) async fn is_strange(active: &Active, mark: &str) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let client = &active.client;
    let known = saved(client).await?.unwrap_or_default();
    let own = client.user_id().expect("signed in");
    let listed = client.encryption().get_user_devices(own).await;
    let listed = listed.map_err(internal)?;
    let is_there = listed.devices().any(|one| self::mark(&one) == mark);
    if is_there || !known.0.contains_key(mark) {
        return Ok(());
    }
    let begun = Begun::from([(id_in(mark).into(), Some(now()))]);
    finish_removing(active, &begun, false).await
}

/// The user said that these are theirs, by the marks that they were asked about: the server could show
/// another key under the same name by now. If one of them was removed, it's one of them again.
pub(crate) async fn are_known(active: &Active, marks: &Marks) -> Result<()> {
    let turn = active.own_devices.lock().await;
    let client = &active.client;
    let there = own_other_devices(client).await?;
    let there: Marks = there.iter().map(mark).collect();
    let mut known = saved(client).await?.unwrap_or_default();
    for mark in marks {
        if there.contains(mark) || known.0.contains_key(mark) {
            known.0.insert(mark.clone(), None);
            waits_no_more(mark);
        }
    }
    save(client, &known).await?;
    let ids: Vec<_> = there
        .intersection(marks)
        .map(|mark| id_in(mark).into())
        .collect();
    let let_in = client.encryption().let_back_in(&ids).await;
    let_in.map_err(internal)?;
    let mut cut = cut(client).await?;
    cut.retain(|id, _| !ids.contains(id));
    put(client, CUT, &cut).await?;
    let mut half: Removed = load(client, HALF).await?.unwrap_or_default();
    half.retain(|id, _| !ids.contains(id));
    put(client, HALF, &half).await?;
    let mut out_by: SaidBy = load(client, OUT_BY).await?.unwrap_or_default();
    let mut denied: Denied = load(client, DENIED).await?.unwrap_or_default();
    for id in &ids {
        for (by, _) in out_by.remove(id).unwrap_or_default() {
            let (times, at) = denied.entry(id.clone()).or_default().entry(by).or_default();
            (*times, *at) = (times.saturating_add(1), Moment::now());
        }
    }
    put(client, DENIED, &denied).await?;
    put(client, OUT_BY, &out_by).await?;
    // What another device said before that counts no more, also if it gets here only now.
    let mut out = removed(client).await?;
    let at = crate::clock::to_sign_at_most();
    out.iter_mut()
        .filter(|(id, _)| ids.contains(id))
        .for_each(|(_, was)| *was = at.max(*was));
    put(client, REMOVED, &out).await?;
    let mut since: Removed = load(client, SINCE).await?.unwrap_or_default();
    since.retain(|id, _| !ids.contains(id));
    put(client, SINCE, &since).await?;
    // If one is removed once more, it's out since then.
    let mut here: Removed = load(client, REMOVED_HERE).await?.unwrap_or_default();
    here.retain(|id, _| !ids.contains(id));
    put(client, REMOVED_HERE, &here).await?;
    // What these said until now wasn't believed, and they don't say it again by themselves.
    crate::own::ask_for_all(client).await?;
    look_at_backup(client).await?;
    drop(turn);
    Ok(())
}

/// The ones that the user knows now hear what this device knows. Whoever answered doesn't wait for
/// that: the question covers the whole app, and the line can hang.
pub(crate) async fn tell_known(account: &Weak<Active>) -> Option<Arc<Active>> {
    let mut is_noted = false;
    for tries in 0..TRIES_AT_ONCE {
        if tries > 0 {
            tokio::time::sleep(TELL_AGAIN).await;
        }
        let active = account.upgrade()?;
        let looked = look(&active).await;
        // Once. Whoever isn't reached with it hears it from `look`.
        let told = match is_noted {
            true => Ok(()),
            false => crate::own::tell_who_is_out(&active.client).await,
        };
        is_noted |= told.is_ok();
        match (looked, told) {
            (Ok(Next::In(_)), Ok(())) => return Some(active),
            (Err(error), _) | (_, Err(error)) => {
                tracing::warn!("The devices that are known now haven't heard everything: {error}");
            }
            _ => {}
        }
    }
    // One of them can't be reached at all. `watch_own_devices` goes on trying, and what comes after this is for the
    // others.
    account.upgrade()
}

const TRIES_AT_ONCE: u32 = 5;

/// The devices that this one has seen, itself among them. It asks about the new ones by itself, so the
/// others needn't. Only what may come from a removed one isn't passed on.
pub(crate) async fn seen_here(client: &Client) -> Result<Marks> {
    let known = saved(client).await?.unwrap_or_default();
    let unclear = unclear(client).await?;
    let out = kept_out(client).await?;
    let own = client.encryption().get_own_device().await?;
    let seen = known.0.into_keys();
    let seen = seen.filter(|mark| !unclear(mark) && !out.contains(<&DeviceId>::from(id_in(mark))));
    Ok(seen.chain(own.as_ref().map(mark)).collect())
}

/// Another device of this user says which ones it knows.
pub(crate) async fn heard(active: &Active, by: String, these: Marks) -> Result<()> {
    let turn = active.own_devices.lock().await;
    let client = &active.client;
    let mut all: BTreeMap<String, Marks> = load(client, HEARD).await?.unwrap_or_default();
    // Those that were removed since have said nothing. And nobody has so many.
    let out = kept_out(client).await?;
    all.retain(|by, _| !out.contains(<&DeviceId>::from(id_in(by))));
    let known = all.entry(by).or_default();
    for one in these.into_iter().filter(|one| one.len() <= 400) {
        if known.len() < MOST_OUT {
            known.insert(one);
        }
    }
    put(client, HEARD, &all).await?;
    drop(turn);
    look(active).await.map(drop)
}

/// Those of these devices that the user knows, or knew before they signed out. For another device, that hears what
/// these said and may never see them.
pub(crate) async fn vouch_for(client: &Client, these: Marks) -> Result<Marks> {
    let doubts = doubts(client).await?;
    let is_fine =
        |mark: &String| doubts.clear.contains(mark) && !doubts.out.contains_key(id_in(mark));
    Ok(these.into_iter().filter(is_fine).collect())
}

/// Another device of this user vouches for these.
pub(crate) async fn are_vouched_for(active: &Active, by: &str, these: Marks) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let client = &active.client;
    let mut all: BTreeMap<String, Marks> = load(client, VOUCHED).await?.unwrap_or_default();
    let before = all.clone();
    let known = all.entry(by.to_owned()).or_default();
    for one in these.into_iter().filter(|one| one.len() <= 400) {
        if known.len() < MOST_OUT {
            known.insert(one);
        }
    }
    if all != before {
        put(client, VOUCHED, &all).await?;
    }
    Ok(())
}

/// Takes note that these aren't there any more, neither in the list nor among the keys.
pub(crate) async fn are_gone(active: &Active, devices: &[Device]) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let mut known = saved(&active.client).await?.unwrap_or_default();
    known.gone(&devices.iter().map(mark).collect::<Vec<_>>());
    save(&active.client, &known).await
}

/// So long a removal waits for what the others noted.
const NOTES: std::time::Duration = std::time::Duration::from_secs(6);

/// Removes devices from the account with `remove`. From then on they get nothing from here, whatever
/// the server says about them: the news of it takes a moment, and the server could keep it back. It
/// could also hide one just while it's removed, so they count by name.
///
/// The user's other devices hear it from this one, because they have only the server's list otherwise.
/// And if the server still shows it later on, the user is asked about it.
pub(crate) async fn remove(
    active: &Active,
    ids: &[OwnedDeviceId],
    remove: impl Future<Output = Result<()>>,
) -> Result<()> {
    let now = Now::begin(active, ids);
    // The app can be closed before the answer comes, and the server decides when it does.
    let begin = async || {
        let began = crate::disappearing::now();
        let begun = ids.iter().map(|id| (id.clone(), Some(began)));
        change_removing(&active.client, |all| all.extend(begun)).await?;
        Ok::<_, crate::Error>(began)
    };
    let mut began = begin().await?;
    crate::calls::look_again(active).await;
    // What stands in the account counts for nothing once a device was removed. Somebody can have signed in just now
    // to do that.
    if !is_any_out(&active.client).await? {
        // Of the groups it's here already, if their list is.
        let notes = async {
            while !crate::rooms::has_list_come(&active.client).await {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            crate::let_in::take_in_notes(&active.client).await;
            tokio::join!(
                crate::blocked::take_in_note(&active.client),
                crate::aside::take_in_note(active)
            );
        };
        if tokio::time::timeout(NOTES, notes).await.is_err() {
            tracing::warn!("A device is removed before everything was read that the account says");
        }
        // Or all of that would be from after it.
        began = begin().await?;
    }
    let done = remove.await;
    if let Err(error) = &done
        && !error.may_have_worked()
    {
        // An earlier try can still wait for its answer, and may have worked. This one counts until nothing says any
        // more that it was begun, or it would pass for cut short right now.
        change_removing(&active.client, |all| {
            let tries = active.tries.lock().expect("not poisoned");
            let others = |id: &OwnedDeviceId| tries.get(id).is_some_and(|times| *times > 1);
            all.retain(|id, _| !ids.contains(id) || others(id));
        })
        .await?;
        drop(now);
        crate::calls::look_again(active).await;
        return done;
    }
    // Whoever holds the turn can wait for the server, and this can't.
    let encryption = active.client.encryption();
    encryption.keep_out(ids).await.map_err(internal)?;
    drop(now);
    let turn = active.own_devices.lock().await;
    let ids = ids.iter().map(|id| (id.clone(), Some(began))).collect();
    finish_removing(active, &ids, done.is_err()).await?;
    drop(turn);
    let client = active.client.clone();
    active.spawn(async move {
        if let Err(error) = crate::own::tell_who_is_out(&client).await {
            tracing::warn!("The other devices hear later that one was removed: {error}");
        }
    });
    done
}

/// How many removals wait for the server right now. Until they're through, no other device is told anything:
/// it can be the one.
struct Now {
    removing: Arc<AtomicUsize>,
    tries: Arc<Tries>,
    ids: Vec<OwnedDeviceId>,
}

/// How many times each of them is being removed right now.
pub(crate) type Tries = std::sync::Mutex<BTreeMap<OwnedDeviceId, usize>>;

impl Now {
    fn begin(active: &Active, ids: &[OwnedDeviceId]) -> Self {
        active.removing.fetch_add(1, Ordering::SeqCst);
        let mut tries = active.tries.lock().expect("not poisoned");
        for id in ids {
            *tries.entry(id.clone()).or_default() += 1;
        }
        Self {
            removing: active.removing.clone(),
            tries: active.tries.clone(),
            ids: ids.to_vec(),
        }
    }
}

impl Drop for Now {
    fn drop(&mut self) {
        self.removing.fetch_sub(1, Ordering::SeqCst);
        let mut tries = self.tries.lock().expect("not poisoned");
        for id in &self.ids {
            if let Some(times) = tries.get_mut(id) {
                *times -= 1;
                if *times == 0 {
                    tries.remove(id);
                }
            }
        }
    }
}

/// They're out here, whatever the server says about them. If it's `unclear` whether that got through, the
/// server is asked, see [`see_what_was_cut`].
async fn finish_removing(active: &Active, these: &Begun, unclear: bool) -> Result<()> {
    let ids: Vec<_> = these.keys().cloned().collect();
    // One that the user never said yes to was somebody else's from the beginning.
    let known = saved(&active.client).await?.unwrap_or_default();
    let mut here: Removed = load(&active.client, REMOVED_HERE)
        .await?
        .unwrap_or_default();
    for (id, began) in these {
        let asked = known.asked_since(id).map(crate::clock::here);
        let since = asked.into_iter().chain(*began).min();
        if let Some(since) = since {
            let first = here.entry(id.clone()).or_insert(since);
            *first = since.min(*first);
        }
    }
    put(&active.client, REMOVED_HERE, &here).await?;
    let mut to_confirm: BTreeSet<OwnedDeviceId> =
        load(&active.client, TO_CONFIRM).await?.unwrap_or_default();
    to_confirm.extend(ids.iter().cloned());
    put(&active.client, TO_CONFIRM, &to_confirm).await?;
    let mut cut = cut(&active.client).await?;
    for id in &ids {
        match unclear {
            true => cut.insert(id.clone(), false),
            false => cut.remove(id),
        };
    }
    put(&active.client, CUT, &cut).await?;
    let backup = active.client.encryption().symmetric_backup();
    if let Some(key) = backup.key().await? {
        // Any approved device gets it, or had the recovery key.
        let ids = ids.iter().map(ToString::to_string);
        backup
            .note_who_has(&SymmetricBackup::name(&key), ids)
            .await?;
    }
    // Not when the answer came: the server can hold that back, and what they said meanwhile would count.
    // If the user had said that one is theirs, the others take only a later word.
    let before = removed(&active.client).await?;
    let since = these.iter().map(|(id, began)| {
        let began = began.map(crate::clock::at_the_server);
        let after = before.get(id).map_or(0, |last| last.saturating_add(1));
        (
            id.clone(),
            began.unwrap_or(u64::MAX).min(to_sign()).max(after),
        )
    });
    let first = here.iter().filter(|(id, _)| these.contains_key(*id));
    let first = first.map(|(id, since)| (id.clone(), crate::clock::at_the_server(*since)));
    shut_out(active, &since.collect(), &first.collect()).await?;
    change_removing(&active.client, |all| {
        all.retain(|id, _| !these.contains_key(id));
    })
    .await
}

async fn cut(client: &Client) -> Result<BTreeMap<OwnedDeviceId, bool>> {
    Ok(load(client, CUT).await?.unwrap_or_default())
}

/// Whether the server still has those whose removal was cut short. Without an answer it's asked again.
async fn see_what_was_cut(client: &Client) -> Result<()> {
    let mut cut = cut(client).await?;
    if cut.is_empty() {
        return Ok(());
    }
    let own = client.user_id().expect("signed in");
    if cut.values().any(|is_there| !is_there) {
        crate::error::soon(client.encryption().request_user_identity(own)).await?;
    }
    let there = own_other_devices(client).await?;
    let is_there = |id: &OwnedDeviceId| there.iter().any(|one| one.device_id() == id);
    let before = cut.clone();
    cut.retain(|id, _| is_there(id));
    cut.values_mut().for_each(|is_there| *is_there = true);
    if cut != before {
        put(client, CUT, &cut).await?;
    }
    Ok(())
}

/// Those that are being removed, and when that began by the clock of this device.
type Begun = BTreeMap<OwnedDeviceId, Option<u64>>;

#[derive(Deserialize)]
#[serde(untagged)]
enum BegunAsWritten {
    Now(Begun),
    /// Until 1 January 2027.
    Before(Vec<OwnedDeviceId>),
}

async fn begun(client: &Client) -> Result<Begun> {
    Ok(match load(client, REMOVING).await? {
        Some(BegunAsWritten::Now(begun)) => begun,
        Some(BegunAsWritten::Before(ids)) => ids.into_iter().map(|id| (id, None)).collect(),
        None => Begun::default(),
    })
}

/// More than one can be on its way out at a time.
async fn change_removing(client: &Client, change: impl FnOnce(&mut Begun)) -> Result<()> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = TURN.lock().await;
    let mut all = begun(client).await?;
    change(&mut all);
    put(client, REMOVING, &all).await
}

/// Before anything is sent or received. The rest of it takes longer, and is tried again if it fails: see
/// [`finish_what_was_begun`].
pub(crate) async fn keep_out_what_was_begun(client: &Client) -> Result<()> {
    let half: Removed = load(client, HALF).await?.unwrap_or_default();
    let begun = begun(client).await?;
    let ids: Vec<_> = begun.keys().chain(half.keys()).cloned().collect();
    if ids.is_empty() {
        return Ok(());
    }
    client.encryption().keep_out(&ids).await.map_err(internal)
}

/// What was begun and not finished, because the app was closed or the disk was full.
async fn finish_what_was_begun(active: &Active) -> Result<()> {
    let client = &active.client;
    // One that began just now can still end with a wrong password. It takes its own note away before it ends.
    let is_any_under_way = || active.removing.load(Ordering::SeqCst) > 0;
    if is_any_under_way() {
        return Ok(());
    }
    let begun = begun(client).await?;
    if is_any_under_way() {
        return Ok(());
    }
    if !begun.is_empty() {
        tracing::warn!("A device was about to be removed, and nobody knows whether it was");
        finish_removing(active, &begun, true).await?;
    }
    let shutting: Removed = load(client, HALF).await?.unwrap_or_default();
    if !shutting.is_empty() {
        shut_out(active, &shutting, &Removed::new()).await?;
    }
    if client
        .state_store()
        .get_custom_value(DOUBTS_DUE)
        .await?
        .is_some()
    {
        doubt_lists(active, &doubts(client).await?, false).await?;
        doubt_what_they_wrote(client).await?;
        no_doubts_due(client).await?;
    }
    let noted = removed(client).await?;
    let mut half = kept_out(client).await?;
    half.retain(|id| !noted.contains_key(id));
    if !half.is_empty() {
        let at = to_sign();
        // An app from before didn't note that they know the key of the backup.
        let backup = client.encryption().symmetric_backup();
        if let Some(key) = backup.key().await? {
            let ids = half.iter().map(ToString::to_string);
            backup
                .note_who_has(&SymmetricBackup::name(&key), ids)
                .await?;
        }
        let half = half.into_iter().map(|id| (id, at)).collect();
        shut_out(active, &half, &Removed::new()).await?;
    }
    Ok(())
}

async fn no_doubts_due(client: &Client) -> Result<()> {
    client.state_store().remove_custom_value(DOUBTS_DUE).await?;
    Ok(())
}

type Removed = BTreeMap<OwnedDeviceId, u64>;
type SaidBy = BTreeMap<OwnedDeviceId, BTreeMap<String, bool>>;
type Denied = BTreeMap<OwnedDeviceId, BTreeMap<String, (u32, Moment)>>;
/// Whoever is denied twice can make the app ask only so often.
const ASK_ONCE_MORE: u64 = 7 * 24 * 60 * 60 * 1000;

/// Those that were removed, without any that the user took back since. Another one can come under that name.
async fn kept_out(client: &Client) -> Result<BTreeSet<OwnedDeviceId>> {
    let out = client.encryption().who_is_kept_out().await;
    Ok(out.map_err(internal)?.into_iter().collect())
}

async fn removed(client: &Client) -> Result<Removed> {
    let saved = client.state_store().get_custom_value(REMOVED).await?;
    let saved = saved.map(|saved| serde_json::from_slice(&saved));
    Ok(saved.transpose()?.unwrap_or_default())
}

/// These are out, as the last word about it. What they said before that can count no more either: `first` is since
/// when.
async fn shut_out(active: &Active, new: &Removed, first: &Removed) -> Result<()> {
    let client = &active.client;
    let mut half: Removed = load(client, HALF).await?.unwrap_or_default();
    half.extend(new.clone());
    put(client, HALF, &half).await?;
    let ids: Vec<_> = new.keys().cloned().collect();
    client.encryption().keep_out(&ids).await.map_err(internal)?;
    let mut known = saved(client).await?;
    if let Some(known) = &mut known {
        known.ask_about(&ids, moment());
        save(client, known).await?;
    }
    let mut all = removed(client).await?;
    all.extend(new.clone());
    put(client, REMOVED, &all).await?;
    note_since(client, new).await?;
    note_since(client, first).await?;
    if let Some(known) = &known {
        say_who_gets_keys(client, known).await?;
    }
    let mut doubts = doubts(client).await?;
    let here: Removed = load(client, REMOVED_HERE).await?.unwrap_or_default();
    let mut to_confirm: BTreeSet<OwnedDeviceId> =
        load(client, TO_CONFIRM).await?.unwrap_or_default();
    let is_here = new.keys().any(|id| to_confirm.contains(id));
    for id in new.keys().filter(|id| to_confirm.contains(*id)) {
        // What this device heard until the user removed it is fine, see `out_here`.
        if let Some(began) = here.get(id) {
            let began = crate::clock::at_the_server(*began);
            doubts.out.insert(id.to_string(), began);
        }
    }
    doubt_lists(active, &doubts, is_here).await?;
    if is_here {
        to_confirm.retain(|id| !new.contains_key(id));
        put(client, TO_CONFIRM, &to_confirm).await?;
    }
    // What the user's devices said to each other signed until now doesn't count any more, and one of them may
    // not have read it yet.
    crate::own::tell_about_all_groups(client).await?;
    distrust_what_they_have(client).await?;
    doubt_what_they_wrote(client).await?;
    half.retain(|id, _| !new.contains_key(id));
    put(client, HALF, &half).await
}

/// No time zone and no server makes so much of a difference.
const DAYS_AHEAD: u64 = 2 * 26 * 60 * 60 * 1000;

/// Since when each of those that were removed is out, by the clock here.
async fn out_here(client: &Client) -> Result<BTreeMap<String, u64>> {
    let out = kept_out(client).await?;
    let here: Removed = load(client, REMOVED_HERE).await?.unwrap_or_default();
    let since: Removed = load(client, SINCE).await?.unwrap_or_default();
    let when = removed(client).await?.into_iter();
    // Those without a time are from before it was noted.
    let when = when.filter(|(id, at)| *at > 1 && out.contains(id));
    // Somebody who lost their phone signs in on a new one and removes the other from there, minutes later. What
    // this one took from the backup or the account until then is fine.
    Ok(when
        .map(|(id, at)| {
            let by_clock = |at| crate::clock::here(at).saturating_sub(CLOCKS_DIFFER);
            // The clock here can have been ahead by days when it was removed.
            let here = here.get(&id).map(|here| match crate::clock::here(at) {
                right if *here > right.saturating_add(DAYS_AHEAD) => right,
                _ => *here,
            });
            let here = here.unwrap_or_else(|| by_clock(at));
            // Another one knows that it was somebody else's from an earlier time on.
            let since = since.get(&id).filter(|since| **since < at);
            let since = since.map_or(here, |since| here.min(by_clock(*since)));
            (id.to_string(), since)
        })
        .collect())
}

/// The same by the server's clock.
pub(crate) async fn out_there(client: &Client) -> Result<BTreeMap<String, u64>> {
    let out = out_here(client).await?.into_iter();
    Ok(out
        .map(|(id, at)| (id, crate::clock::at_the_server(at)))
        .collect())
}

/// What one of these said since then doesn't count, by the server's clock.
pub(crate) async fn doubts(client: &Client) -> Result<Doubts> {
    let out = kept_out(client).await?;
    let since: Removed = load(client, SINCE).await?.unwrap_or_default();
    let when = removed(client).await?.into_iter();
    let when = when.filter(|(id, _)| out.contains(id)).map(|(id, at)| {
        let at = since.get(&id).copied().unwrap_or(at);
        (id, at)
    });
    let mut clear: Marks = load(client, EVER_CLEAR).await?.unwrap_or_default();
    let known = saved(client).await?.unwrap_or_default();
    clear.extend(
        known
            .0
            .iter()
            .filter(|(_, since)| since.is_none())
            .map(|(mark, _)| mark.clone()),
    );
    let asks: Marks = known
        .0
        .into_iter()
        .filter_map(|(mark, since)| since.map(|_| mark))
        .collect();
    clear.retain(|mark| !asks.contains(mark));
    // What one of them says of others counts as long as itself does.
    let vouched: BTreeMap<String, Marks> = load(client, VOUCHED).await?.unwrap_or_default();
    let mut vouched: Marks = vouched
        .into_iter()
        .filter(|(by, _)| clear.contains(by) && !out.contains(<&DeviceId>::from(id_in(by))))
        .flat_map(|(_, these)| these)
        .collect();
    vouched.retain(|mark| !asks.contains(mark));
    clear.extend(vouched);
    let own = client
        .encryption()
        .get_own_device()
        .await
        .map_err(internal)?;
    clear.extend(own.map(|own| mark(&own)));
    Ok(Doubts {
        // Those without a time are from before it was noted.
        out: when
            .filter(|(_, at)| *at > 1)
            .map(|(id, at)| (id.to_string(), at.saturating_sub(CLOCKS_DIFFER)))
            .collect(),
        clear,
    })
}

/// The first time counts here. Whoever has a removed device, or doesn't know better, can name a later one. Returns
/// whether that's news.
async fn note_since(client: &Client, all: &Removed) -> Result<bool> {
    let before: Removed = load(client, SINCE).await?.unwrap_or_default();
    let known = removed(client).await?;
    let out = kept_out(client).await?;
    let mut since = before.clone();
    // One that the user has taken back is out again only by a later word.
    let is_news = |id: &OwnedDeviceId, at: u64| {
        known
            .get(id)
            .is_some_and(|last| out.contains(id) || at > *last)
    };
    for (id, at) in all.iter().filter(|(id, at)| **at > 1 && is_news(id, **at)) {
        let first = since.entry(id.clone()).or_insert(*at);
        *first = (*first).min(*at);
    }
    if since != before {
        put(client, SINCE, &since).await?;
    }
    Ok(since != before)
}

async fn doubt_lists(active: &Active, doubts: &Doubts, is_here: bool) -> Result<()> {
    crate::blocked::doubt(active, doubts, is_here).await?;
    crate::aside::doubt(active, doubts, is_here).await?;
    Ok(())
}

/// The server can hold the news of a removed device back from another one that has just come, while that one
/// takes everything from the backup. Both know the key of it, so what this one took by then can be theirs.
async fn doubt_what_they_wrote(client: &Client) -> Result<()> {
    let when = out_here(client).await?;
    if let Some(since) = when.values().min() {
        let who = client.encryption().doubt_notes(*since).await;
        let who = who.map_err(internal)?;
        if !who.is_empty() {
            tracing::warn!(
                "A removed device could write the notes about {} people",
                who.len()
            );
        }
    }
    let strangers = strangers(client).await?;
    let mut there = out_there(client).await?;
    there.extend(strangers.iter().cloned().map(|id| (id, 0)));
    crate::own::doubt(client, &there).await?;
    let backup = client.encryption().symmetric_backup();
    let doubted = backup.doubt_what_they_wrote(&when).await?;
    if doubted > 0 {
        tracing::warn!("{doubted} keys came from a backup that a removed device could write to");
    }
    let mut when = when;
    when.extend(strangers.into_iter().map(|id| (id, 0)));
    // Last, because then the others are asked about all of these.
    crate::senders::doubt(client, &when).await
}

/// Those that were there when this device came, and that the others don't know. Nothing that they ever said
/// counts, unless the user has said that they're theirs.
async fn strangers(client: &Client) -> Result<BTreeSet<String>> {
    let doubted: Marks = load(client, DOUBTED).await?.unwrap_or_default();
    let known = saved(client).await?.unwrap_or_default();
    let strangers = doubted.iter().filter(|mark| !known.is_clear(mark));
    Ok(strangers.map(|mark| id_in(mark).to_owned()).collect())
}

/// Whoever has a device that was removed knows the key of the backup. With the server's help they can put
/// keys there that say they're from a contact, and then write in that person's name. So nothing is taken
/// from there until the user makes a new recovery key.
///
/// Other devices of this user hear the name of the key that this one has. If they have a newer one that
/// the removed device got too, they know that by themselves.
async fn look_at_backup(client: &Client) -> Result<()> {
    distrust_what_they_have(client).await?;
    let backup = client.encryption().symmetric_backup();
    if let Some(key) = backup.key().await? {
        let who = backup.who_has(&SymmetricBackup::name(&key)).await?;
        if who.is_disjoint(&names_of(kept_out(client).await?)) {
            if backup.distrusted_key().await?.is_some() {
                // What came from there meanwhile says nothing about who wrote it.
                crate::trust::fetch_again(client).await?;
            }
            backup.distrust(false).await?;
        }
    }
    Ok(())
}

/// See [`SymmetricBackup::distrust_what_they_have`].
pub(crate) async fn distrust_what_they_have(client: &Client) -> Result<()> {
    let out = names_of(kept_out(client).await?);
    let backup = client.encryption().symmetric_backup();
    Ok(backup.distrust_what_they_have(&out).await?)
}

/// Another device of this user says that whoever was removed has the key with this name.
pub(crate) async fn distrust_key(client: &Client, name: &str) -> Result<()> {
    let backup = client.encryption().symmetric_backup();
    let out = names_of(kept_out(client).await?);
    backup.note_who_has(name, out).await?;
    backup.distrust_key(name).await?;
    doubt_what_they_wrote(client).await
}

fn names_of(ids: BTreeSet<OwnedDeviceId>) -> BTreeSet<String> {
    ids.into_iter().map(|id| id.to_string()).collect()
}

/// The devices that get nothing from here and when that was said last, and since when what they said counts no more.
pub(crate) async fn who_is_out(client: &Client) -> Result<(Removed, Removed)> {
    let ids = client.encryption().who_is_kept_out().await;
    let removed = removed(client).await?;
    let mut since: Removed = load(client, SINCE).await?.unwrap_or_default();
    // Those without a time are from before it was noted.
    let out: Removed = ids
        .map_err(internal)?
        .into_iter()
        .map(|id| {
            let at = removed.get(&id).copied().unwrap_or(1);
            (id, at)
        })
        .collect();
    since.retain(|id, at| out.get(id).is_some_and(|last| *at < *last));
    Ok((out, since))
}

/// Those that the user removed on this device.
pub(crate) async fn removed_here(client: &Client) -> Result<BTreeSet<OwnedDeviceId>> {
    let here: Removed = load(client, REMOVED_HERE).await?.unwrap_or_default();
    Ok(here.into_keys().collect())
}

/// What counts of it: only news, and nothing from days to come. Of too many names, only those of devices
/// that were `seen`.
fn believed(all: Removed, known: &Removed, seen: Option<&[OwnedDeviceId]>, latest: u64) -> Removed {
    all.into_iter()
        .map(|(id, at)| (id, at.min(latest)))
        .filter(|(id, at)| {
            known.get(id).is_none_or(|known| known < at)
                && seen.is_none_or(|seen| seen.contains(id))
                && id.as_str().len() <= 255
        })
        .collect()
}

/// Another device of this user removed these. It says so again whenever it starts, and that counts
/// once: the user can have said since that one is theirs.
///
/// The one that says so can be the one that is to be removed. So it doesn't fill this one with names, and no
/// time that is still to come makes its word the last one.
///
/// Once the user has said that one of these is theirs, whoever had said that it was removed can't shut it out any
/// more. Two devices of theirs would stay apart for good otherwise, and neither would hear from the other that the
/// third one, which says so, is gone. The user is asked once more then, in case they did remove it since.
pub(crate) async fn are_out(
    active: &Active,
    by: &str,
    mut all: Removed,
    mut since: Removed,
    here: &BTreeSet<OwnedDeviceId>,
) -> Result<()> {
    let _turn = active.own_devices.lock().await;
    let client = &active.client;
    // This one can have seen it long before the one that says so, and nobody here has said that it's theirs.
    let asks = saved(client).await?.unwrap_or_default();
    for (id, at) in &all {
        if let Some(asked) = asks.asked_since(id) {
            let first = since.entry(id.clone()).or_insert(*at);
            *first = asked.min(*first);
        }
    }
    let known = removed(client).await?;
    let denied: Denied = load(client, DENIED).await?.unwrap_or_default();
    let (denied, said): (Removed, _) = all.into_iter().partition(|(id, _)| {
        let by = denied.get(id).and_then(|denied| denied.get(by));
        by.is_some()
    });
    all = said;
    since.retain(|id, _| !denied.contains_key(id));
    ask_once_more(client, by, believed(denied, &known, None, to_sign())).await?;
    // That one is out isn't news each time again because its time is still to come.
    let (out, latest) = (kept_out(client).await?, to_sign());
    all.retain(|id, at| *at <= latest || !out.contains(id));
    // It comes with everything that the others say, and is mostly nothing new.
    let was_due = load::<bool>(client, DOUBTS_DUE).await?.is_some();
    let noted: Removed = load(client, SINCE).await?.unwrap_or_default();
    let said_by: SaidBy = load(client, OUT_BY).await?.unwrap_or_default();
    let is_noted = |(id, at): (&OwnedDeviceId, &u64)| {
        *at <= 1 || noted.get(id).is_some_and(|first| first <= at)
    };
    let is_known = |(id, at): (&OwnedDeviceId, &u64)| {
        known.get(id).is_some_and(|last| last >= at)
            && said_by.get(id).is_some_and(|all| all.contains_key(by))
    };
    if !was_due
        && all.iter().all(|one| is_noted(one) && is_known(one))
        && since.iter().all(is_noted)
    {
        return Ok(());
    }
    let is_full = known.len() + all.len() > MOST_OUT;
    let mut seen = seen(client).await?;
    if is_full {
        let there = own_other_devices(client).await?;
        seen.extend(there.iter().map(|device| device.device_id().to_owned()));
    }
    let seen = is_full.then_some(&*seen);
    // Once the time is noted, the same word again is no news.
    put(client, DOUBTS_DUE, &true).await?;
    let is_first = note_since(client, &all).await? | note_since(client, &since).await?;
    // Also whoever says it with an earlier time than somebody else did. If the user says then that it's theirs, that
    // one can't shut it out any more either.
    let agree: Vec<_> = (all.keys().filter(|id| known.contains_key(*id)).cloned()).collect();
    if !agree.is_empty() {
        let mut out_by: SaidBy = load(client, OUT_BY).await?.unwrap_or_default();
        for id in agree {
            let out_by = out_by.entry(id.clone()).or_default();
            out_by.entry(by.to_owned()).or_insert(here.contains(&id));
        }
        put(client, OUT_BY, &out_by).await?;
    }
    let mut all = believed(all, &known, seen, to_sign());
    all.retain(|id, _| Some(&**id) != client.device_id());
    if all.is_empty() {
        if is_first || was_due {
            doubt_lists(active, &doubts(client).await?, false).await?;
            doubt_what_they_wrote(client).await?;
        }
        return no_doubts_due(client).await;
    }
    let mut out_by: SaidBy = load(client, OUT_BY).await?.unwrap_or_default();
    for id in all.keys() {
        let out_by = out_by.entry(id.clone()).or_default();
        out_by.insert(by.to_owned(), here.contains(id));
    }
    put(client, OUT_BY, &out_by).await?;
    shut_out(active, &all, &since).await?;
    no_doubts_due(client).await
}

/// See [`are_out`].
async fn ask_once_more(client: &Client, by: &str, all: Removed) -> Result<()> {
    if all.is_empty() {
        return Ok(());
    }
    let denied: Denied = load(client, DENIED).await?.unwrap_or_default();
    let Some(mut known) = saved(client).await? else {
        return Ok(());
    };
    let now = Moment::now();
    let asks = |id: &OwnedDeviceId| {
        let last = denied.get(id).and_then(|denied| denied.get(by));
        last.is_none_or(|(times, at)| *times < 2 || at.at_most(now) > ASK_ONCE_MORE)
    };
    let ids: Vec<_> = all.into_keys().filter(asks).collect();
    known.ask_about(&ids, moment());
    save(client, &known).await?;
    let mut out_by: SaidBy = load(client, OUT_BY).await?.unwrap_or_default();
    for id in ids {
        let out_by = out_by.entry(id).or_default();
        out_by.entry(by.to_owned()).or_insert(true);
    }
    put(client, OUT_BY, &out_by).await
}

/// The names of the approved devices that were ever seen here and not signed out since.
pub(crate) async fn seen(client: &Client) -> Result<Vec<OwnedDeviceId>> {
    let known = saved(client).await?.unwrap_or_default();
    Ok(known.0.keys().map(|mark| id_in(mark).into()).collect())
}

async fn save(client: &Client, known: &Known) -> Result<()> {
    let before: Marks = load(client, EVER_CLEAR).await?.unwrap_or_default();
    // Also those that go with this change: an app from before didn't note them.
    let last = saved(client).await?.unwrap_or_default();
    let clear = last.0.iter().chain(&known.0);
    let clear = clear.filter(|(_, since)| since.is_none());
    let mut ever = before.clone();
    ever.extend(clear.map(|(mark, _)| mark.clone()));
    if ever != before && ever.len() <= MOST_CLEAR {
        put(client, EVER_CLEAR, &ever).await?;
    }
    put(client, KNOWN, known).await?;
    say_who_gets_keys(client, known).await
}

/// Once a device was removed, the user's others get the keys of messages from here only if the user knows
/// them. Whoever has the one that was removed can approve more. The question about a new one covers the
/// app, so little is written before the answer.
async fn say_who_gets_keys(client: &Client, known: &Known) -> Result<()> {
    let clear = known.0.keys().filter(|mark| known.is_clear(mark)).cloned();
    let clear = (!removed(client).await?.is_empty()).then(|| clear.collect());
    let said = client.encryption().share_only_with(clear.as_ref()).await;
    said.map_err(internal)
}

/// Remembers which approved devices there are. Returns how long it is until there's something to ask.
async fn look(active: &Active) -> Result<Next> {
    if active.removing.load(Ordering::SeqCst) > 0 {
        return Ok(Next::Again(None));
    }
    let turn = active.own_devices.lock().await;
    let client = &active.client;
    finish_what_was_begun(active).await?;
    let own = client.encryption().get_own_device().await?;
    // Until this device is approved, it can't tell which of the others are.
    if !own.is_some_and(|device| device.is_cross_signed_by_owner()) {
        return Ok(Next::In(None));
    }
    let is_cut_clear = see_what_was_cut(client).await;
    if let Err(error) = &is_cut_clear {
        tracing::warn!("Nobody knows yet whether a device was removed: {error}");
    }
    let devices = own_other_devices(client).await?;
    let before = saved(client).await?;
    let first = before.is_none();
    let had = before.as_ref().map(|known| known.0.clone());
    let out = kept_out(client).await?;
    let is_out = |mark: &str| out.contains::<DeviceId>(id_in(mark).into());
    let mut known = Known::look(before, devices.iter().map(mark).collect(), moment(), is_out);
    if first {
        crate::own::has_just_come(client, devices.iter().map(mark).collect()).await?;
        put(client, FIRST, &known.0.keys().collect::<Vec<_>>()).await?;
    }
    if let Some(heard) = load::<BTreeMap<String, Marks>>(client, HEARD).await? {
        let mut first: Marks = load(client, FIRST).await?.unwrap_or_default();
        let before = first.clone();
        for (by, these) in &heard {
            known.compare(&mut first, by, these, moment());
        }
        if first != before {
            let mut doubted: Marks = load(client, DOUBTED).await?.unwrap_or_default();
            doubted.extend(before.difference(&first).cloned());
            put(client, DOUBTED, &doubted).await?;
            save(client, &known).await?;
            // They may have said something here already, when nobody knew better.
            doubt_lists(active, &doubts(client).await?, false).await?;
            doubt_what_they_wrote(client).await?;
            // Not before: the next look goes by that.
            put(client, FIRST, &first).await?;
        }
    }
    if first || had.as_ref() != Some(&known.0) {
        save(client, &known).await?;
    }
    // Until 31 December 2026 nobody said it.
    say_who_gets_keys(client, &known).await?;
    // Where one was removed before, a new one hears nothing until the user knows it.
    let unclear = unclear(client).await?;
    let (unclear, clear): (Vec<_>, Vec<_>) =
        devices.iter().partition(|device| unclear(&mark(device)));
    // The server can take its time with each of these, and the user can remove a device meanwhile.
    drop(turn);
    let Ok(_telling) = active.telling.try_lock() else {
        return Ok(Next::Again(None));
    };
    // That first: until they know it, they give the removed one everything.
    let all_hear = crate::own::say_who_is_out(client).await;
    if let Err(error) = &all_hear {
        tracing::info!("The other devices hear later who was removed: {error}");
    }
    let told = crate::own::tell_new_ones(client, &clear, &unclear).await;
    if let Err(error) = &told {
        tracing::warn!("A new device doesn't know yet what this one knows: {error}");
    }
    if let Err(error) = crate::own::tell_what_is_unheard(client).await {
        tracing::info!("The other devices hear later what this one knows: {error}");
    }
    let unheard = unheard(client).await?;
    let mut heard = clear.clone();
    heard.retain(|device| !unheard(&mark(device)));
    let given = crate::trust::give_backup_key(client, &heard).await;
    if let Err(error) = &given {
        tracing::warn!("A new device doesn't have the key of the backup yet: {error}");
    }
    let later = later(client).await?;
    let since = known.0.iter();
    let due = since.filter_map(|(mark, since)| Some((*since)? + later(id_in(mark).into())));
    let present = moment();
    let next = due.filter(|at| *at > present).min();
    let next = next.map(|at| Duration::from_millis(at - present));
    let again = all_hear.as_ref().ok().and_then(|(_, again)| *again);
    let next = next.into_iter().chain(again).min();
    let is_done = matches!(
        (&told, &given, &all_hear),
        (Ok(true), Ok(true), Ok((true, _)))
    ) && is_cut_clear.is_ok();
    Ok(if is_done {
        Next::In(next)
    } else {
        Next::Again(next)
    })
}

/// When something is due the next time, as far as anybody knows.
enum Next {
    In(Option<Duration>),
    /// Or sooner, because one of the devices couldn't be reached.
    Again(Option<Duration>),
}

impl Next {
    /// The more often in a row one couldn't be reached, the longer it waits. What is due isn't late because of that.
    fn wait(self, tries: &mut u32) -> Option<Duration> {
        match self {
            Self::In(due) => {
                *tries = 0;
                due
            }
            Self::Again(due) => {
                let again = TELL_AGAIN * 2_u32.pow((*tries).min(5));
                *tries = tries.saturating_add(1);
                Some(due.map_or(again, |due| due.min(again)))
            }
        }
    }
}

impl Engine {
    pub(crate) fn watch_own_devices(&self, active: &Arc<Active>) {
        let (engine, account) = (self.clone(), Arc::downgrade(active));
        let encryption = active.client.encryption();
        let own = active.client.user_id().expect("signed in").to_owned();
        active.spawn(async move {
            let (Ok(devices), Ok(identities)) = (
                encryption.devices_stream().await,
                encryption.user_identities_stream().await,
            ) else {
                return;
            };
            let devices =
                devices.map(|now| now.new.contains_key(&own) || now.changed.contains_key(&own));
            let people =
                identities.map(|now| now.new.contains_key(&own) || now.changed.contains_key(&own));
            let mut changes = pin!(futures_util::stream::select(devices, people));
            // Before the server is asked anything: it could take its time with the answer.
            if let Some(active) = account.upgrade() {
                let turn = active.own_devices.lock().await;
                if let Err(error) = finish_what_was_begun(&active).await {
                    tracing::warn!("A device isn't removed yet: {error}");
                }
                drop(turn);
            }
            if let Some(active) = account.upgrade()
                && let Err(error) = crate::own::tell_who_is_out(&active.client).await
            {
                tracing::warn!("The other devices don't hear again who was removed: {error}");
            }
            let (mut asked, mut tries) = (false, 0);
            loop {
                let wait = {
                    let Some(active) = account.upgrade() else {
                        return;
                    };
                    look(&active).await.unwrap_or_else(|error| {
                        tracing::warn!("Couldn't look at the own devices: {error}");
                        Next::Again(None)
                    })
                };
                let state = engine.state().await;
                if let Ok(state) = state {
                    let asks = state["new_devices"]
                        .as_array()
                        .is_some_and(|all| !all.is_empty());
                    // Also once there's nothing to ask any more, because the device has gone by itself.
                    let was_asking = match account.upgrade() {
                        Some(active) => crate::sign_ins::was_asking(&active.client).await,
                        None => false,
                    };
                    if asks || asked || was_asking {
                        engine.emit("app.state", state);
                    }
                    asked = asks;
                }
                // A computer that sleeps doesn't count the time, so it looks again now and then.
                let wait = wait.wait(&mut tries);
                let wait = wait.map_or(LATER, |wait| wait.as_millis() as u64 + 1000);
                let wait = Duration::from_millis(wait.min(10 * 60 * 1000));
                let mine = async {
                    while let Some(mine) = changes.next().await {
                        if mine {
                            return true;
                        }
                    }
                    false
                };
                if let Ok(false) = tokio::time::timeout(wait, mine).await {
                    return;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Known, LATER, Marks, Next, Removed, believed, code, id_in, is_over};

    #[test]
    fn one_that_cant_be_reached_makes_no_question_late() {
        let seconds = Duration::from_secs;
        let mut tries = 0;
        let waits = [(); 7].map(|()| Next::Again(None).wait(&mut tries));
        let doubled = [20, 40, 80, 160, 320, 640, 640];
        assert_eq!(waits, doubled.map(|wait| Some(seconds(wait))));
        assert_eq!(
            Next::Again(Some(seconds(15))).wait(&mut tries),
            Some(seconds(15))
        );
        assert_eq!(Next::In(None).wait(&mut tries), None);
        assert_eq!(
            Next::Again(Some(seconds(900))).wait(&mut tries),
            Some(seconds(20))
        );
    }

    #[test]
    fn whoever_sets_the_clock_isnt_asked_sooner() {
        let minute = Duration::from_secs(60);
        // The clock here was set, so nobody is sure, or the server told the time once more.
        assert!(!is_over(1_000, LATER, 0, 2 * minute));
        assert!(!is_over(1_000, LATER, 121_000, 2 * minute));
        assert!(is_over(1_000, LATER, 1_000 + LATER, 2 * minute));
        // A server that never tells it doesn't keep the question away.
        assert!(is_over(1_000, LATER, 0, 60 * minute));
        assert!(is_over(1_000, LATER, 1_000, 60 * minute));
        // Once another one was removed, nobody waits.
        assert!(is_over(1_000, 0, 0, Duration::ZERO));
    }

    #[test]
    fn a_device_shows_a_code_of_its_own() {
        assert_eq!(id_in("LOST x itskey"), "LOST x");
        let codes = ["PHONE one", "PHONE two", "LAPTOP one"].map(code);
        assert!(codes.iter().all(
            |code| code.len() == 19 && [4, 9, 14].iter().all(|at| code.as_bytes()[*at] == b' ')
        ));
        assert!(codes[0] != codes[1] && codes[0] != codes[2]);
        assert_eq!(codes[0], code("PHONE one"));
    }

    /// It could be the thief's device that says so.
    #[test]
    fn what_another_device_says_of_removed_ones_has_its_limits() {
        let some = |all: &[(&str, u64)]| -> Removed {
            all.iter().map(|(id, at)| ((*id).into(), *at)).collect()
        };
        let known = some(&[("TABLET", 1000), ("OLD", 3000)]);
        let said = some(&[("TABLET", u64::MAX), ("OLD", 2000), ("NEW", 1500)]);
        let news = believed(said.clone(), &known, None, 5000);
        assert_eq!(news, some(&[("TABLET", 5000), ("NEW", 1500)]));
        // The user said later that the tablet is theirs. The same word doesn't take that back.
        let known = some(&[("TABLET", 6000), ("OLD", 3000), ("NEW", 1500)]);
        assert_eq!(believed(said.clone(), &known, None, 5900), some(&[]));
        let news = believed(said, &some(&[]), Some(&["OLD".into()]), 5000);
        assert_eq!(news, some(&[("OLD", 2000)]));
        let long = "A".repeat(256);
        assert!(believed(some(&[(&long, 1)]), &known, None, 5000).is_empty());
    }

    /// A thief who signs in as another device every now and then.
    #[test]
    fn the_question_doesnt_begin_anew_with_the_next_device() {
        let known = Known::look(Some(Known::default()), vec!["a".to_owned()], 1000, |_| {
            false
        });
        let known = Known::look(Some(known), vec!["b".to_owned()], 2000, |_| false);
        let known = Known::look(Some(known), vec!["c".to_owned()], 3000, |_| false);
        let added = ["a", "b", "c"].map(|one| known.added(one));
        assert_eq!(added, [Some(1000); 3]);
    }

    #[test]
    fn what_was_there_first_is_compared_with_what_the_others_know() {
        let marks = |all: &[&str]| all.iter().map(ToString::to_string).collect::<Marks>();
        let first = marks(&["phone", "tablet", "thief"]);
        let mut known = Known::look(None, first.iter().cloned().collect(), 1000, |_| false);
        let mut left = first;
        known.compare(
            &mut left,
            "phone",
            &marks(&["phone", "tablet", "this"]),
            2000,
        );
        let added = ["phone", "tablet", "thief"].map(|one| known.added(one));
        assert_eq!(added, [None, None, Some(2000)]);
        // The user knows it, and nobody asks again.
        known.0.insert("thief".to_owned(), None);
        known.compare(
            &mut left,
            "phone",
            &marks(&["phone", "tablet", "this"]),
            3000,
        );
        assert!(known.is_clear("thief"));
    }

    #[test]
    fn a_device_is_news_until_the_user_knows_it() {
        let names = |all: &[&str]| all.iter().map(ToString::to_string).collect::<Vec<_>>();
        let known = Known::look(None, names(&["phone"]), 1000, |_| false);
        assert_eq!(known.added("phone"), None);
        let known = Known::look(Some(known), names(&["phone", "thief"]), 2000, |_| false);
        assert_eq!(
            (known.added("phone"), known.added("thief")),
            (None, Some(2000))
        );
        // It stays, also when the server hides the device for a while.
        let known = Known::look(Some(known), names(&["phone"]), 3000, |_| false);
        let mut known = Known::look(Some(known), names(&["phone", "thief"]), 4000, |_| false);
        assert_eq!(known.added("thief"), Some(2000));
        // A clock that was set back doesn't put the question off for years.
        known = Known::look(Some(known), names(&["thief"]), 500, |_| false);
        assert_eq!(known.added("thief"), Some(500));
        known.0.insert("thief".to_owned(), None);
        let known = Known::look(Some(known), names(&["phone", "thief"]), 5000, |_| false);
        assert_eq!(known.added("thief"), None);
        // Signed out, and back again.
        let mut known = Known::look(Some(known), names(&["phone", "new"]), 6000, |_| false);
        known.gone(&names(&["thief", "new"]));
        let known = Known::look(Some(known), names(&["phone", "thief", "new"]), 7000, |_| {
            false
        });
        let added = ["phone", "thief", "new"].map(|one| known.added(one));
        // The question about "new" is still open, and the other one came after it.
        assert_eq!(added, [None, Some(6000), Some(6000)]);
        assert_eq!(Known::look(None, Vec::new(), 1, |_| false).0.len(), 0);
        assert_eq!(
            Known::look(Some(Known::default()), names(&["new"]), 7, |_| false).added("new"),
            Some(7)
        );
    }

    /// One that was removed in March makes nobody believe that the tablet of today has been there since.
    #[test]
    fn a_removed_one_gives_no_other_its_day() {
        let names = |all: &[&str]| all.iter().map(|one| (*one).to_owned()).collect::<Vec<_>>();
        let known = Known::look(None, names(&["phone"]), 1000, |_| false);
        let known = Known::look(Some(known), names(&["phone", "lost"]), 2000, |_| false);
        let is_out = |mark: &str| mark == "lost";
        let known = Known::look(Some(known), names(&["phone", "tablet"]), 9000, is_out);
        assert_eq!(known.0["tablet"], Some(9000));
        assert_eq!(known.0["lost"], Some(2000));
        // Two that came one after the other still share one question.
        let known = Known::look(
            Some(known),
            names(&["phone", "tablet", "third"]),
            9500,
            is_out,
        );
        assert_eq!(known.0["third"], Some(9000));
    }

    mod order {
        use super::super::{Known, Marks, OwnedDeviceId, Removed, believed};
        use crate::dice::Dice;

        const CASES: usize = 3_000;

        /// As in `are_out` and `shut_out`: the last word about each counts.
        #[test]
        fn when_one_was_removed_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0041);
            let names = ["PHONE", "TABLET", "LOST"];
            for case in 0..CASES {
                let some = 2 + dice.roll(4);
                let all: Vec<Removed> = (0..some)
                    .map(|_| {
                        let out = (0..1 + dice.roll(3)).map(|_| {
                            let id = OwnedDeviceId::from(dice.one_of(&names));
                            (id, 1 + dice.roll(6))
                        });
                        out.collect()
                    })
                    .collect();
                let mut hears = || {
                    let mut known = Removed::new();
                    for said in dice.shuffled(&all) {
                        let news = believed(said, &known, None, 1_000);
                        known.extend(news);
                    }
                    known
                };
                assert_eq!(hears(), hears(), "{case}: {all:?}");
            }
        }

        #[derive(Clone, Debug)]
        enum Step {
            /// Another device knows these.
            Knows(&'static str, Marks),
            /// This one was removed once more.
            Asks(&'static str),
        }

        /// Of those that were there first, the user is asked about the same ones, whoever says first whom it knows.
        #[test]
        fn whom_the_user_is_asked_about_hangs_on_no_order() {
            let mut dice = Dice(0x51ce_0042);
            let marks = ["PHONE one", "TABLET two", "PC three", "THIEF four"];
            for case in 0..CASES {
                let mut all = Vec::new();
                for by in marks[..3].iter().copied() {
                    let these = marks.iter().filter(|_| dice.roll(4) > 0);
                    let these: Marks = these.map(|mark| (*mark).to_owned()).collect();
                    all.push(Step::Knows(by, these));
                }
                if dice.roll(3) == 0 {
                    all.push(Step::Asks(dice.one_of(&["PHONE", "THIEF"])));
                }
                let mut hears = || {
                    let first: Marks = marks.iter().map(|mark| (*mark).to_owned()).collect();
                    let here = first.iter().cloned().collect();
                    let mut known = Known::look(None, here, 1_000, |_| false);
                    let mut left = first;
                    for step in dice.shuffled(&all) {
                        match step {
                            Step::Knows(by, these) => known.compare(&mut left, by, &these, 2_000),
                            Step::Asks(id) => known.ask_about(&[OwnedDeviceId::from(id)], 2_000),
                        }
                    }
                    (known, left)
                };
                assert_eq!(hears(), hears(), "{case}: {all:?}");
            }
        }
    }
}
