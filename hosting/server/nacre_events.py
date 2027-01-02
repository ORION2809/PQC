"""What people may leave in a chat, besides messages. Synapse loads this, see settings.py.

Synapse keeps the newest entry of each kind and name in a chat for good, and hands all of them to
every device that is new there. Everybody has to be able to say that they're in a call, so without this
one member could make a chat too large for all the others.

And whoever is an admin may set who reads and writes in a group. The app has no switch for that, so
nobody would see it, and nobody could put it right once that admin is gone. So a group has the settings
with which the app makes it, or none are taken.
"""

import base64
import contextvars
import io
import json
import math
import re
import secrets
import time

import attr
import nacl.signing
from canonicaljson import encode_canonical_json
from synapse.api.errors import InteractiveAuthIncompleteError
from synapse.api.ratelimiting import Ratelimiter
from synapse.config.ratelimiting import RatelimitSettings
from synapse.http.server import JsonResource
from synapse.module_api import DirectServeJsonResource, parse_json_object_from_request
from synapse.module_api.errors import Codes, SynapseError
from synapse.rest.client.login import LoginRestServlet
from synapse.rest.client.relations import RelationPaginationServlet, ThreadsServlet
from synapse.rest.client.room import RoomEventContextServlet, RoomEventServlet, RoomMessageListRestServlet
from synapse.spam_checker_api import RegistrationBehaviour
from synapse.types import UserID
from synapse.util.async_helpers import Linearizer

CALL = "org.matrix.msc3401.call.member"
# Everything that the app keeps in a chat. Whoever may write more than others, or is one of two, could
# think up new kinds without end.
KINDS = {
    CALL,
    "io.github.orion2809.people",
    "io.github.orion2809.goes",
    "io.github.orion2809.disappearing",
    "m.room.avatar",
    "m.room.encryption",
    "m.room.guest_access",
    "m.room.history_visibility",
    "m.room.join_rules",
    "m.room.member",
    "m.room.name",
    "m.room.power_levels",
    "m.room.topic",
}
# In bytes, with what stands around the words. Most of these go along with an invitation, also to somebody
# who never answers. Who comes and goes doesn't pass here, see nginx.conf.
LONGEST = {"m.room.topic": 8 * 1024, "m.room.avatar": 4 * 1024, "m.room.power_levels": 32 * 1024}
USUAL = 1024
# Who may do what. Synapse writes these when the app makes a chat.
LEVELS = {
    "users_default": (0,),
    "events_default": (0,),
    "state_default": (50,),
    "ban": (50,),
    "kick": (50,),
    "redact": (50,),
    "invite": (0, 50),
    "historical": (100,),
}
EVENTS = {
    CALL: (0,),
    "io.github.orion2809.people": (0,),
    "io.github.orion2809.disappearing": (0, 50),
    "m.room.avatar": (50,),
    "m.room.canonical_alias": (50,),
    "m.room.encryption": (100,),
    "m.room.guest_access": (100,),
    "m.room.history_visibility": (100,),
    "m.room.join_rules": (100,),
    "m.room.name": (50,),
    "m.room.power_levels": (100,),
    "m.room.server_acl": (100,),
    "m.room.tombstone": (100, 150),
    "m.room.topic": (50,),
}
# Folded, see `may_be_called`.
OFFICIAL = {"support", "admin", "administrator", "moderator", "system", "server", "security", "help", "postmaster", "abuse"}
# In bytes. The app needs less than a quarter of it.
LONGEST_CALL = 4 * 1024
# Each device has one that it uses again. The app keeps no more of one person either.
MOST_CALLS = 100
# Of the goodbyes that Synapse sends when a phone has lost its line. The app needs one for each call.
MOST_GOODBYES = 10
# In an hour, into one chat, by somebody who is no admin there.
MOST_INVITED = 30
# Of what isn't encrypted the app only sends deletions, with a signature. They stay when nobody may write any more.
LONGEST_OPEN = 4 * 1024


def size(content):
    return len(json.dumps(dict(content), default=dict, ensure_ascii=False).encode(errors="replace"))


def is_level(level, allowed):
    # In Python, True is 1 as well.
    return type(level) is int and level in allowed


def odd_ones(levels):
    """In what this chat isn't like one from the app, where everybody may do the same: there are admins, and there are
    others."""
    odd = set()
    for what, level in levels.items():
        if what == "users":
            odd |= {(what, user, str(one)) for user, one in level.items() if not is_level(one, (0, 100))}
        elif what == "events":
            odd |= {(what, kind, str(one)) for kind, one in level.items() if not is_level(one, EVENTS.get(kind, ()))}
        elif what != "notifications" and not is_level(level, LEVELS.get(what, ())):
            odd.add((what, "", str(level)))
    return odd


def missing(levels):
    """Without a level of their own only admins could say that they're in a call, or whom they let in."""
    return {("events", kind, "") for kind in (CALL, "io.github.orion2809.people") if kind not in levels.get("events", {})}


def is_as_the_app_sets_it(kind, content):
    if size(content) > LONGEST.get(kind, USUAL):
        return False
    if kind == "m.room.power_levels":
        return not odd_ones(content) and not missing(content)
    if kind == "m.room.join_rules":
        # Otherwise whoever was taken out comes back by themselves.
        return content.get("join_rule") == "invite"
    if kind == "m.room.history_visibility":
        # Otherwise they go on reading who writes and who is in a call. With "shared" Synapse shows that to whoever was
        # taken out, too, if they ask for what comes after they left.
        return content.get("history_visibility") in ("invited", "joined")
    if kind == "m.room.guest_access":
        return content.get("guest_access") == "forbidden"
    if kind == "m.room.encryption":
        # Without it, whoever is new could write nothing.
        return content.get("algorithm") == "m.megolm.v1.aes-sha2"
    return True


