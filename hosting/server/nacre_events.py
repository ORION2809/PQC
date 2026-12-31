"""What people may leave in a chat, besides messages. Synapse loads this, see settings.py.

Synapse keeps the newest entry of each kind and name in a chat for good, and hands all of them to
every device that is new there. Everybody has to be able to say that they're in a call, so without this
one member could make a chat too large for all the others.
"""

import json

from synapse.module_api.errors import Codes

CALL = "org.matrix.msc3401.call.member"
# Everything that the app keeps in a chat. Whoever may write more than others, or is one of two, could
# think up new kinds without end.
KINDS = {
    CALL,
    "io.github.orion2809.people",
    "io.github.orion2809.goes",
    "io.github.orion2809.disappearing",
    "m.room.avatar",
    "m.room.canonical_alias",
    "m.room.encryption",
    "m.room.guest_access",
    "m.room.history_visibility",
    "m.room.join_rules",
    "m.room.member",
    "m.room.name",
    "m.room.pinned_events",
    "m.room.power_levels",
    "m.room.retention",
    "m.room.server_acl",
    "m.room.tombstone",
    "m.room.topic",
}
# In bytes. The app needs less than a quarter of it.
LONGEST_CALL = 4 * 1024
# Each device has one that it uses again. The app keeps no more of one person either.
MOST_CALLS = 100
# Of what isn't encrypted the app only sends deletions, with a signature.
LONGEST_OPEN = 32 * 1024


class Events:
    def __init__(self, config, api):
        self.api = api
        api.register_spam_checker_callbacks(check_event_for_spam=self.is_bad)

    async def is_bad(self, event):
        length = len(json.dumps(dict(event.content), default=dict, ensure_ascii=False).encode(errors="replace"))
        if not event.is_state():
            return event.type != "m.room.encrypted" and length > LONGEST_OPEN and Codes.TOO_LARGE
        if event.type not in KINDS:
            return Codes.FORBIDDEN
        if event.type == CALL and length > LONGEST_CALL:
            return Codes.TOO_LARGE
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
