"""What people may leave in a chat, besides messages. Synapse loads this, see settings.py.

Synapse keeps the newest entry of each kind and name in a chat for good, and hands all of them to
every device that is new there. Everybody has to be able to say that they're in a call, so without this
one member could make a chat too large for all the others.

And whoever is an admin may set who reads and writes in a group. The app has no switch for that, so
nobody would see it, and nobody could put it right once that admin is gone. So a group has the settings
with which the app makes it, or none are taken.
"""

import base64
import json
import re
import secrets
import time

import nacl.signing
from canonicaljson import encode_canonical_json
from synapse.http.server import JsonResource
from synapse.module_api import DirectServeJsonResource, parse_json_object_from_request
from synapse.module_api.errors import Codes, SynapseError
from synapse.spam_checker_api import RegistrationBehaviour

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
# Of what isn't encrypted the app only sends deletions, with a signature.
LONGEST_OPEN = 32 * 1024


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
    r"/_matrix/client/[^/]+/(login|register|refresh|logout|sync|org\.matrix\.simplified_msc3575/sync|user/[^/]+/filter"
    r"|keys/(upload|query|device_signing/upload|signatures/upload))/?"
)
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
        return 200, {"there": device in await self.api._store.get_devices_by_user(user)}


class Events:
    def __init__(self, config, api):
        self.api = api
        self.invited = {}
        # For each device by whose key it was seen approved.
        self.approved = {}
        # Only for tests: a device whose name begins like that may do everything.
        self.free = config.get("free")
        render = JsonResource._async_render

        async def after_a_look(resource, request):
            await self.look_who_asks(request)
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

    async def only_one(self, user, device, name, where_from, provider=None):
        """Whoever signs in once more on a device is the only one there from then on. Synapse would let a copy of the app's
        folder go on beside it, which no list of devices shows.

        The password alone isn't enough for that. Every contact sees what a device is called, and whoever signed in under
        that name would end the owner's sign-in, get what is sent to it, and leave keys there that nobody can use."""
        if device:
            if not await self.proves(user, device, name):
                return Codes.FORBIDDEN, {"error": "Only the app on that device can sign in on it again", "nacre": "other_device"}
            await self.api._hs.get_auth_handler().delete_access_tokens_for_devices(user, [device])
            await self.forget_proofs(user)
            self.approved.pop((user, device), None)
            if not await self.keys_of(user, device):
                await self.note_sign_in(user, device)
        else:
            await self.note_sign_in(user, None)
        return "NOT_SPAM"

    async def note_sign_in(self, user, device):
        """The user's apps read that. Whoever signs in, looks around and signs out again stands in no list otherwise."""
        data = self.api.account_data_manager
        known = (await data.get_global(user, SIGN_INS) or {}).get("all", {})
        known = {str(one): at for one, at in known.items() if type(at) is int}
        # One without a name of its own gets one from Synapse only after this.
        known[device or f"?{secrets.token_hex(4)}"] = int(time.time() * 1000)
        newest = sorted(known, key=known.get)[-MOST_SIGN_INS:]
        await data.put_global(user, SIGN_INS, {"all": {one: known[one] for one in newest}})

    async def proves(self, user, device, name):
        """The app signs that with the key of the device. There's no place of its own for it in a sign-in, and Synapse takes
        the name only for a new device, and up to a hundred characters."""
        keys = await self.keys_of(user, device)
        if not keys:
            return not await self.was_approved(user, device)
        known = keys.get("keys", {}).get(f"ed25519:{device}")
        found = re.fullmatch(r"([0-9]{1,12}):([A-Za-z0-9+/]{86})", name or "")
        if not known or not found:
            return False
        at, signature = found.groups()
        if abs(time.time() - int(at)) > PROOF_LASTS:
            return False
        words = f"nacre sign-in\n{self.api.server_name}\n{user}\n{device}\n{at}"
        return is_signed_by(known, words.encode(), signature)

    async def was_approved(self, user, device):
        """Synapse keeps the signature when a device is removed. Its keys aren't secret, so whoever signs in under its name
        could bring them along, and would be approved."""
        signed = {"user_id": user, "target_user_id": user, "target_device_id": device}
        columns = ("key_id",)
        return bool(await self.api._store.db_pool.simple_select_list("e2e_cross_signing_signatures", signed, columns, "nacre_was_approved"))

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
        # Synapse takes what stands beside the keys as it comes.
        keys = await self.keys_of(user, device) or {}
        signature = keys.get("signatures", {}).get(user, {}).get(by)
        words = encode_canonical_json({name: what for name, what in keys.items() if name not in ("signatures", "unsigned")})
        if not signature or not is_signed_by(signing["keys"][by], words, signature):
            return False
        if len(self.approved) > 50_000:
            self.approved.clear()
        self.approved[user, device] = by
        return True

    async def look_who_asks(self, request):
        """Somebody who knows a password gets in, and reads no message. Without this they could empty the backup, sign out
        the other devices, which then delete their chats, take people out of groups, and say what was read."""
        path = request.path.decode("ascii", "replace")
        if request.method in (b"GET", b"HEAD", b"OPTIONS") or not path.startswith(("/_matrix/client/", "/_matrix/media/")):
            return
        auth = self.api._hs.get_auth()
        if BEFORE_APPROVAL.fullmatch(path) or not auth.has_access_token(request):
            return
        # Not by the request itself: that takes this only once.
        who = await auth.get_user_by_access_token(auth.get_access_token_from_request(request))
        device = who.device_id
        if who.app_service_id or not device or self.free and device.startswith(self.free):
            return
        user = who.user.to_string()
        if await self.is_approved(user, device) or await self.is_about_itself(path, request, user, device):
            return
        raise SynapseError(403, "Approve this device first", Codes.FORBIDDEN, {"nacre": "not_approved"})

    async def is_about_itself(self, path, request, user, device):
        """It may ask the user's other devices to approve it, and look whether a password is right."""
        kind = re.fullmatch(r"/_matrix/client/[^/]+/(delete_devices|keys/claim|sendToDevice)(/.*)?", path)
        if not kind:
            return False
        try:
            asked = json.loads(request.content.read())
            if kind[1] == "delete_devices":
                return not set(asked["devices"]) - {device}
            return not set(asked["one_time_keys" if kind[1] == "keys/claim" else "messages"]) - {user}
        except (KeyError, TypeError, ValueError):
            return False
        finally:
            request.content.seek(0)

    async def may_be_called(self, email, username, where_from, provider=None):
        """An address that sounds like the app or like whoever runs the server. The command line, which comes from nowhere, may still make one."""
        words = re.split("[^a-z0-9]+", (username or "").lower().translate(str.maketrans("015", "ois")))
        name = "".join(words)
        is_ours = any(one.startswith("nacre") for one in (name, *words))
        if where_from and (is_ours or name in OFFICIAL):
            raise SynapseError(400, "Somebody has that username already", Codes.USER_IN_USE)
        return RegistrationBehaviour.ALLOW

    async def may_invite(self, inviter, invited, room):
        """Somebody whom no member's app names stops the chat for everybody until they're asked about. So nobody can make
        people up, and whoever is no admin can't go on with it all day."""
        if await self.api.check_user_exists(invited) != invited:
            return Codes.NOT_FOUND
        state = await self.api.get_room_state(room, [("m.room.power_levels", None), ("m.room.create", None)])
        levels, made = state.get(("m.room.power_levels", "")), state.get(("m.room.create", ""))
        # Whoever made it stands in no list.
        if made and made.sender == inviter or levels and levels.content.get("users", {}).get(inviter) == 100:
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
        await self.delete_devices(user, devices)
        for device in devices:
            self.approved.pop((user, device), None)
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
                size({"name": room.get("name")}) > USUAL,
                size({"topic": room.get("topic")}) > LONGEST["m.room.topic"],
            ]
            # Synapse itself would begin it with "shared", see `is_as_the_app_sets_it`.
            wrong.append("m.room.history_visibility" not in [one["type"] for one in room.get("initial_state") or []])
            for one in room.get("initial_state") or []:
                kind = one["type"]
                wrong.append(kind not in KINDS or one.get("state_key", "") != "" or not is_as_the_app_sets_it(kind, one["content"]))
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

    async def is_no_worse(self, event, length):
        """In a chat from before, admins can still say who is one, though some other level there is odd."""
        if event.type != "m.room.power_levels" or length > LONGEST[event.type]:
            return False
        known = (await self.api.get_room_state(event.room_id, [(event.type, None)])).get((event.type, ""))
        before = known.content if known else {}
        return odd_ones(event.content) <= odd_ones(before) and missing(event.content) <= missing(before)