# What a device may send while nobody has approved it. Whoever has only the password gets that far.
BEFORE_APPROVAL = re.compile(
    r"/_matrix/client/[^/]+/(login|register|refresh|logout|sync|org\.matrix\.simplified_msc3575/sync"
    r"|keys/query)/?"
)
ABOUT_ITSELF = re.compile(r"/_matrix/client/[^/]+/(delete_devices|keys/(?:claim|(?:|device_signing/|signatures/)upload)|sendToDevice)(/.*)?")
# And so much of that in an hour: for each device, and beyond that for all of them together. What waits from one person
# is thrown away when it gets too much, see nacre-guard, and so would be what the owner sent. The share of its own is
# for the owner's new phone, while somebody else uses up the rest.
MOST = {"keys": (2_000_000, 20_000_000), "words": (100_000, 1_000_000)}
# So many devices get a share of their own in an hour, and the next ones at least this.
SHARES, LITTLE, LEAST = 20, {"keys": 500_000, "words": 20_000}, {"keys": 100_000, "words": 10_000}
# What nacre-guard counts for each of them beside what stands in it.
PER_KEY, PER_WORD = 200, 500
IDENTITY = re.compile(r"/_matrix/client/[^/]+/keys/device_signing/upload/?")
# Each time somebody takes one of a device's keys the app brings new ones once it's online, and only then. Whoever takes
# them all sees that, of anybody whose address they know, and new chats begin with the one key that is used again.
CLAIM = re.compile(r"/_matrix/client/[^/]+/keys/claim/?")
# The app takes one for each device, and a second one only when something went wrong. In an hour.
MOST_CLAIMS, MOST_CLAIMED = 20, 10_000
# That many different ones that nobody approved may take one key of the same device each, beside the twenty for all.
MOST_FIRST_CLAIMS = 60
# Somebody starts over. In a day, with the password. All of them stay, and are looked through for a device from before.
LONGEST_IDENTITY, MOST_IDENTITIES, IDENTITIES_LOOKED_AT = 16 * 1024, 20, 500
# What a device says of itself goes to everybody who shares a chat with its owner, each time it changes, and they can't
# write there before they have it. With its certificate that's 22 KB, and a key for one chat is 7.
UPLOAD = re.compile(r"/_matrix/client/[^/]+/keys/upload(/.*)?")
LONGEST_DEVICE, LONGEST_KEY, MOST_DEVICES = 64 * 1024, 16 * 1024, 100
# All devices of one person together, and how often in an hour they may say something else of themselves: one of them, and
# all that are approved. Everybody in their chats gets all of it each time.
LONGEST_DEVICES, MOST_CHANGES = 2_500_000, (6, 40)
# How much anybody may send to one other person's devices in an hour: a key for one chat is 7 KB. First without a look
# whether they share a chat, and with one. It comes before everything else there, and nobody can block it.
TO_ONE, TO_ONE_IN_A_CHAT, MOST_TO = 2_000_000, 20_000_000, 5_000
SEND = re.compile(r"/_matrix/client/[^/]+/sendToDevice/([^/]*)(/.*)?")
# The app has nothing that reports, and Synapse keeps whatever anybody writes there, of any length.
REPORT = re.compile(r"/_matrix/client/[^/]+/(rooms|users)/[^/]+/report(/.*)?")
# The password is asked for once more there.
WITH_PASSWORD = re.compile(r"/_matrix/client/[^/]+/(account/password|delete_devices)/?")
# Nothing else the app says "forbidden" to means that it can be tried again later.
NOT_APPROVED, OTHER_DEVICE, TOO_OLD = "M_NACRE_NOT_APPROVED", "M_NACRE_OTHER_DEVICE", "M_NACRE_PROOF_TOO_OLD"
# One without a name, for example, would be asked for nothing here.
DEVICE = re.compile(r"[A-Za-z0-9._~+/=-]{1,255}")
SIGNATURES = "e2e_cross_signing_signatures"
SIGN_INS = "io.github.orion2809.sign_ins"
MOST_SIGN_INS = 20
# So long ago an app may have signed that it's the device. In seconds.
PROOF_LASTS = 15 * 60


def is_signed_by(key, words, signature):
    try:
        nacl.signing.VerifyKey(unpadded(key)).verify(words, unpadded(signature))
    except Exception:
        return False
    return True


def unpadded(text):
    return base64.b64decode(text + "=" * (-len(text) % 4), validate=True)


class Devices(DirectServeJsonResource):
    """Whether somebody still has a device. To an app whose sign-in somebody else used up, a second copy of the same folder
    for example, Synapse says the same as to one that was removed, and that one would delete its chats."""

    def __init__(self, api):
        super().__init__()
        self.api = api

    async def _async_render_POST(self, request):
        asked = parse_json_object_from_request(request)
        user, device = asked.get("user"), asked.get("device")
        if type(user) is not str or type(device) is not str:
            raise SynapseError(400, "Whose, and which", Codes.BAD_JSON)
        there = device in await self.api._store.get_devices_by_user(user)
        # Also after the server was put back to a copy, when it says to everybody that their sign-in is over.
        return 200, {"there": there, "removed": not there and await was_approved(self.api, user, device)}


async def was_approved(api, user, device):
    """Synapse keeps the signature when a device is removed. Its keys aren't secret, so whoever signs in under its name
    could bring them along, and would be approved."""
    signed = {"user_id": user, "target_user_id": user, "target_device_id": device}
    return bool(await api._store.db_pool.simple_select_list(SIGNATURES, signed, ("key_id",), "nacre_was_approved"))


# From where the question comes that is being answered.
FROM = contextvars.ContextVar("nacre_from", default="")
# Sign-ins for one person from networks where they haven't been lately, all together: so many at once, and then as Synapse
# has it for each. Synapse remembers the networks for a week, see settings.py.
MOST_TRIES = 100
LATELY = 7 * 24 * 60 * 60 * 1000
# Whoever comes to a new network has so many of their own there on each day, also while somebody uses up the others.
OWN_TRIES = 3
MOST_NETWORKS = 50_000


class Tries:
    """Wrong passwords at a sign-in, and right ones, count for the network that they come from. All of them together count
    only against those from where this person hasn't been lately."""

    def __init__(self, api, each, name):
        self.api, self.each, self.own = api, each, {}
        whole = RatelimitSettings(name, per_second=each.rate_hz, burst_count=MOST_TRIES)
        self.all = Ratelimiter(api._store, api._hs.get_clock(), whole)

    def has_own(self, user, takes):
        """Of IPv6 a large part counts as one here, because anybody gets many networks there."""
        network, now = FROM.get(), time.monotonic()
        where = (user, ":".join(network.split(":")[:3]) if ":" in network else network)
        since, taken = self.own.get(where, (now, 0))
        if now - since > 24 * 60 * 60:
            since, taken = now, 0
        if takes:
            # The newest stand last.
            self.own.pop(where, None)
            self.own[where] = since, taken + 1
            while len(self.own) > MOST_NETWORKS:
                del self.own[next(iter(self.own))]
        return taken < OWN_TRIES

    async def is_known(self, user):
        try:
            seen = await self.api._store.get_user_ip_and_agents(UserID.from_string(user), int(time.time() * 1000) - LATELY)
        except SynapseError:
            return False
        return any((one["ip"] if isinstance(one, dict) else one.ip) == FROM.get() for one in seen)

    async def ratelimit(self, requester, key, update=True):
        await self.each.ratelimit(requester, (key, FROM.get()), update=update)
        if await self.is_known(key):
            return
        if self.has_own(key, update):
            if update:
                await self.all.can_do_action(requester, key)
        else:
            await self.all.ratelimit(requester, key, update=update)

    async def can_do_action(self, requester, key):
        if not await self.is_known(key):
            self.has_own(key, True)
            await self.all.can_do_action(requester, key)
        return await self.each.can_do_action(requester, (key, FROM.get()))


