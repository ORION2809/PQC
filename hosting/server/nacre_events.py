"""What people may leave in a chat, besides messages. Synapse loads this, see settings.py.

Synapse keeps the newest entry of each kind and name in a chat for good, and hands all of them to
every device that is new there. Everybody has to be able to say that they're in a call, so without this
one member could make a chat too large for all the others.
"""

import json

from synapse.module_api.errors import Codes

CALL = "org.matrix.msc3401.call.member"
# In bytes. The app needs less than a quarter of it.
LONGEST_CALL = 4 * 1024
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
        key = event.state_key
        # Synapse itself sees to it that nobody writes under another person's address.
        if key == "" or key.startswith("@"):
            return event.type == CALL and length > LONGEST_CALL and Codes.TOO_LARGE
        if event.type != CALL:
            return Codes.FORBIDDEN
        if length > LONGEST_CALL:
            return Codes.TOO_LARGE
        # One for each device, which is there or was in a call before.
        mine = f"_{event.sender}_"
        if not key.startswith(mine):
            return Codes.FORBIDDEN
        device = key[len(mine) :].removesuffix("_m.call")
        if device in await self.api._store.get_devices_by_user(event.sender):
            return False
        known = await self.api.get_room_state(event.room_id, [(CALL, key)])
        return False if known else Codes.FORBIDDEN