class Events:
    def __init__(self, config, api):
        self.api = api
        self.invited = {}
        # For each device by whose key it was seen approved.
        self.approved = {}
        # When each proof was from that a device signed in with last, and what those that nobody approved have sent.
        self.proofs, self.spent = {}, {}
        self.most_spent = 50_000
        # How often somebody took keys of which device.
        self.claimed = {}
        # Which ones were used before that, nobody knows.
        self.began = int(time.time())
        # What was there when somebody signed in with an app that doesn't say which device it is.
        self.nameless = {}
        self.noting = Linearizer(name="nacre_sign_ins", clock=api._hs.get_clock())
        self.guessing = Linearizer(name="nacre_guesses", clock=api._hs.get_clock())
        self.starting_over = Linearizer(name="nacre_identities", clock=api._hs.get_clock())
        # Only for tests: a device whose name begins like that may do everything.
        self.free = config.get("free")
        render = JsonResource._async_render

        async def after_a_look(resource, request):
            FROM.set(request.get_client_ip_if_available())
            starts_over = await self.look_who_asks(request)
            if not starts_over:
                return await render(resource, request)
            # Synapse stores the three keys one after the other. Of two identities at once it could be a part of each.
            async with self.starting_over.queue(starts_over):
                await self.is_whole(request, starts_over)
                return await render(resource, request)

        JsonResource._async_render = after_a_look
        api.register_spam_checker_callbacks(
            check_event_for_spam=self.is_bad,
            user_may_create_room=self.may_make,
            user_may_invite=self.may_invite,
            check_registration_for_spam=self.may_be_called,
            check_login_for_spam=self.only_one,
        )
        api.register_web_resource("/_nacre/device", Devices(api))
        # Synapse has no other place for these two. tests/server_limits.py notices when a new version does it otherwise.
        self.later = api._hs.get_delayed_events_handler()
        self.add_later, self.later.add = self.later.add, self.only_goodbyes
        self.devices = api._hs.get_device_handler()
        self.delete_devices, self.devices.delete_devices = self.devices.delete_devices, self.with_proofs
        store = api._store
        auth = api._hs.get_auth_handler()
        # Synapse counts wrong passwords for each person. Whoever has a stolen phone could keep its owner from removing it
        # with that, and whoever knows somebody's address keep them from signing in.
        auth._failed_uia_attempts_ratelimiter._get_key = lambda requester, key: (requester.user.to_string(), requester.device_id)
        self.check_password, auth.validate_user_via_ui_auth = auth.validate_user_via_ui_auth, self.count_the_wrong
        self.wrong = auth._failed_uia_attempts_ratelimiter
        auth._failed_login_attempts_ratelimiter = Tries(api, auth._failed_login_attempts_ratelimiter, "nacre_guesses")
        made = LoginRestServlet.__init__

        def also_by_network(servlet, hs):
            made(servlet, hs)
            # Whoever knows the password could use these up as well.
            servlet._account_ratelimiter = Tries(api, servlet._account_ratelimiter, "nacre_sign_ins")

        LoginRestServlet.__init__ = also_by_network
        for one in (RoomMessageListRestServlet, RoomEventServlet, RoomEventContextServlet, RelationPaginationServlet, ThreadsServlet):
            one.on_GET = self.only_who_is_in(one.on_GET)
        syncs = api._hs.get_sliding_sync_handler()
        self.room_for_sync, syncs.get_room_sync_data = syncs.get_room_sync_data, self.nothing_of_an_invitation
        self.members = api._hs.get_room_member_handler()
        self.count_invite, self.members.ratelimit_invite = self.members.ratelimit_invite, self.only_of_members
        self.comes_or_goes, self.members.update_membership = self.members.update_membership, self.shuts_nobody_out
        self.set_keys, store.set_e2e_device_keys = store.set_e2e_device_keys, self.since_the_first

    def only_who_is_in(self, answer):
        """Somebody who is only invited is shown as that, and doesn't read along. Nor does whoever said no: to Synapse they
        are like those who left, and it gives them what was written since the invitation. The other ways are shut in the
        Caddyfile."""
        store = self.api._store

        async def on_GET(servlet, request, room_id, **names):
            # Not by the request itself: that takes this only once.
            who = await servlet.auth.get_user_by_access_token(servlet.auth.get_access_token_from_request(request))
            who = who.user.to_string()
            what, _ = await store.get_local_current_membership_for_user_in_room(who, room_id)
            if what != "join" and (what not in ("leave", "ban") or not await self.was_in(who, room_id)):
                raise SynapseError(403, "Only for those who are in the chat", Codes.FORBIDDEN)
            # Synapse looks only at the chat in the address, and not whether the event is from there.
            event = names.get("event_id") or names.get("parent_id")
            event = event and await store.get_event(event, allow_none=True, allow_rejected=True)
            if event and event.room_id != room_id:
                raise SynapseError(404, "Event not found.", Codes.NOT_FOUND)
            return await answer(servlet, request, room_id, **names)

        return on_GET

    async def was_in(self, who, room_id):
        """Whether somebody who is out was in the chat until then, and not only invited."""
        which = {"user_id": who, "room_id": room_id}
        names = ("membership", "event_stream_ordering")
        all_of = await self.api._store.db_pool.simple_select_list("room_memberships", which, names, "nacre_was_in")
        for what, _ in sorted(all_of, key=lambda one: one[1] or 0, reverse=True):
            if what not in ("leave", "ban"):
                return what == "join"
        return False

    async def nothing_of_an_invitation(self, **asked):
        """The same for the app's own way to its news: whoever said no, or whose invitation was taken back, hears only that."""
        found = await self.room_for_sync(**asked)
        who = asked["sync_config"].user.to_string()
        stands = asked["room_membership_for_user_at_to_token"].membership
        if stands not in ("leave", "ban") or await self.was_in(who, asked["room_id"]):
            return found
        own = [one for one in found.timeline_events if (one.event.type, one.event.get("state_key")) == ("m.room.member", who)]
        state = [one for one in found.required_state if (one.type, one.get("state_key")) == ("m.room.member", who)]
        return attr.evolve(
            found, required_state=state, timeline_events=own, bundled_aggregations=None, sticky_events=found.sticky_events and [],
            num_live=found.num_live and min(found.num_live, len(own)),
        )

    async def only_one(self, user, device, name, where_from, provider=None):
        """Whoever signs in once more on a device is the only one there from then on. Synapse would let a copy of the app's
        folder go on beside it, which no list of devices shows.

        The password alone isn't enough for that. Every contact sees what a device is called, and whoever signed in under
        that name would end the owner's sign-in, get what is sent to it, and leave keys there that nobody can use."""
        if device is not None:
            if type(device) is not str or not DEVICE.fullmatch(device):
                return Codes.INVALID_PARAM
            refused = await self.what_is_wrong(user, device, name)
            if refused:
                at = max(int(time.time()), self.last_proof(user, device) + 1)
                return Codes.FORBIDDEN, {"error": "Only the app on that device can sign in on it again", "errcode": refused, "at": at}
            await self.api._hs.get_auth_handler().delete_access_tokens_for_devices(user, [device])
            await self.forget_proofs(user)
            self.approved.pop((user, device), None)
            if not await self.keys_of(user, device):
                await self.note_sign_in(user, device)
        else:
            # Synapse gives it a name only after this.
            before = set(await self.api._store.get_devices_by_user(user))
            self.nameless.setdefault(user, []).append(before)
            self.api.delayed_background_call(3000, self.note_nameless_sign_in, user, before, int(time.time() * 1000))
        return "NOT_SPAM"

    def last_proof(self, user, device):
        """One from days to come is from when the clock was wrong, and that device couldn't sign in until then."""
        at = self.proofs.get((user, device), 0)
        return at if at <= time.time() + PROOF_LASTS else 0

    async def note_sign_in(self, user, device):
        """The user's apps read that. Whoever signs in, looks around and signs out again stands in no list otherwise."""
        await self.change_sign_ins(user, lambda known, approved: known.__setitem__(device, int(time.time() * 1000)))

    async def note_nameless_sign_in(self, user, before, at):
        """Of two at once each takes another one: what was there when the next one began is from before that. A device that
        isn't there any more keeps a name that says so."""
        there = await self.api._store.get_devices_by_user(user)
        waiting = self.nameless[user]
        waiting[:] = [one for one in waiting if one is not before]
        later = set().union(*waiting)
        if not waiting:
            del self.nameless[user]

        def change(known, approved):
            new = sorted((one for one in there if one not in before and one not in known), key=lambda one: (one not in later, one))
            known[new[0] if new else f"?{secrets.token_hex(4)}"] = at

        await self.change_sign_ins(user, change)

    async def change_sign_ins(self, user, change):
        data = self.api.account_data_manager
        # Of two at once one would be missing otherwise.
        async with self.noting.queue(user):
            await self.change_sign_ins_now(data, user, change)

    async def change_sign_ins_now(self, data, user, change):
        noted = await data.get_global(user, SIGN_INS) or {}
        known, approved = noted.get("all", {}), noted.get("approved", [])
        known = {str(one): at for one, at in known.items() if type(at) is int}
        approved = [one for one in approved if type(one) is str]
        before = dict(known), list(approved)
        change(known, approved)
        if (known, approved) == before:
            return
        # One that was approved could read everything. Whoever knows the password can sign in as often as they like after it.
        # Each has its own: whoever knows the password can sign in as often as they like, and that takes none of those away.
        could_read = [one for one in known if one in approved]
        others = [one for one in known if one not in approved]
        newest = [one for these in (could_read, others) for one in sorted(these, key=known.get)[-MOST_SIGN_INS:]]
        await data.put_global(user, SIGN_INS, {"all": {one: known[one] for one in newest}, "approved": [one for one in approved if one in newest]})

    async def what_is_wrong(self, user, device, name):
        """The app signs that with the key of the device. There's no place of its own for it in a sign-in, and Synapse takes
        the name only for a new device, and up to a hundred characters."""
        keys = await self.keys_of(user, device)
        found = re.fullmatch(r"([0-9]{1,12}):([A-Za-z0-9+/]{86})", str(name))
        if not keys:
            if await was_approved(self.api, user, device):
                return OTHER_DEVICE
            # Somebody could read it there until the app has given the device its name.
            if found:
                self.proofs[user, device] = min(int(found[1]), int(time.time()))
            return None
        known = keys.get("keys", {}).get(f"ed25519:{device}")
        if not known or not found:
            return OTHER_DEVICE
        at, signature = found.groups()
        words = f"nacre sign-in\n{self.api.server_name}\n{user}\n{device}\n{at}"
        if not is_signed_by(known, words.encode(), signature):
            return OTHER_DEVICE
        if time.time() < self.began - 1:
            # The clock was wrong when this started.
            self.began = int(time.time()) - 1
        # Once each. After the server was put back to a copy, that's what the device is called for a moment.
        if abs(time.time() - int(at)) > PROOF_LASTS or int(at) <= (self.last_proof(user, device) or self.began):
            return TOO_OLD
        if len(self.proofs) > 50_000:
            self.proofs = {one: last for one, last in self.proofs.items() if time.time() - last < PROOF_LASTS}
        self.proofs[user, device] = int(at)
        return None

    async def keys_of(self, user, device):
        keys = await self.api._store.get_e2e_device_keys_for_cs_api([(user, device)], include_displaynames=False)
        return keys.get(user, {}).get(device)

    async def is_approved(self, user, device):
        """Whether the user's identity has signed it. Without an identity there's nobody to ask yet."""
        signing = await self.api._store.get_e2e_cross_signing_key(user, "self_signing")
        if not signing:
            return True
        by = next(iter(signing.get("keys", {})), None)
        if by and self.approved.get((user, device)) == by:
            return True
        if not await self.signature_of(user, device, signing, by):
            return False
        if len(self.approved) > 50_000:
            self.approved.clear()
        self.approved[user, device] = by
        return True

    async def signature_of(self, user, device, signing, by):
        # Synapse takes what stands beside the keys as it comes.
        keys = await self.keys_of(user, device) or {}
        signature = keys.get("signatures", {}).get(user, {}).get(by)
        words = encode_canonical_json({name: what for name, what in keys.items() if name not in ("signatures", "unsigned")})
        return signature if signature and is_signed_by(signing["keys"][by], words, signature) else None

    async def look_who_asks(self, request):
        """Somebody who knows a password gets in, and reads no message. Without this they could empty the backup, sign out
        the other devices, which then delete their chats, take people out of groups, and say what was read."""
        path = request.path.decode("ascii", "replace")
        # nginx asks so before it takes a file.
        stores = request.getHeader("X-Nacre-Stores")
        if request.method in (b"GET", b"HEAD", b"OPTIONS") and not stores or not path.startswith(("/_matrix/client/", "/_matrix/media/")):
            return
        auth = self.api._hs.get_auth()
        if BEFORE_APPROVAL.fullmatch(path) or not auth.has_access_token(request):
            return
        # Not by the request itself: that takes this only once.
        who = await auth.get_user_by_access_token(auth.get_access_token_from_request(request))
        device = who.device_id or ""
        if who.app_service_id or self.free and device.startswith(self.free):
            return
        user = who.user.to_string()
        takes_keys = CLAIM.fullmatch(path)
        if not takes_keys and path.endswith("/keys/claim"):
            # There one question takes as many as it likes. The app doesn't use it.
            raise SynapseError(404, "Not here", Codes.UNRECOGNIZED)
        if REPORT.fullmatch(path):
            raise SynapseError(404, "Not here", Codes.UNRECOGNIZED)
        if UPLOAD.fullmatch(path):
            await self.is_short(request, user, device)
        starts_over = user if IDENTITY.fullmatch(path) else None
        # Whoever has the password can start over, and then the owner's own devices are those that nobody approved.
        if WITH_PASSWORD.fullmatch(path) and device and await self.was_ever_approved(user, device):
            return
        if await self.is_approved(user, device):
            # Not before that: whoever has only the password would use up what the owner may take.
            if takes_keys:
                self.leave_some(request, user)
            if sends := SEND.fullmatch(path):
                await self.is_not_much(request, user, sends[1])
            return starts_over
        if await self.is_about_itself(path, request, user, device):
            return starts_over
        raise SynapseError(403, "Approve this device first", NOT_APPROVED)

    async def is_short(self, request, user, device):
        """Synapse takes keys of any length, with anything else beside them, for any number of devices."""
        kinds = ("device_keys", "one_time_keys", "fallback_keys", "org.matrix.msc2732.fallback_keys")
        try:
            asked = json.loads(request.content.read())
            of_device, *keys = (asked.get(kind) or {} for kind in kinds)
        except (AttributeError, ValueError):
            # Synapse says what is wrong with it.
            return
        finally:
            request.content.seek(0)
        # Synapse doesn't look at all of them, and takes the others.
        if not all(isinstance(one, dict) for one in (of_device, *keys)):
            raise SynapseError(400, "Those aren't keys", Codes.BAD_JSON)
        # As it's handed out again. Six letters can stand for one here.
        is_long = len(json.dumps(of_device)) > LONGEST_DEVICE
        is_long = is_long or any(len(name) + len(json.dumps(key)) > LONGEST_KEY for some in keys for name, key in some.items())
        if is_long:
            raise SynapseError(413, "Keys aren't that long", Codes.TOO_LARGE)
        if not of_device:
            return
        if "unsigned" in of_device:
            # Nobody has signed that, and with another word there each time it would be news each time.
            del of_device["unsigned"]
            request.content = io.BytesIO(json.dumps(asked).encode())
        known = await self.keys_of(user, device)
        if known:
            if of_device == {name: what for name, what in known.items() if name != "unsigned"}:
                return
            by_all = await self.is_approved(user, device)
            for_each, for_all = MOST_CHANGES
            if not self.fits((user, "changes", device), 1, for_each) or by_all and not self.fits((user, "changes", None), 1, for_all):
                raise SynapseError(429, "This device has changed often enough for now", Codes.LIMIT_EXCEEDED, {"retry_after_ms": 10 * 60 * 1000})
        else:
            await self.make_room(user)
        rows = await self.api._store.db_pool.simple_select_list("e2e_device_keys_json", {"user_id": user}, ("ts_added_ms", "device_id", "key_json"), "nacre_all_keys")
        others = {one: len(of) for _, one, of in sorted(rows) if one != device}
        # As in `make_room`: whoever knows only the password could keep the owner's new phone out.
        for one in list(others):
            if sum(others.values()) + len(json.dumps(of_device)) <= LONGEST_DEVICES:
                return
            if not await self.was_ever_approved(user, one):
                await self.devices.delete_devices(user, [one])
                del others[one]
        if others and sum(others.values()) + len(json.dumps(of_device)) > LONGEST_DEVICES:
            raise SynapseError(403, "This account has too many devices. Remove some of them", Codes.RESOURCE_LIMIT_EXCEEDED)

    async def since_the_first(self, user_id, device_id, time_now, device_keys):
        """Synapse notes when a device changed its keys last. Somebody could make all of theirs younger than the owner's
        new phone with that, see `make_room`."""
        of_device = {"user_id": user_id, "device_id": device_id}
        first = await self.api._store.db_pool.simple_select_one_onecol("e2e_device_keys_json", of_device, "ts_added_ms", True, "nacre_first_keys")
        return await self.set_keys(user_id, device_id, time_now if first is None else first, device_keys)

    async def make_room(self, user):
        """Whoever knows only the password could sign in until nobody else gets in. So the oldest one that nobody ever
        approved goes."""
        rows = await self.api._store.db_pool.simple_select_list("e2e_device_keys_json", {"user_id": user}, ("ts_added_ms", "device_id"), "nacre_devices")
        if len(rows) < MOST_DEVICES:
            return
        for _, device in sorted(rows):
            if not await self.was_ever_approved(user, device):
                return await self.devices.delete_devices(user, [device])
        raise SynapseError(403, "This account has too many devices. Remove some of them", Codes.RESOURCE_LIMIT_EXCEEDED)

    def leave_some(self, request, user):
        """Takes those devices out of the question from which this person has had enough keys. The app says then that
        nobody there can read it right now, as when there are none left."""
        try:
            asked = json.loads(request.content.read())
            began = time.monotonic() - 60 * 60
            mine = self.claimed.setdefault(user, {})
            for one in [one for one, times in mine.items() if times[-1] < began]:
                del mine[one]
            for whose, devices in asked["one_time_keys"].items():
                for device in list(devices) if whose != user else []:
                    times = [at for at in mine.get((whose, device), []) if at > began]
                    # A name of any length would stay in the memory for an hour.
                    is_one = len(whose) <= 255 and DEVICE.fullmatch(device)
                    if not is_one or len(times) >= MOST_CLAIMS or not times and len(mine) >= MOST_CLAIMED:
                        del devices[device]
                    else:
                        mine[whose, device] = [*times, time.monotonic()]
            request.content = io.BytesIO(json.dumps(asked).encode())
        except (AttributeError, KeyError, TypeError, ValueError):
            # Synapse says what is wrong with it.
            request.content.seek(0)

    async def is_whole(self, request, user):
        """Synapse takes a part of an identity, too. The rest would be one from before, which belongs to another: nobody new
        could write to this person, and no device of theirs could be approved. It also stores the first key before it
        notices that it can't store the next one, because that is no key or stands for something else already."""
        wrong = SynapseError(400, "An identity has three keys", Codes.BAD_JSON)
        keys = []
        try:
            asked = request.content.read()
            length, asked = len(asked), json.loads(asked)
            for one in ("master_key", "self_signing_key", "user_signing_key"):
                ((name, key),) = asked[one]["keys"].items()
                if name != f"ed25519:{key}" or len(unpadded(key)) != 32:
                    raise wrong
                keys.append(key)
        except (AttributeError, KeyError, TypeError, ValueError):
            raise wrong from None
        finally:
            request.content.seek(0)
        if length > LONGEST_IDENTITY:
            raise SynapseError(413, "An identity isn't that long", Codes.TOO_LARGE)
        if len(set(keys)) < 3:
            raise wrong
        stored = [await self.api._store.get_e2e_cross_signing_key(user, one) for one in ("master", "self_signing", "user_signing")]
        if keys == [next(iter((one or {}).get("keys", {}).values()), None) for one in stored]:
            # Once more, because the answer got lost. Synapse looks at it itself.
            return
        known = await self.api._store.db_pool.simple_select_list("devices", {"user_id": user}, ("device_id",), "nacre_names")
        if {one for (one,) in known} & set(keys):
            raise wrong
        # Without the password Synapse only asks for it.
        if asked.get("auth") and not self.fits((user, "identities"), 1, MOST_IDENTITIES, 24 * 60 * 60):
            raise SynapseError(429, "Too often today", Codes.LIMIT_EXCEEDED, {"retry_after_ms": 60 * 60 * 1000})

    async def was_ever_approved(self, user, device):
        """By which identity of the user, this one or one from before, and its signature."""
        found = (await self.keys_of(user, device) or {}).get("signatures", {}).get(user, {})
        of_user = {"user_id": user, "keytype": "self_signing"}
        # Somebody can have made any number of them since.
        if not found:
            return None
        # Newest first. Reading them keeps everybody waiting.
        pool = self.api._store.db_pool
        newest = lambda txn: pool.simple_select_list_paginate_txn(
            txn, "e2e_cross_signing_keys", "stream_id", 0, IDENTITIES_LOOKED_AT, ("keydata",), keyvalues=of_user, order_direction="DESC"
        )
        rows = await pool.runInteraction("nacre_identities", newest)
        for (signing,) in rows:
            if not any(json.dumps(by) in signing for by in found):
                continue
            signing = json.loads(signing)
            by = next(iter(signing.get("keys", {})), None)
            if by in found and (signature := await self.signature_of(user, device, signing, by)):
                return by, signature
        return None

    async def is_not_much(self, request, user, kind):
        """Nobody can keep somebody else's line full with words that no app understands. Takes those out of the question who
        have had enough: if it failed, whoever sends the key of a chat could write to nobody there any more."""
        wrong = SynapseError(400, "Those aren't messages", Codes.BAD_JSON)
        try:
            asked = json.loads(request.content.read())
            messages = asked["messages"]
            # Synapse passes over some of what it doesn't understand, and delivers the rest.
            if len(kind) > 300 or len(messages) > 300 or not all(isinstance(of, dict) for of in messages.values()):
                raise wrong
            lengths = {to: self.length_of(of, kind) for to, of in messages.items() if to != user}
        except (AttributeError, KeyError, TypeError, ValueError):
            raise wrong from None
        finally:
            request.content.seek(0)
        enough = [to for to, length in lengths.items() if not await self.takes_more(user, to, length)]
        if enough:
            for to in enough:
                del messages[to]
            request.content = io.BytesIO(json.dumps(asked).encode())

    @staticmethod
    def length_of(messages, kind):
        """With what Synapse keeps beside each of them. A star stands for all devices of somebody."""
        length, many = len(json.dumps(messages)), len(messages)
        return (length + many * (PER_WORD + len(kind))) * (20 if "*" in messages else 1)

    async def takes_more(self, user, to, length):
        # Nobody needs a count of their own before one person has sent a lot, nor can anybody make up any number of names.
        if self.fits((user, "to all"), length, TO_ONE):
            return True
        one = (user, "to", to if len(to) <= 255 else None)
        if one not in self.spent and not self.fits((user, "to whom"), 1, MOST_TO):
            one = (user, "to", None)
        if self.fits(one, length, TO_ONE):
            return True
        # Whoever is invited gets the keys too.
        share = await self.api._store._do_users_share_a_room_joined_or_invited(user, [to])
        return bool(share.get(to)) and self.fits(one, length, TO_ONE_IN_A_CHAT)

    async def is_about_itself(self, path, request, user, device):
        """It may ask the user's other devices to approve it, and look whether a password is right."""
        kind = ABOUT_ITSELF.fullmatch(path)
        if not kind or not device:
            return False
        try:
            asked = request.content.read()
            length, asked = len(asked), json.loads(asked)
            # Synapse keeps six letters for one that isn't among the first hundred or so.
            length = max(length, len(json.dumps(asked)))
            if kind[1] != "sendToDevice":
                every = [asked.get(one) or {} for one in ("one_time_keys", "fallback_keys", "org.matrix.msc2732.fallback_keys")]
                self.spend(user, device, "keys", length + PER_KEY * sum(map(len, every)))
            if kind[1].endswith("upload"):
                return True
            if kind[1] == "delete_devices":
                return not set(asked["devices"]) - {device}
            if kind[1] == "keys/claim":
                if set(asked["one_time_keys"]) - {user}:
                    return False
                # The owner's new chats would begin with the one key that is used again.
                for of in asked["one_time_keys"].values():
                    for one in list(of):
                        first = (user, "first", one, device) not in self.spent and self.fits((user, "firsts", one), 1, MOST_FIRST_CLAIMS)
                        if not DEVICE.fullmatch(one) or not first and not self.fits((user, "claims", one), 1, MOST_CLAIMS):
                            del of[one]
                        else:
                            self.fits((user, "first", one, device), 0, 0)
                asked = json.dumps(asked).encode()
                request.content = io.BytesIO(asked)
                return True
            # The kind of it stands in the address, and is kept with each of them.
            named = len(kind[2] or "")
            if set(asked["messages"]) - {user} or named > 300:
                return False
            to = asked["messages"].get(user, {})
            many = len(to)
            if "*" in to:
                many = len(await self.api._store.get_devices_by_user(user))
                length *= many
            self.spend(user, device, "words", length + many * (PER_WORD + named))
            return True
        except (AttributeError, KeyError, TypeError, ValueError):
            return False
        finally:
            request.content.seek(0)

    def spend(self, user, device, what, length):
        own, of_all = MOST[what]
        # Each sign-in would bring another share otherwise.
        mine = (user, what, device)
        has_own = time.monotonic() - self.spent.get(mine, (-math.inf, 0))[0] < 60 * 60
        # Booked only for what fits into it.
        if length > own or not has_own and not self.fits((user, what, ("shares",)), 1, SHARES):
            mine, own = (*mine, "little"), LITTLE[what]
            # Each sign-in brings one of these, and together they would be too much by and by.
            if mine not in self.spent and not self.fits((user, what, ("little",)), 1, 3 * SHARES):
                # Enough to ask another device. Nothing at all would keep the user's own new one out as well.
                mine, own = (user, what, device, "least"), LEAST[what]
        if not self.fits(mine, length, own) and not self.fits((user, what, None), length, of_all):
            wait = {"retry_after_ms": 10 * 60 * 1000}
            raise SynapseError(429, "That's enough until somebody approves this device", Codes.LIMIT_EXCEEDED, wait)

    def fits(self, who, length, most, lasts=60 * 60):
        now = time.monotonic()
        if len(self.spent) > self.most_spent:
            self.spent = {one: all for one, all in self.spent.items() if now - all[0] < (24 if "identities" in one else 1) * 60 * 60}
            # Not at each question from then on.
            self.most_spent = max(50_000, 2 * len(self.spent))
        began, before = self.spent.get(who, (now, 0))
        if now - began >= lasts:
            began, before = now, 0
        if before + length > most:
            return False
        self.spent[who] = (began, before + length)
        return True

    async def may_be_called(self, email, username, where_from, provider=None):
        """An address that sounds like the app or like whoever runs the server. The command line, which comes from nowhere, may still make one."""
        words = re.split("[^a-z0-9]+", (username or "").lower().translate(str.maketrans("015", "ois")))
        name = "".join(words)
        is_ours = any(one.startswith("nacre") for one in (name, *words))
        if where_from and (is_ours or name in OFFICIAL):
            raise SynapseError(400, "Somebody has that username already", Codes.USER_IN_USE)
        return RegistrationBehaviour.ALLOW

    async def count_the_wrong(self, requester, request, body, *args, **more):
        """Synapse means to count them, but only asks again. So whoever has a stolen phone could try passwords without an end.
        And it takes the password of anybody here, before it says that this isn't who asks."""
        said = body.get("auth")
        if isinstance(said, dict) and "type" in said:
            # Synapse prefers the forms from before to this one.
            who = said.get("identifier")
            is_plain = isinstance(who, dict) and who.get("type") == "m.id.user" and not {"user", "medium", "address"} & said.keys()
            name = who.get("user") if is_plain else None
            if type(name) is not str or self.api.get_qualified_user_id(name).lower() != requester.user.to_string().lower():
                raise SynapseError(403, "That isn't you", Codes.FORBIDDEN)
        # A hundred at once would all be in before the first one counts.
        async with self.guessing.queue((requester.user.to_string(), requester.device_id)):
            try:
                return await self.check_password(requester, request, body, *args, **more)
            except InteractiveAuthIncompleteError as again:
                if again.result.get("errcode") == Codes.FORBIDDEN:
                    await self.wrong.can_do_action(requester)
                raise

    async def only_of_members(self, requester, room, invited):
        """Synapse counts an invitation for the chat and for who is invited before it looks who invites. Anybody who knows the
        name of a chat could see to it that nobody else gets in."""
        if requester is not None and room:
            user = requester.user.to_string()
            membership, _ = await self.api._store.get_local_current_membership_for_user_in_room(user, room)
            if membership != "join":
                raise SynapseError(403, "You aren't in this chat", Codes.FORBIDDEN)
            # Synapse looks at this one last.
            await self.members._invites_per_issuer_limiter.ratelimit(requester, update=False)
            lately = [at for at in self.invited.get((user, room), []) if time.monotonic() - at < 60 * 60]
            if len(lately) >= MOST_INVITED and not await self.leads(user, room):
                raise SynapseError(403, "Too many for now", Codes.LIMIT_EXCEEDED)
            # It would count made-up ones first.
            if await self.api.check_user_exists(invited) != invited:
                await self.members._invites_per_issuer_limiter.can_do_action(requester)
                raise SynapseError(403, "Nobody here has that address", Codes.NOT_FOUND)
        await self.count_invite(requester, room, invited)

    async def shuts_nobody_out(self, requester, target, room_id, action, *args, **more):
        """The app has nothing that keeps somebody out for good, and nothing that lets them in again after that. An admin could
        do it to anybody, and nobody in the group would know why they can't be added."""
        if action == "ban":
            raise SynapseError(403, "Nobody is kept out for good here", Codes.FORBIDDEN)
        return await self.comes_or_goes(requester, target, room_id, action, *args, **more)

    async def leads(self, user, room):
        state = await self.api.get_room_state(room, [("m.room.power_levels", None), ("m.room.create", None)])
        levels, made = state.get(("m.room.power_levels", "")), state.get(("m.room.create", ""))
        # Whoever made it stands in no list.
        return bool(made and made.sender == user or levels and levels.content.get("users", {}).get(user) == 100)

    async def may_invite(self, inviter, invited, room):
        """Somebody whom no member's app names stops the chat for everybody until they're asked about. So nobody can make
        people up, and whoever is no admin can't go on with it all day."""
        if await self.api.check_user_exists(invited) != invited:
            return Codes.NOT_FOUND
        if await self.leads(inviter, room):
            return "NOT_SPAM"
        now = time.monotonic()
        recent = [at for at in self.invited.pop((inviter, room), []) if now - at < 60 * 60]
        # Whoever was last stands last, and who hasn't invited anybody for an hour goes.
        self.invited = {who: all for who, all in self.invited.items() if now - all[-1] < 60 * 60}
        if len(recent) >= MOST_INVITED:
            self.invited[(inviter, room)] = recent
            return Codes.LIMIT_EXCEEDED
        self.invited[(inviter, room)] = [*recent, now]
        return "NOT_SPAM"

    async def only_goodbyes(self, requester, *, event_type, state_key, content, **others):
        """Synapse sends these later in somebody's name, also when the device that asked for it was removed since.
        So nothing goes out like this but that this very device isn't in a call any more."""
        mine = f"_{requester.user}_{requester.device_id}_m.call"
        if event_type != CALL or state_key != mine or content:
            raise SynapseError(403, "Only a goodbye to a call can be sent later", Codes.FORBIDDEN)
        waiting = await self.api._store.get_all_delayed_events_for_user(requester.user.localpart)
        if sum(one.state_key == mine for one in waiting) >= MOST_GOODBYES:
            raise SynapseError(429, "Too many of them are waiting", Codes.LIMIT_EXCEEDED)
        return await self.add_later(requester, event_type=event_type, state_key=state_key, content=content, **others)

    async def with_proofs(self, user, devices):
        """With a proof of who somebody is they get a ticket for a call. It lasts an hour, whatever becomes of the
        device that asked for it."""
        # Synapse writes something down for each name, in each chat of this person, also for those that nobody has.
        there = await self.api._store.get_devices_by_user(user)
        devices = [device for device in there if device in set(devices)]
        if not devices:
            return
        approved = {}
        for device in devices:
            try:
                by = await self.was_ever_approved(user, device)
            except Exception:
                # Whatever somebody put beside its keys, it can be removed.
                by = None
            if by:
                approved[device] = by
        # First, or it's missing if something goes wrong after that.
        # In the tests somebody takes a device off the server by hand, as if the server had been put back to a copy.
        for device, (by, signature) in approved.items() if not self.free else ():
            # What stood beside the keys is gone with them, and `was_approved` looks here.
            if not await was_approved(self.api, user, device):
                row = {"user_id": user, "key_id": by, "target_user_id": user, "target_device_id": device, "signature": signature}
                await self.api._store.db_pool.simple_insert(SIGNATURES, row, "nacre_was_approved")
        await self.delete_devices(user, devices)
        for device in devices:
            self.approved.pop((user, device), None)
        if approved:
            # Another device of the user may never have seen it, and would say that this one could read nothing.
            await self.change_sign_ins(user, lambda known, were: were.extend(one for one in approved if one in known and one not in were))
        await self.forget_proofs(user)

    async def forget_proofs(self, user):
        await self.api._store.db_pool.simple_delete("open_id_tokens", {"user_id": user}, "nacre_proofs")

    async def may_make(self, user, room):
        """Synapse doesn't show the events of a chat that is being made to `is_bad`."""
        try:
            wrong = [
                room.get("visibility", "private") != "private",
                room.get("preset", "private_chat") not in ("private_chat", "trusted_private_chat"),
                odd_ones(room.get("power_level_content_override") or {}),
                size(room.get("creation_content") or {}) > USUAL,
                # These would stand above every admin, and no app shows them. In a chat for two it's the other one.
                "additional_creators" in (room.get("creation_content") or {}),
                room.get("preset") == "trusted_private_chat" and len(room.get("invite") or []) > 1,
                set((room.get("power_level_content_override") or {}).get("users") or {}) - {user},
                size({"name": room.get("name")}) > USUAL,
                size({"topic": room.get("topic")}) > LONGEST["m.room.topic"],
            ]
            # Synapse itself would begin it with "shared", see `is_as_the_app_sets_it`.
            wrong.append("m.room.history_visibility" not in [one["type"] for one in room.get("initial_state") or []])
            for one in room.get("initial_state") or []:
                kind = one["type"]
                # Who is an admin stands in the list above.
                wrong.append(kind == "m.room.power_levels" or kind not in KINDS or one.get("state_key", "") != "" or not is_as_the_app_sets_it(kind, one["content"]))
        except (AttributeError, KeyError, TypeError, ValueError):
            return Codes.BAD_JSON
        return Codes.FORBIDDEN if any(wrong) else "NOT_SPAM"

    async def is_bad(self, event):
        length = size(event.content)
        if event.type == "m.room.redaction" and event.redacts:
            # An admin may delete what others wrote. But who is in a call, whom somebody let in, and that a chat is
            # encrypted at all are no messages, and the app never deletes them.
            target = await self.api._store.get_event(event.redacts, allow_none=True)
            if target and target.is_state():
                return Codes.FORBIDDEN
        if not event.is_state():
            return event.type != "m.room.encrypted" and length > LONGEST_OPEN and Codes.TOO_LARGE
        if event.type not in KINDS:
            return Codes.FORBIDDEN
        if event.type == CALL and length > LONGEST_CALL:
            return Codes.TOO_LARGE
        # The words about who let whom in are as long as a group is large, and the app counts them itself.
        if event.type not in (CALL, "io.github.orion2809.people"):
            try:
                if not is_as_the_app_sets_it(event.type, event.content) and not await self.is_no_worse(event, length):
                    return Codes.FORBIDDEN
                if event.type == "m.room.power_levels" and not await self.are_all_there(event):
                    return Codes.FORBIDDEN
            except (AttributeError, TypeError, ValueError):
                return Codes.BAD_JSON
        key = event.state_key
        # Synapse itself sees to it that nobody writes under another person's address.
        if key == "" or key.startswith("@"):
            return False
        # One for each device, which is there or was in a call before.
        mine = f"_{event.sender}_"
        if event.type != CALL or not key.startswith(mine):
            return Codes.FORBIDDEN
        known = await self.api.get_room_state(event.room_id, [(CALL, None)])
        if (CALL, key) in known:
            return False
        if sum(one.sender == event.sender for one in known.values()) >= MOST_CALLS:
            return Codes.FORBIDDEN
        device = key[len(mine) :].removesuffix("_m.call")
        return False if device in await self.api._store.get_devices_by_user(event.sender) else Codes.FORBIDDEN

    async def are_all_there(self, event):
        """Whoever becomes an admin is in the chat. The app shows nobody else, so an admin who goes could leave one behind
        whom nobody sees, and who is one the moment that somebody adds them."""
        known = (await self.api.get_room_state(event.room_id, [(event.type, None)])).get((event.type, ""))
        before = known.content.get("users", {}) if known else {}
        for user, level in event.content.get("users", {}).items():
            if level and before.get(user) != level:
                what, _ = await self.api._store.get_local_current_membership_for_user_in_room(user, event.room_id)
                if what != "join":
                    return False
        return True

    async def is_no_worse(self, event, length):
        """In a chat from before, admins can still say who is one, though some other level there is odd."""
        if event.type != "m.room.power_levels" or length > LONGEST[event.type]:
            return False
        known = (await self.api.get_room_state(event.room_id, [(event.type, None)])).get((event.type, ""))
        before = known.content if known else {}
        return odd_ones(event.content) <= odd_ones(before) and missing(event.content) <= missing(before)
