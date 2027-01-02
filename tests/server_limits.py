#!/usr/bin/env python3
"""What the server gives strangers, and what it does when someone asks for too much.

Runs as root on the clean machine of .github/workflows/server.yml, and comes in the way the app does."""

import base64
import collections
import concurrent.futures
import http.client
import json
import os
import pwd
import re
import secrets
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import time
import urllib.parse
import zlib
from pathlib import Path

NAME = open("/etc/nacre/name").read().strip()
TURN = open("/etc/nacre/turn-name").read().strip()
CLIENT = "/_matrix/client/v3"
UPLOAD = "/_matrix/media/v3/upload"
TLS = ssl.create_default_context()


def from_afar(address, body):
    """As Caddy passes it on, from somebody with that address."""
    way = http.client.HTTPConnection("127.0.0.1", 8009, timeout=60)
    way.request("POST", f"{CLIENT}/register", json.dumps(body), {"Content-Type": "application/json", "X-Forwarded-For": address})
    answer = way.getresponse()
    answer.read()
    return answer.status, None


class Way(http.client.HTTPSConnection):
    def connect(self):
        self.sock = TLS.wrap_socket(socket.create_connection(("127.0.0.1", 443), 60), server_hostname=NAME)


def ask(method, path, body=None, token=None):
    way = Way(NAME)
    data = body if isinstance(body, bytes) else None if body is None else json.dumps(body)
    words = {"Content-Type": "image/png" if isinstance(body, bytes) else "application/json"}
    if token:
        words["Authorization"] = f"Bearer {token}"
    try:
        way.request(method, path, data, words)
        answer = way.getresponse()
        text = answer.read()
    except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
        return 413, {}  # It closed the door in the middle of something too big.
    try:
        return answer.status, json.loads(text)
    except ValueError:
        return answer.status, text


def often(times, what):
    with concurrent.futures.ThreadPoolExecutor(16) as pool:
        return collections.Counter(status for status, _ in pool.map(what, range(times)))


def fits(truth, words, found=""):
    print("ok  " if truth else "FAIL", words, "" if truth else found)
    if not truth:
        sys.exit(1)


def person(name, password="a long pass phrase"):
    base = {"username": f"{name}{secrets.token_hex(3)}", "password": password}
    status, answer = ask("POST", f"{CLIENT}/register", base)
    if status != 401:
        return status, answer
    code = subprocess.run(["nacre-invite"], check=True, capture_output=True, text=True).stdout.strip()
    for step in ({"type": "m.login.registration_token", "token": code}, {"type": "m.login.dummy"}):
        status, answer = ask("POST", f"{CLIENT}/register", base | {"auth": step | {"session": answer["session"]}})
    return status, answer


def picture():
    part = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    head = struct.pack(">IIBBBBB", 64, 64, 8, 0, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + part(b"IHDR", head) + part(b"IDAT", zlib.compress(bytes(65 * 64))) + part(b"IEND", b"")


# With Synapse's own Python, because this machine's has nothing that signs. Each line is a seed and the words.
SIGNS = """import base64, json, sys, nacl.signing
plain = lambda data: base64.b64encode(data).decode().rstrip("=")
key = nacl.signing.SigningKey(base64.b64decode(sys.argv[1]))
print(json.dumps([plain(bytes(key.verify_key)), plain(key.sign(sys.stdin.buffer.read()).signature)]))"""


def signed(seed, words):
    """The key that belongs to this seed, and its signature."""
    args = ["/opt/synapse/bin/python", "-c", SIGNS, base64.b64encode(seed).decode()]
    return json.loads(subprocess.run(args, input=words.encode(), check=True, capture_output=True).stdout)


def signed_by(seed, user, thing, name=None):
    plain = json.dumps(thing, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    key, signature = signed(seed, plain)
    return thing | {"signatures": {user: {f"ed25519:{name or key}": signature}}}


def of_device(seed, who):
    user, device = who["user_id"], who["device_id"]
    curve = signed(secrets.token_bytes(32), "")[0]
    keys = {f"curve25519:{device}": curve, f"ed25519:{device}": signed(seed, "")[0]}
    thing = {"user_id": user, "device_id": device, "algorithms": ["m.olm.v1.curve25519-aes-sha2"], "keys": keys}
    return signed_by(seed, user, thing, device)


def guard(**changed):
    who = pwd.getpwnam("synapse")
    words = subprocess.run(["nacre-guard"], check=True, capture_output=True, text=True, user=who.pw_uid, group=who.pw_gid, cwd="/", env=os.environ | changed)
    print("    ", words.stdout.strip() or "nothing to say")


(_, ann), (_, ben) = person("ann"), person("ben")
fits("access_token" in ann and "access_token" in ben, "two people have accounts", [ann, ben])
status, answer = person("short", "too short")
fits(answer.get("errcode") == "M_PASSWORD_TOO_SHORT", "a new password has ten characters or more", answer)
status, answer = person("na-cre.help")
fits(answer.get("errcode") == "M_USER_IN_USE", "nobody gets a username that sounds like the app", answer)

profile = f"{CLIENT}/profile/{ben['user_id']}"
fits(ask("GET", profile)[0] == 401, "a name and picture aren't for strangers")
fits(ask("GET", profile, token=ann["access_token"])[0] == 403, "nor for people with an account who have nothing to do with that person")
usual = {"events": {"org.matrix.msc3401.call.member": 0, "io.github.orion2809.people": 0, "m.room.encryption": 100}}
begins = {"initial_state": [{"type": "m.room.history_visibility", "content": {"history_visibility": "invited"}}]}
_, room = ask("POST", f"{CLIENT}/createRoom", begins | {"invite": [ben["user_id"]], "power_level_content_override": usual}, ann["access_token"])
here = f"{CLIENT}/rooms/{room['room_id'].replace('!', '%21')}"
said = ask("GET", f"{here}/state/m.room.member/{ben['user_id']}", token=ann["access_token"])
fits(said[0] == 200 and not {"displayname", "avatar_url"} & said[1].keys(), "an invitation doesn't say what they're called either", said)
_, first = ask("PUT", f"{here}/state/m.room.encryption/", {"algorithm": "m.megolm.v1.aes-sha2"}, ann["access_token"])
sealed = {"algorithm": "m.megolm.v1.aes-sha2", "ciphertext": "x", "session_id": "x"}
writes = lambda n: ask("PUT", f"{here}/send/m.room.encrypted/{n}", sealed, ann["access_token"])[1]
first = writes("asked")
for way in ("event", "context"):
    at = f"{here}/{way}/{urllib.parse.quote(first['event_id'])}"
    found = [ask("GET", at, token=one["access_token"])[0] for one in (ann, ben)]
    fits(found == [200, 403], f"nobody reads along who is only invited, by {way}", found)
_, another = ask("POST", f"{CLIENT}/createRoom", begins | {"power_level_content_override": usual}, ben["access_token"])
another = f"{CLIENT}/rooms/{another['room_id'].replace('!', '%21')}"
found = [ask("GET", f"{another}/{way}/{urllib.parse.quote(first['event_id'])}", token=ben["access_token"])[0] for way in ("event", "context")]
fits(found == [404, 404], "nor by way of another chat", found)
ask("POST", f"{here}/leave", {}, ben["access_token"])
found = [ask("GET", way, token=ben["access_token"])[0] for way in (at, f"{here}/messages?dir=b")]
fits(found == [403, 403], "nor after saying no", found)


def news(who, goes_on=False):
    """What the app's own way to its news says was written in that chat."""
    wanted = {"timeline_limit": 50, "required_state": []}
    way = "/_matrix/client/unstable/org.matrix.simplified_msc3575/sync?timeout=0" + (f"&pos={news.at}" if goes_on else "")
    said = ask("POST", way, {"conn_id": "limits", "lists": {}, "room_subscriptions": {room["room_id"]: wanted}}, who["access_token"])
    assert said[0] == 200, said
    news.at = said[1]["pos"]
    return [one["type"] for one in said[1]["rooms"].get(room["room_id"], {}).get("timeline", [])]


found = news(ben)
fits(set(found) == {"m.room.member"}, "nor by the way that the app gets its news, which only says that they're out", found)
invites = lambda: ask("POST", f"{here}/invite", {"user_id": ben["user_id"]}, ann["access_token"])
joins = lambda: ask("POST", f"{CLIENT}/join/{room['room_id'].replace('!', '%21')}", {}, ben["access_token"])
invites(), joins()
found = ask("GET", f"{here}/messages?dir=b", token=ben["access_token"])
fits(found[0] == 200 and found[1]["chunk"], "and once they're in, they do", found)
ask("POST", f"{here}/leave", {}, ben["access_token"])
found = [ask("GET", f"{here}/messages?dir=b", token=ben["access_token"])[0], "m.room.encrypted" in news(ben)]
fits(found == [200, True], "also afterwards, up to where they left", found)
invites(), writes("again"), news(ben), ask("POST", f"{here}/leave", {}, ben["access_token"])
found = [ask("GET", f"{here}/messages?dir=b", token=ben["access_token"])[0], *news(ben, goes_on=True), *news(ben)]
fits(found[0] == 403 and set(found[1:]) == {"m.room.member"}, "but not if they turn a later invitation down", found)
invites(), joins()
fits(ask("GET", profile, token=ann["access_token"])[0] == 200, "in a chat with that person they are")
_, levels = ask("GET", f"{here}/state/m.room.power_levels/", token=ann["access_token"])
sets = lambda kind, content: ask("PUT", f"{here}/state/{kind}/", content, ann["access_token"])[0]
fits(sets("m.room.power_levels", {**levels, "users": {ben["user_id"]: 100}}) == 200, "an admin makes somebody else one")
for what, content in {
    "makes a group in which only admins write": {**levels, "events_default": 100},
    "lets somebody do what admins do without being one": {**levels, "kick": 49, "users": {ben["user_id"]: 49}},
    "keeps the others from calling": {**levels, "events": {"io.github.orion2809.people": 0}},
}.items():
    fits(sets("m.room.power_levels", content) == 403, f"no admin {what}", content)
_, dee = person("dee")
fits(sets("m.room.power_levels", {**levels, "users": {dee["user_id"]: 100}}) == 403, "nor makes somebody one who isn't there")
ask("POST", f"{here}/invite", {"user_id": dee["user_id"]}, ann["access_token"])
fits(sets("m.room.power_levels", {**levels, "users": {dee["user_id"]: 100}}) == 403, "nor somebody who hasn't come yet")
ask("POST", f"{here}/kick", {"user_id": dee["user_id"]}, ann["access_token"])
found = [
    ask("POST", f"{here}/ban", {"user_id": dee["user_id"]}, ann["access_token"])[0],
    ask("PUT", f"{here}/state/m.room.member/{dee['user_id']}", {"membership": "ban"}, ann["access_token"])[0],
]
fits(found == [403, 403], "nor keeps anybody out for good", found)
for what, more in {
    "with somebody above all admins": {"creation_content": {"additional_creators": [dee["user_id"]]}},
    "with two of those": {"preset": "trusted_private_chat", "invite": [ben["user_id"], dee["user_id"]]},
    "with a list of its own of who is one": {"initial_state": [*begins["initial_state"], {"type": "m.room.power_levels", "content": {**levels, "users": {dee["user_id"]: 100}}}]},
    "with an admin who isn't there": {"power_level_content_override": {**usual, "users": {dee["user_id"]: 100}}},
}.items():
    fits(ask("POST", f"{CLIENT}/createRoom", begins | {"power_level_content_override": usual} | more, ann["access_token"])[0] == 403, f"no group begins {what}")
fits(sets("m.room.join_rules", {"join_rule": "public"}) == 403, "no admin opens a group to everybody")
fits(sets("m.room.history_visibility", {"history_visibility": "world_readable"}) == 403, "nor to be read by everybody")
fits(sets("m.room.history_visibility", {"history_visibility": "shared"}) == 403, "nor by whoever was taken out")
(_, cid), others = person("cid"), begins | {"invite": [ben["user_id"]], "power_level_content_override": usual}
_, group = ask("POST", f"{CLIENT}/createRoom", others, ann["access_token"])
there = f"{CLIENT}/rooms/{group['room_id'].replace('!', '%21')}"
ask("POST", f"{there}/join", {}, ben["access_token"])
invites = lambda who, token: ask("POST", f"{there}/invite", {"user_id": who}, token)
for name, one in {"an admin": ann, "a member": ben}.items():
    fits(invites(f"@nobody{secrets.token_hex(4)}:{NAME}", one["access_token"])[0] == 403, f"{name} invites nobody who doesn't exist")
said = [invites(cid["user_id"], ben["access_token"])[0] for _ in range(31)]
fits(said[0] == 200 and said[-1] == 403, "a member doesn't invite people all day", said)
fits(invites(cid["user_id"], ann["access_token"])[0] == 200, "an admin still does", said)
ask("POST", f"{there}/kick", {"user_id": ben["user_id"]}, ann["access_token"])
ask("PUT", f"{there}/state/m.room.member/{ben['user_id']}", {"membership": "invite", "displayname": "any words"}, ann["access_token"])
said = ask("GET", f"{there}/state/m.room.member/{ben['user_id']}", token=ann["access_token"])[1]
fits(said.get("membership") == "invite" and said.get("displayname") != "any words", "an invitation says nothing in somebody else's name", said)
_, led = ask("POST", f"{CLIENT}/createRoom", others | {"name": "Led by \u001b[31mAnn\u202e", "invite": [ben["user_id"], cid["user_id"]]}, ann["access_token"])
for one in (ben, cid):
    ask("POST", f"{CLIENT}/rooms/{led['room_id'].replace('!', '%21')}/join", {}, one["access_token"])
asked = lambda who: subprocess.run(["nacre-person", "remove", who["user_id"]], input="no", capture_output=True, text=True)
said = asked(ann)
fits("    Led by [31mAnn\n" in said.stdout and "Nothing was changed" in said.stderr, "before an admin is removed it says which groups have no other", said)
said = asked(cid)
fits("without an admin" not in said.stdout and "Nothing was changed" in said.stderr, "and nothing about groups that have one", said)
fits(sets("m.room.retention", {"max_lifetime": 86400000}) == 403, "nor makes the server delete its messages early")
fits(sets("m.room.name", {"name": "x" * 2000}) == 403, "a group has no name of 2,000 letters")
status, sent = ask("PUT", f"{here}/state/m.room.encryption/", {"algorithm": "m.megolm.v1.aes-sha2"}, ann["access_token"])
fits(status == 200, "a chat is encrypted", sent)
fits(ask("PUT", f"{here}/redact/{sent['event_id']}/1", {}, ann["access_token"])[0] == 403, "and nobody deletes that")
fits(ask("PUT", f"{here}/redact/{sent['event_id']}/2", {"reason": "x" * 5000}, ann["access_token"])[0] in (403, 413), "nor is a deletion a place for anything else")
fits({ask("POST", f"{here}/report{more}", {"reason": "x"}, ann["access_token"])[0] for more in ("", "/$x")} == {404}, "nobody reports anything here, which would be kept for good")
fits(ask("POST", f"{here}/kick", {"user_id": ben["user_id"], "reason": "x" * 9000}, ann["access_token"])[0] == 413, "nobody is taken out with 9,000 words")
fits(ask("PUT", f"{here}/kick/1", {"user_id": ben["user_id"], "reason": "x" * 9000}, ann["access_token"])[0] == 413, "in neither way")
fits(ask("POST", f"{here}/upgrade", {"new_version": "12"}, ann["access_token"])[0] == 404, "nobody ends a chat for all the others")
fits(ask("POST", f"{CLIENT}/createRoom", {}, ann["access_token"])[0] == 403, "no group begins open to those who were taken out")
odd = {"initial_state": [*begins["initial_state"], {"type": "m.room.join_rules", "content": {"join_rule": "public"}}]}
fits(ask("POST", f"{CLIENT}/createRoom", odd, ann["access_token"])[0] == 403, "nor does a group begin open to everybody")
fits(ask("GET", f"{CLIENT}/register/available?username=ann")[0] == 404, "nobody is told which names are taken")
fits(ask("POST", f"{CLIENT}/knock/{room['room_id'].replace('!', '%21')}", {}, ben["access_token"])[0] == 404, "nobody knocks at a chat")
fits(ask("POST", f"{CLIENT}/pushers/set", {}, ann["access_token"])[0] == 404, "the server calls no other computer")
fits(ask("GET", CLIENT.replace("/v3", "/api/v1") + "/joined_rooms", None, ann["access_token"])[0] == 404, "the addresses of old apps lead nowhere")

for old in ("notifications", "initialSync", "events?timeout=0", "sync"):
    fits(ask("GET", f"{CLIENT}/{old}", None, ben["access_token"])[0] == 404, f"no app asks for {old.split('?')[0]}")
fits(ask("POST", f"{CLIENT}/logout/all", {}, ann["access_token"])[0] == 404, "without the password nobody signs out all devices")

# What the server sends later goes out also when the device that asked for it has been removed by then.
def later(kind, content, delay=30_000, who=ben):
    key = "" if kind.startswith("send") else f"/_{who['user_id']}_{who['device_id']}_m.call"
    return ask("PUT", f"{here}/{kind}{key}?org.matrix.msc4140.delay={delay}", content, ben["access_token"])[0]
goodbye = "state/org.matrix.msc3401.call.member"
fits(later(goodbye, {}) == 200, "the server says goodbye to a call for a phone that has lost its line")
fits(later(goodbye, {}, 120_000) == 400, "but not hours later")
fits(later(goodbye, {"call": "x"}) == 403, "it says nothing else in anybody's name")
fits(later(goodbye, {}, who=ann | {"user_id": ben["user_id"]}) == 403, "not for another device either")
fits(later("send/m.room.encrypted/later1", {"text": "x"}) == 403, "no message goes out later")
fits(ask("PUT", f"{here}/state/m.room.member/{ben['user_id']}?org.matrix.msc4140.delay=1000", {"membership": "leave"}, ben["access_token"])[0] == 403, "and nobody leaves later")
fits(often(20, lambda _: (later(goodbye, {}), 0))[429] > 0, "one device has only a few of these")

device = f"{CLIENT}/sendToDevice/m.room.encrypted/"
text = base64.b64encode(os.urandom(12_000)).decode()
to_ben = lambda i: ask("PUT", f"{device}{i}", {"messages": {ben["user_id"]: {ben["device_id"]: {"text": f"{i}{text}"}}}}, ann["access_token"])
start = time.time()
found = often(110, to_ben)
fits(found[200] == 110 and time.time() - start > 7, "many messages to a device at once have to wait", [found, time.time() - start])
to_ann = {"messages": {ann["user_id"]: {ann["device_id"]: {"text": "hello"}}}}
fits(ask("PUT", f"{device}one", to_ann, ben["access_token"])[0] == 200, "which nobody else notices")
many = {"messages": {ben["user_id"]: {f"D{i}": {"text": "x" * 7_000} for i in range(250)}}}
fits(ask("PUT", f"{device}two", many, ben["access_token"])[0] == 200, "keys for 250 devices fit into one request")
fits(ask("PUT", f"{device}three", b" " * 5_000_000, ben["access_token"])[0] == 413, "five megabytes don't")

waiting = lambda: subprocess.run(["runuser", "-u", "synapse", "--", "psql", "-qAtX", "-d", "synapse", "-c", f"select user_id, count(*) from device_inbox where user_id in ('{ann['user_id']}', '{ben['user_id']}') and message_json like '%{ann['user_id']}\"}}' or user_id = '{ann['user_id']}' group by 1 order by 1"], check=True, capture_output=True, text=True, cwd="/").stdout.split()
before = waiting()
guard(NACRE_WAITING_MB="1")
fits(len(before) == 2 and waiting() == [f"{ann['user_id']}|1"], "what one person left waiting for others has an end", [before, waiting()])

status, file = ask("POST", UPLOAD, picture(), ann["access_token"])
fits(status == 200, "files go in", file)
small = ask("GET", f"/_matrix/client/v1/media/thumbnail/{file['content_uri'][6:]}?width=32&height=32", token=ann["access_token"])
fits(small[0] in (400, 404), "the server doesn't open pictures", small)
guard(NACRE_NO_FILES_AT="0")
status, answer = ask("POST", UPLOAD, picture(), ann["access_token"])
fits(status == 403 and answer["errcode"] == "M_RESOURCE_LIMIT_EXCEEDED", "with a disk that's nearly full they don't", answer)
fits(ask("PUT", f"{device}four", to_ann, ben["access_token"])[0] == 200, "but people can still write")
guard(NACRE_NO_FILES_AT="0", NACRE_NO_WRITING_AT="0")
fits(ask("PUT", f"{device}five", to_ann, ben["access_token"])[0] == 403, "until it's fuller still")
filters = f"{CLIENT}/user/{ben['user_id']}/filter"
fits(ask("POST", filters, {}, ben["access_token"])[0] == 403, "and nothing else takes up room then either")
fits(ask("POST", f"{CLIENT}/keys/query", {"device_keys": {}}, ben["access_token"])[0] == 200, "what keeps nothing goes on")
# An app asks for its next sign-in with nothing but the old one's other half, every few minutes. A made-up one isn't known.
renewed = lambda: ask("POST", f"{CLIENT}/refresh", {"refresh_token": "syr_made-up"})[1].get("errcode") == "M_UNKNOWN_TOKEN"
fits(renewed(), "and nobody is signed out by it")
news = lambda who: ask("POST", "/_matrix/client/unstable/org.matrix.simplified_msc3575/sync", {"lists": {}}, who["access_token"])[0] == 200
fits(news(ben), "and everyone still hears what comes")
# An app whose sign-in is over asks whether its device is still there, before it deletes its chats. It has none to show.
there = lambda who, device: ask("POST", "/_nacre/device", {"user": who["user_id"], "device": device})
fits(there(ben, ben["device_id"]) == (200, {"there": True, "removed": False}), "and an app can ask whether its device is still there", there(ben, ben["device_id"]))
subprocess.run(["systemctl", "start", "nacre-guard"], check=True)
fits(ask("POST", UPLOAD, picture(), ann["access_token"])[0] == 200, "with room on the disk everything goes on")
fits(there(ben, "NEVERSEEN1") == (200, {"there": False, "removed": False}), "a device that was removed isn't")
fits(ask("POST", "/_nacre/device", {"user": 1, "device": []})[0] == 400, "and what isn't a question gets no answer")
# There are only so many sign-ins in a while, and here are more.
def come(body):
    while (answer := ask("POST", f"{CLIENT}/login", body))[0] == 429:
        time.sleep(min(answer[1].get("retry_after_ms", 1000), 30_000) / 1000 + 0.2)
    return answer


# A copy of somebody's app would go on beside them in no list, also after they've changed the password.
login = {"type": "m.login.password", "identifier": {"type": "m.id.user", "user": ben["user_id"]}, "password": "a long pass phrase"}
anew = login | {"device_id": ben["device_id"]}
phone = secrets.token_bytes(32)
status, answer = ask("POST", f"{CLIENT}/keys/upload", {"device_keys": of_device(phone, ben)}, ben["access_token"])
fits(status == 200, "a device says which keys it has", answer)
# What Synapse doesn't look at must not take the others past it.
for odd in ({"org.matrix.msc2732.fallback_keys": [1]}, {"one_time_keys": "x"}, {"fallback_keys": [1]}):
    fits(ask("POST", f"{CLIENT}/keys/upload", {"device_keys": of_device(phone, ben) | {"more": "x" * 70_000}} | odd, ben["access_token"])[0] == 400, "nor keys that aren't any")
# Everybody who shares a chat with Ben gets them, and can't write there before they have them.
endless = of_device(phone, ben) | {"more": "x" * 70_000}
fits(ask("POST", f"{CLIENT}/keys/upload", {"device_keys": endless}, ben["access_token"])[0] == 413, "and nothing endless beside them")
fits(ask("POST", f"{CLIENT}/keys/upload", {"one_time_keys": {"odd:AAAAlong": "x" * 20_000}}, ben["access_token"])[0] == 413, "nor an endless key for one chat")
status, answer = come(anew)
fits(status == 403 and answer["errcode"] == "M_NACRE_OTHER_DEVICE", "whoever only knows the password can't sign in as somebody's phone", answer)
for odd in ("", " ", [], 5, "x" * 256):
    status, answer = come(login | {"device_id": odd})
    fits(status != 200, "nor on a device without a proper name", (odd, answer))


def with_proof(seed, at):
    at = int(at)
    words = "\n".join(["nacre sign-in", ben["user_id"].split(":", 1)[1], ben["user_id"], ben["device_id"], str(at)])
    return anew | {"initial_device_display_name": f"{at}:{signed(seed, words)[1]}"}


fits(come(with_proof(secrets.token_bytes(32), time.time()))[0] == 403, "nor with another key")
status, answer = come(with_proof(phone, time.time() - 3600))
fits(status == 403 and answer["errcode"] == "M_NACRE_PROOF_TOO_OLD" and abs(answer["at"] - time.time()) < 60, "nor with what it signed an hour ago", answer)
fits(ask("GET", f"{CLIENT}/account/whoami", token=ben["access_token"])[0] == 200, "and the phone stays signed in meanwhile")
proof = with_proof(phone, time.time())
before, (status, ben) = ben, come(proof)
fits(status == 200, "only the phone itself can", ben)
fits(come(proof)[0] == 403, "and not twice with the same proof")
fits(ask("GET", f"{CLIENT}/account/whoami", token=before["access_token"])[0] == 401, "whoever signs in again on a device is the only one there")
fits(ask("GET", f"{CLIENT}/account/whoami", token=ben["access_token"])[0] == 200, "and goes on", ben)

# Now Ben has an identity, and it approves the phone. Somebody else signs in with his password on a device of theirs.
master, signs, others = (secrets.token_bytes(32) for _ in range(3))
part = lambda seed, usage: {"user_id": ben["user_id"], "usage": [usage], "keys": {f"ed25519:{signed(seed, '')[0]}": signed(seed, "")[0]}}
identity = {
    "master_key": part(master, "master"),
    "self_signing_key": signed_by(master, ben["user_id"], part(signs, "self_signing")),
    "user_signing_key": signed_by(master, ben["user_id"], part(others, "user_signing")),
}
status, answer = ask("POST", f"{CLIENT}/keys/device_signing/upload", identity, ben["access_token"])
fits(status == 200, "somebody has an identity", answer)
half = {"master_key": part(secrets.token_bytes(32), "master")}
fits(ask("POST", f"{CLIENT}/keys/device_signing/upload", half, ben["access_token"])[0] == 400, "and nobody half of one")
identity_of = lambda who: ask("POST", f"{CLIENT}/keys/query", {"device_keys": {who["user_id"]: []}}, who["access_token"])[1]["master_keys"]
before, twice = identity_of(ben), secrets.token_bytes(32)
uia = {"auth": {"type": "m.login.password", "identifier": login["identifier"], "password": login["password"]}}
odd = {"master_key": part(twice, "master"), "self_signing_key": signed_by(twice, ben["user_id"], part(twice, "self_signing")), "user_signing_key": signed_by(twice, ben["user_id"], part(secrets.token_bytes(32), "user_signing"))}
fits(ask("POST", f"{CLIENT}/keys/device_signing/upload", odd | uia, ben["access_token"])[0] == 400 and identity_of(ben) == before, "nor one of which Synapse could store only a half")
odd["self_signing_key"] = signed_by(twice, ben["user_id"], part(signs, "self_signing"))
fits(ask("POST", f"{CLIENT}/keys/device_signing/upload", odd | uia, ben["access_token"])[0] == 400 and identity_of(ben) == before, "nor one with a key from before")
odd["master_key"] |= {"x": "x" * 20_000}
fits(ask("POST", f"{CLIENT}/keys/device_signing/upload", odd | uia, ben["access_token"])[0] == 413, "nor an endless one")
_, thief = come(login)
noted = lambda: ask("GET", f"{CLIENT}/user/{ben['user_id']}/account_data/io.github.orion2809.sign_ins", token=ben["access_token"])[1]
for _ in range(20):
    if thief["device_id"] in noted().get("all", {}):
        break
    time.sleep(0.5)
fits(thief["device_id"] in noted().get("all", {}), "a sign-in is written down for the owner, under the name that the server gave it", noted())
# The same keys as before, or it would be another device.
own = ask("POST", f"{CLIENT}/keys/query", {"device_keys": {ben["user_id"]: []}}, ben["access_token"])[1]["device_keys"][ben["user_id"]][ben["device_id"]]
plain = {name: own[name] for name in ("user_id", "device_id", "algorithms", "keys")}
approval = {ben["user_id"]: {ben["device_id"]: signed_by(signs, ben["user_id"], plain)}}
status, answer = ask("POST", f"{CLIENT}/keys/signatures/upload", approval, ben["access_token"])
fits(status == 200 and not answer["failures"], "which approves their phone", answer)
backup = {"algorithm": "io.github.orion2809.megolm_backup.v1.xchacha20-poly1305", "auth_data": {}}
fits(ask("POST", f"{CLIENT}/room_keys/version", backup, ben["access_token"])[0] == 200, "the phone may do everything")
made_up = {"devices": [f"no{i}" for i in range(3000)]}
before = int(subprocess.run(["runuser", "-u", "synapse", "--", "psql", "-qAtX", "-d", "synapse", "-c", "select count(*) from device_lists_stream"], check=True, capture_output=True, text=True, cwd="/").stdout)
fits(ask("POST", f"{CLIENT}/delete_devices", uia | made_up, ben["access_token"])[0] == 200, "devices that nobody has can be removed")
after = int(subprocess.run(["runuser", "-u", "synapse", "--", "psql", "-qAtX", "-d", "synapse", "-c", "select count(*) from device_lists_stream"], check=True, capture_output=True, text=True, cwd="/").stdout)
fits(after - before < 50, "and the server writes nothing down for them", after - before)
# Somebody who knows an address, and wants to see when that person is online.
few = {f"signed_curve25519:AAAB{i}": {"key": f"few{i}", "signatures": {ben["user_id"]: {"ed25519:x": "x"}}} for i in range(30)}
status, answer = ask("POST", f"{CLIENT}/keys/upload", {"one_time_keys": few}, ben["access_token"])
fits(status == 200, "a device brings keys that are used once", answer)
take = {"one_time_keys": {ben["user_id"]: {ben["device_id"]: "signed_curve25519"}}}
took = [ask("POST", f"{CLIENT}/keys/claim", take, ann["access_token"]) for _ in range(25)]
fits({status for status, _ in took} == {200} and sum(bool(answer["one_time_keys"]) for _, answer in took) == 20, "one person takes only twenty of them in an hour")
fits(ask("POST", f"{CLIENT}/keys/claim", take, cid["access_token"])[1]["one_time_keys"], "and the others still get theirs")
at_once = {"one_time_keys": {ben["user_id"]: {ben["device_id"]: ["signed_curve25519"] * 50}}}
fits(ask("POST", "/_matrix/client/unstable/org.matrix.msc3983/keys/claim", at_once, ann["access_token"])[0] in (403, 404), "nor many with one question")
# It can read which key has to sign, and say anything about its own.
made_up = of_device(secrets.token_bytes(32), thief)
made_up["signatures"][ben["user_id"]][f"ed25519:{signed(signs, '')[0]}"] = signed(master, "x")[1]
fits(ask("POST", f"{CLIENT}/keys/upload", {"device_keys": made_up}, thief["access_token"])[0] == 200, "a made-up approval is taken")
may = lambda method, path, body: ask(method, f"{CLIENT}/{path}", body, thief["access_token"])[0]
few = {f"signed_curve25519:AAAD{i}": {"key": f"few{i}", "signatures": {ben["user_id"]: {"ed25519:x": "x"}}} for i in range(40)}
ask("POST", f"{CLIENT}/keys/upload", {"one_time_keys": few}, ben["access_token"])
take = {"one_time_keys": {ben["user_id"]: {ben["device_id"]: "signed_curve25519"}}}
took = [ask("POST", f"{CLIENT}/keys/claim", take, thief["access_token"]) for _ in range(30)]
fits({status for status, _ in took} == {200} and sum(bool(answer["one_time_keys"]) for _, answer in took) == 21, "nobody with only the password takes all keys of the owner's phone", sum(bool(answer.get("one_time_keys")) for _, answer in took))
fits(may("GET", "account/whoami", None) == 200 and may("POST", "keys/query", {"device_keys": {}}) == 200, "a device that nobody approved can look")
fits(may("POST", "delete_devices", uia | {"devices": []}) == 200, "and whether the password is right")
# Or somebody has the phone itself. Its owner removes it, and no number of wrong passwords there keeps them from that.
_, guesses = come(login)
guessed = {"auth": uia["auth"] | {"password": "not this one"}, "devices": [guesses["device_id"]]}
found = [ask("POST", f"{CLIENT}/delete_devices", guessed, guesses["access_token"])[0] for _ in range(8)]
fits(found[0] == 401 and found[-1] == 429, "nobody tries passwords without an end there", found)
said = ask("POST", f"{CLIENT}/delete_devices", uia | {"devices": ["NOBODY"]}, ben["access_token"])
fits(said[0] == 200, "and the owner's own devices don't notice", said)
fits(may("PUT", "sendToDevice/m.dummy/1", {"messages": {ben["user_id"]: {"*": {}}}}) == 200, "and ask the others to approve it")
for method, path, body, words in [
    ("POST", "delete_devices", uia | {"devices": [ben["device_id"]]}, "but signs out no other device"),
    ("DELETE", f"devices/{ben['device_id']}", uia, "in no way"),
    ("POST", "account/password", uia | {"new_password": "another pass phrase"}, "changes no password"),
    ("POST", "account/deactivate", uia | {"erase": True}, "ends no account"),
    ("DELETE", "room_keys/version/1", {}, "deletes no backup"),
    ("DELETE", "room_keys/keys?version=1", {}, "nor what is in it"),
    ("PUT", f"user/{ben['user_id']}/account_data/m.secret_storage.default_key", {"key": "x"}, "nor the way to it"),
    ("POST", "createRoom", begins, "makes no chat"),
    ("PUT", "sendToDevice/m.dummy/2", {"messages": {ann["user_id"]: {"*": {}}}}, "and writes to nobody else"),
    ("POST", "keys/claim", {"one_time_keys": {ann["user_id"]: {ann["device_id"]: "signed_curve25519"}}}, "nor takes their keys"),
    ("POST", f"user/{ben['user_id']}/filter", {"room": {"rooms": ["x"]}}, "nor leaves anything that nobody can delete"),
]:
    fits(may(method, path, body) == 403, words, may(method, path, body))
few = {f"signed_curve25519:AAAC{i}": {"key": f"few{i}", "signatures": {ann["user_id"]: {"ed25519:x": "x"}}} for i in range(3)}
ask("POST", f"{CLIENT}/keys/upload", {"one_time_keys": few}, ann["access_token"])
take = {"one_time_keys": {ann["user_id"]: {ann["device_id"]: "signed_curve25519", "x" * 5000: "signed_curve25519"}}}
fits({may("POST", "keys/claim", take) for _ in range(25)} == {403}, "nor takes them when it goes on asking")
fits(ask("POST", f"{CLIENT}/keys/claim", take, ben["access_token"])[1]["one_time_keys"], "and uses up nothing that the owner may take")
fits(ask("POST", UPLOAD, picture(), thief["access_token"])[0] == 403, "nor sends files")
fits(may("PUT", f"sendToDevice/{'x' * 400}/1", {"messages": {ben["user_id"]: {"*": {}}}}) == 403, "nor something with an endless name")
long = "x" * 400_000
word = lambda i: may("PUT", f"sendToDevice/m.dummy/long{i}", {"messages": {ben["user_id"]: {ben["device_id"]: {"it": long[:60_000]}}}})
fits({word(i) for i in range(20)} == {200, 429}, "nor fills what waits for the others")
filled = lambda i: {"one_time_keys": {f"odd{i}x{j}:AAAA{i}x{j}": long[:10_000] for j in range(40)}}
many = lambda i: may("POST", "keys/upload", filled(i))
fits({many(i) for i in range(70)} == {200, 429}, "nor leaves keys without end")
big = {"messages": {ben["user_id"]: {ben["device_id"]: {f"it{i}": long[:50_000] for i in range(3)}}}}
fits({may("PUT", f"sendToDevice/m.dummy/big{i}", big) for i in range(25)} == {429}, "nor takes the shares of others with what doesn't fit")
# While somebody does that, with many devices, the owner signs in on a new phone.
for i in range(20):
    _, more = come(login)
    fits(ask("PUT", f"{CLIENT}/sendToDevice/m.dummy/s{i}", {"messages": {ben["user_id"]: {ben["device_id"]: {}}}}, more["access_token"])[0] == 200, "each sign-in takes a share")
    ask("POST", f"{CLIENT}/keys/upload", {"one_time_keys": {f"odd:B{i}": "x"}}, more["access_token"])
    ask("POST", f"{CLIENT}/logout", {}, more["access_token"])
_, tablet = new_phone = come(login | {"device_id": "NEWPHONE"})
of_new = lambda method, path, body: ask(method, f"{CLIENT}/{path}", body, tablet["access_token"])[0]
# The thief, or somebody with many accounts, has signed in until there's no room for more.
sql = lambda words: subprocess.run(["runuser", "-u", "synapse", "--", "psql", "-qAtX", "-d", "synapse", "-c", words], check=True, capture_output=True, text=True, cwd="/").stdout.split()
sql(f"insert into devices (user_id, device_id) select '{ben['user_id']}', 'MANY' || n from generate_series(100, 199) n")
sql(f"insert into e2e_device_keys_json (user_id, device_id, ts_added_ms, key_json) select '{ben['user_id']}', 'MANY' || n, n, '{{}}' from generate_series(100, 199) n")
fits(of_new("POST", "keys/upload", {"device_keys": of_device(secrets.token_bytes(32), tablet)} | filled("new")) == 200, "the owner's new phone still says its keys")
first = lambda: sql(f"select ts_added_ms from e2e_device_keys_json where user_id = '{ben['user_id']}' and device_id = 'NEWPHONE'")
began = first()
fits(of_new("POST", "keys/upload", {"device_keys": of_device(secrets.token_bytes(32), tablet) | {"more": 1}}) == 200 and first() == began, "and isn't younger by saying them again")
left = sql(f"select device_id from devices where user_id = '{ben['user_id']}'")
fits("MANY100" not in left and "MANY101" in left and ben["device_id"] in left, "and the oldest device that nobody approved made room for it", left)
sql(f"delete from e2e_device_keys_json where user_id = '{ben['user_id']}' and device_id like 'MANY%'")
sql(f"delete from devices where user_id = '{ben['user_id']}' and device_id like 'MANY%'")
fits(of_new("PUT", "sendToDevice/m.dummy/new", {"messages": {ben["user_id"]: {ben["device_id"]: {"it": long[:5_000]}}}}) == 200, "and asks the others to approve it")
fits(ask("POST", f"{CLIENT}/logout", {}, thief["access_token"])[0] == 200, "and can always sign out")
noted = noted()
strange = sorted((one for one in noted["all"] if one not in noted["approved"]), key=lambda one: -noted["all"][one])
fits(len(strange) > 1, "but it's written down for the owner", noted)
# Somebody with the password starts over, and the owner's devices are the ones that nobody approved.
_, carl = person("carl")
keep = ben
ben, signs_2, master_2 = carl, secrets.token_bytes(32), secrets.token_bytes(32)
whole_identity = lambda master, signs: {
    "master_key": part(master, "master"),
    "self_signing_key": signed_by(master, ben["user_id"], part(signs, "self_signing")),
    "user_signing_key": signed_by(master, ben["user_id"], part(secrets.token_bytes(32), "user_signing")),
}
by_password = {"type": "m.login.password", "identifier": {"type": "m.id.user", "user": carl["user_id"]}, "password": "a long pass phrase"}


def starts_over(who, master, signs):
    keys = of_device(secrets.token_bytes(32), who)
    plain = {name: keys[name] for name in ("user_id", "device_id", "algorithms", "keys")}
    keys["signatures"][who["user_id"]] |= signed_by(signs, who["user_id"], plain)["signatures"][who["user_id"]]
    first = ask("POST", f"{CLIENT}/keys/upload", {"device_keys": keys}, who["access_token"])[0]
    return first, ask("POST", f"{CLIENT}/keys/device_signing/upload", whole_identity(master, signs) | {"auth": by_password}, who["access_token"])[0]


fits(starts_over(carl, master, signs) == (200, 200), "Carl has an identity")
status, other = come(by_password)
result = starts_over(other, master_2, signs_2)
fits(result == (200, 200), "somebody who knows the password makes another", result)
fits(ask("POST", f"{CLIENT}/room_keys/version", backup, carl["access_token"])[0] == 403, "then the server wants the phone approved again")
fits(ask("POST", f"{CLIENT}/delete_devices", {"auth": by_password, "devices": [other["device_id"]]}, carl["access_token"])[0] == 200, "but the phone can still sign that one out")
ben = keep
# A device that was approved and removed: its keys and the signature on them aren't secret.
spare = login | {"device_id": "SPARE"}
status, tablet = come(spare)
fits(status == 200, "Ben has a tablet", tablet)
whole = of_device(secrets.token_bytes(32), tablet)
fits(ask("POST", f"{CLIENT}/keys/upload", {"device_keys": whole}, tablet["access_token"])[0] == 200, "with its keys")
plain = {name: whole[name] for name in ("user_id", "device_id", "algorithms", "keys")}
approval = {ben["user_id"]: {"SPARE": signed_by(signs, ben["user_id"], plain)}}
fits(not ask("POST", f"{CLIENT}/keys/signatures/upload", approval, ben["access_token"])[1]["failures"], "which the phone approves")
fits(ask("POST", f"{CLIENT}/delete_devices", uia | {"devices": ["SPARE"]}, ben["access_token"])[0] == 200, "and removes")
fits(there(ben, "SPARE") == (200, {"there": False, "removed": True}), "its app hears that, whatever became of the server")
fits(come(spare)[0] == 403, "nobody signs in under the name of a device that was removed")
noted = ask("GET", f"{CLIENT}/user/{ben['user_id']}/account_data/io.github.orion2809.sign_ins", token=ben["access_token"])[1]
fits(noted["approved"] == ["SPARE"] and strange[0] in noted["all"], "and the others hear that it was approved", noted)
# The same if the approval stood beside its keys from the start.
status, tablet = come(login | {"device_id": "SPARE2"})
whole = of_device(secrets.token_bytes(32), tablet)
plain = {name: whole[name] for name in ("user_id", "device_id", "algorithms", "keys")}
whole["signatures"][ben["user_id"]] |= signed_by(signs, ben["user_id"], plain)["signatures"][ben["user_id"]]
fits(ask("POST", f"{CLIENT}/keys/upload", {"device_keys": whole}, tablet["access_token"])[0] == 200, "another one comes with its approval")
fits(ask("POST", f"{CLIENT}/room_keys/version", backup, tablet["access_token"])[0] == 200, "which counts")
fits(ask("POST", f"{CLIENT}/delete_devices", uia | {"devices": ["SPARE2"]}, ben["access_token"])[0] == 200, "and is removed")
fits(come(login | {"device_id": "SPARE2"})[0] == 403, "its name is taken for good too")

# What no app understands comes before everything else on the other side, and nobody can block it.
to_carl = lambda i: ask("PUT", f"{CLIENT}/sendToDevice/made.up/{i}", {"messages": {carl["user_id"]: {"*": {"x": "x" * 60_000}}}}, ann["access_token"])[0]
ask("POST", f"{CLIENT}/keys/upload", {"device_keys": of_device(secrets.token_bytes(32), carl)}, carl["access_token"])
came = lambda: int(subprocess.run(["runuser", "-u", "synapse", "--", "psql", "-qAtX", "-d", "synapse", "-c", f"select count(*) from device_inbox where user_id = '{carl['user_id']}' and message_json like '%made.up%'"], check=True, capture_output=True, text=True, cwd="/").stdout)
found = {to_carl(i) for i in range(12)}
fits(found == {200} and 0 < came() < 8, "nobody fills the line of somebody with whom they have no chat", [found, came()])
beside = {"messages": {"x": 5, carl["user_id"]: {"*": {"x": "x" * 60_000}}}}
fits(ask("PUT", f"{CLIENT}/sendToDevice/made.up/beside", beside, ann["access_token"])[0] == 400, "also not beside something that is no message")
fits(to_ben("once-more")[0] == 200, "and goes on in their chats")
# What a device says of itself goes to everybody in its owner's chats each time.
her_own = secrets.token_bytes(32)
says = lambda keys: ask("POST", f"{CLIENT}/keys/upload", {"device_keys": keys | {"unsigned": {"n": secrets.token_hex(3)}}}, ann["access_token"])[0]
the_same = of_device(her_own, ann)
fits({says(the_same) for _ in range(12)} == {200}, "a device may bring its keys once more")
found = [says(of_device(her_own, ann)) for _ in range(10)]
fits(found[:4] == [200] * 4 and found[-1] == 429, "nobody has it fetched anew all day", found)
fits(ask("POST", f"{CLIENT}/keys/upload", {"one_time_keys": {}}, ann["access_token"])[0] == 200, "and the rest goes on")


# The same at the sign-in, for whoever knows an address.
def signs_in(address, password):
    way = http.client.HTTPConnection("127.0.0.1", 8009, timeout=60)
    way.request("POST", f"{CLIENT}/login", json.dumps(login | {"password": password}), {"Content-Type": "application/json", "X-Forwarded-For": address})
    answer = way.getresponse()
    token = json.loads(answer.read()).get("access_token")
    if token:
        way.request("GET", f"{CLIENT}/account/whoami", headers={"Authorization": f"Bearer {token}", "X-Forwarded-For": address})
        way.getresponse().read()
    return answer.status


found = [signs_in("198.51.100.7", "not this one") for _ in range(6)]
fits(found[0] == 403 and found[-1] == 429, "nobody guesses passwords without an end", found)
fits(signs_in("198.51.100.8", "a long pass phrase") == 200, "and the next network doesn't notice")
many = [f"198.51.101.{i}" for i in range(1, 41)]
found = collections.Counter(signs_in(one, "not this one") for one in many * 3)
time.sleep(7)
found += collections.Counter(signs_in(one, "not this one") for one in many)
fits(found[403] > 90 and found[429] > 20, "nor with many networks", found)
fits(signs_in("198.51.100.8", "a long pass phrase") == 200, "where somebody was before they still get in")
fits(signs_in("198.51.102.1", "a long pass phrase") == 200, "and on a new network too")
found = collections.Counter(signs_in(f"198.51.103.{i // 2 + 1}", "a long pass phrase") for i in range(30))
fits(found == {200: 30} and signs_in("198.51.100.8", "a long pass phrase") == 200, "nor keeps somebody who knows it them out with many sign-ins", found)
guessed = {"auth": uia["auth"] | {"identifier": {"type": "m.id.user", "user": ann["user_id"]}}, "devices": ["NOBODY"]}
said = ask("POST", f"{CLIENT}/delete_devices", guessed, ben["access_token"])
fits(said[0] == 403, "and nobody tries somebody else's password there", said)
guessed["auth"] |= {"identifier": uia["auth"]["identifier"], "user": ann["user_id"]}
said = ask("POST", f"{CLIENT}/delete_devices", guessed, ben["access_token"])
fits(said == (403, {"errcode": "M_FORBIDDEN", "error": "That isn't you"}), "in no form", said)
# Who isn't in a chat invites nobody there, and uses up nothing with it.


def invites_from(token, who):
    way = http.client.HTTPConnection("127.0.0.1", 8008, timeout=60)
    way.request("POST", f"{here}/invite", json.dumps({"user_id": who}), {"Content-Type": "application/json", "Authorization": f"Bearer {token}"})
    answer = way.getresponse()
    answer.read()
    return answer.status


found = {invites_from(cid["access_token"], carl["user_id"]) for _ in range(230)}
fits(found == {403}, "nobody invites into somebody else's chat", found)
fits(invites_from(ann["access_token"], carl["user_id"]) == 200, "and those who are in it can go on")
# Nobody takes all places for files.
stalled = []
for i in range(60):
    one = socket.create_connection(("127.0.0.1", 8009), 10)
    one.sendall(f"POST {UPLOAD} HTTP/1.1\r\nHost: {NAME}\r\nX-Forwarded-For: 198.18.{i}.1\r\nAuthorization: Bearer syt_eA_x\r\nContent-Type: image/png\r\nContent-Length: 90000\r\n\r\nx".encode())
    stalled.append(one)
said = stalled[0].recv(4096)
fits(b" 401 " in said and b"M_UNKNOWN_TOKEN" in said, "whoever has no sign-in hears so before the file is there", said)
one = socket.create_connection(("127.0.0.1", 8009), 10)
one.sendall(f"POST {UPLOAD} HTTP/1.1\r\nHost: {NAME}\r\nX-Forwarded-For: 198.18.98.1\r\nAuthorization: Bearer {guesses['access_token']}\r\nContent-Type: image/png\r\nContent-Length: 90000\r\n\r\nx".encode())
stalled.append(one)
said = one.recv(4096)
fits(b" 403 " in said and b"M_NACRE_NOT_APPROVED" in said, "nor does a device that nobody approved send one", said)
for i in range(8):
    one = socket.create_connection(("127.0.0.1", 8009), 10)
    one.sendall(f"POST {UPLOAD} HTTP/1.1\r\nHost: {NAME}\r\nX-Forwarded-For: 198.18.99.1\r\nAuthorization: Bearer {ben['access_token']}\r\nContent-Type: image/png\r\nContent-Length: 90000\r\n\r\nx".encode())
    stalled.append(one)
time.sleep(2)
fits(ask("POST", UPLOAD, picture(), ben["access_token"])[0] == 429, "one person has a few under way at once")
fits(ask("POST", UPLOAD, picture(), ann["access_token"])[0] == 200, "and the others still send theirs")
for one in stalled:
    one.close()
# Nor all that nginx has, with questions for news that never end.
stalled = []
for i in range(620):
    one = socket.create_connection(("127.0.0.1", 8009), 10)
    one.sendall(f"POST /_matrix/client/v4/sync HTTP/1.1\r\nHost: {NAME}\r\nX-Forwarded-For: 198.18.97.1\r\nAuthorization: Bearer syt_bm{i}_x\r\nContent-Type: application/json\r\nContent-Length: 90000\r\n\r\n{{".encode())
    stalled.append(one)
fits(b" 429 " in stalled[-1].recv(4096), "one visitor has only so many questions open")
fits(ask("GET", f"{CLIENT}/account/whoami", None, ann["access_token"])[0] == 200, "and the others get their answers")
for one in stalled:
    one.close()


# Files have an end for each person already.
setting = lambda i, who, more="", token=True: ask("PUT", f"{CLIENT}/user/{who['user_id']}/account_data/io.github.orion2809.checked.{i}{more}", {"it": base64.b64encode(os.urandom(1_500_000)).decode()}, who["access_token"] if token else None)
fits(all(setting(i, ann)[0] == 200 for i in range(6)), "someone stores a lot that isn't a file")
guard(NACRE_STORED_MB="8")
status, answer = setting(7, ann)
fits(status == 403 and answer["errcode"] == "M_RESOURCE_LIMIT_EXCEEDED", "that has an end for each person too", answer)
fits(setting(8, ann, f"?access_token={ann['access_token']}", token=False)[0] == 401, "also with the sign-in in another place")
turn = lambda dots, rest: ask("PUT", f"{CLIENT}/user/{ann['user_id']}/account_data/x{rest.replace('/', dots)}", {"it": 1}, ann["access_token"])[0]
fits({turn("%2F", "/../../../../rooms/r/redact/z"), turn("%2f", "/%2e%2E/../../../rooms/r/redact/z"), turn("/", "/../../../../rooms/r/redact/z"), turn("%2F", "/../../../../../v4/sync")} == {404}, "an address that leads somewhere else leads nowhere")
fits(turn("%2F", "/rooms/r/redact/z") == 403, "nor does another way to write one help")
fits(ask("GET", f"{CLIENT}/account/whoami", token=ann["access_token"])[0] == 200, "who is there can still read")
fits(setting(1, ben)[0] == 200, "and nobody else notices")
fits(news(ann) and renewed(), "who is there also hears what comes, and stays signed in")
rows = lambda table: int(subprocess.run(["runuser", "-u", "synapse", "--", "psql", "-qAtX", "-d", "synapse", "-c", f"select count(*) from {table}"], check=True, capture_output=True, text=True, cwd="/").stdout)
asking = lambda size: ask("POST", f"{CLIENT}/delete_devices", {"devices": ["x" * size]}, ann["access_token"])[0]
fits(asking(100) == 401 and asking(70_000) == 413, "what the server keeps until it has the password is short")
subprocess.run(["runuser", "-u", "synapse", "--", "psql", "-qAtX", "-d", "synapse", "-c", "update ui_auth_sessions set creation_time = creation_time - 600000"], check=True, cwd="/")
fits(asking(100) == 401 and rows("ui_auth_sessions") > 1, "it keeps some of them")
guard(NACRE_STORED_MB="8", NACRE_ASKED_MB="0")
fits(rows("ui_auth_sessions") == 1, "but not for long when they are many")
listen = lambda who, size, one="one": ask("POST", "/_matrix/client/unstable/org.matrix.simplified_msc3575/sync", {"conn_id": one, "lists": {"all": {"ranges": [[0, 9]], "timeline_limit": 1, "required_state": [["m.room.name", "x" * size]]}}}, who["access_token"])[0]
fits(listen(ann, 300_000) == 413 and listen(ann, 100_000) == 200 and listen(ben, 100) == 200, "nor does an app ask for any amount of news")
asks = f"sliding_sync_connections where user_id = '{ann['user_id']}'"
for i in range(25):
    listen(ann, 100, f"c{i}")
before = rows(asks)
guard(NACRE_STORED_MB="8", NACRE_NEWS_MB="0")
fits(before > 25 and rows(asks) == 20 and news(ann), "and the oldest start over when there are many", before)
place = ""
for i in range(16):
    lists = {"all": {"ranges": [[0, 9]], "timeline_limit": 1, "required_state": [["m.room.name", secrets.token_urlsafe(90_000)]]}}
    place = "?pos=" + ask("POST", f"/_matrix/client/unstable/org.matrix.simplified_msc3575/sync{place}", {"conn_id": "c24", "lists": lists}, ann["access_token"])[1]["pos"]
guard(NACRE_STORED_MB="8", NACRE_NEWS_MB="0")
fits(rows(asks + " and conn_id = 'c24'") == 0 and news(ann), "and one that asked for a lot")
guard(NACRE_STORED_MB="900")
sql = lambda words: subprocess.run(["runuser", "-u", "synapse", "--", "psql", "-qAtX", "-d", "synapse", "-c", words], check=True, cwd="/")
_, own = ask("POST", f"{CLIENT}/createRoom", begins, ben["access_token"])
for table, columns, row in (
    ("state_groups_state", "state_group, room_id, type, state_key, event_id", f"-1, '{own['room_id']}', 'x', n, 'made up'"),
    ("device_lists_changes_in_room", "user_id, device_id, room_id, stream_id, converted_to_destinations, instance_name", f"'{ben['user_id']}', 'D', n, -n, true, 'x'"),
):
    fits(setting(1, ben)[0] == 200, "someone else is below it")
    sql(f"insert into {table} ({columns}) select {row} from generate_series(1, 100000) n")
    guard(NACRE_STORED_MB="8")
    if "group" in table:
        fits(setting(1, ben)[0] == 200, "in a chat like any other a long list is nobody's fault")
        guard(NACRE_STORED_MB="8", NACRE_LIST_ENTRIES="3")
    fits(setting(1, ben)[0] == 403, "what the server writes down because of someone counts for them, too")
    sql(f"delete from {table} where {'state_group = -1' if 'group' in table else 'stream_id < 0'}")
    guard(NACRE_STORED_MB="8")
guard(NACRE_STORED_MB="900")
fits(setting(9, ann)[0] == 200, "below it everything goes on")


def ticket(who, proof=None):
    if not proof:
        status, answer = ask("POST", f"{CLIENT}/user/{who['user_id']}/openid/request_token", {}, who["access_token"])
        if status != 200:
            return status, answer
        proof = answer["access_token"]
    return ask("POST", "/_nacre/call/ticket", {"proof": {"access_token": proof, "server": NAME}, "device": who["device_id"], "call": "A" * 43})


status, answer = ticket(ben)
claims = json.loads(base64.urlsafe_b64decode(answer["token"].split(".")[1] + "=="))
fits(claims["exp"] - time.time() <= 61, "a ticket is good for a minute", claims)
found = often(40, lambda _: ticket(ann))
fits(found[200] >= 15 and found[429] >= 10, "one person gets so many tickets and no more", found)
fits(ticket(ben)[0] == 200, "which nobody else notices")
start = time.time()
found = often(125, lambda i: ask("POST", f"{CLIENT}/join/%21made-up{i}", {}, ben["access_token"]))
fits(time.time() - start > 15, "many tries to join a chat have to wait", [found, time.time() - start])
found = often(250, lambda _: ticket(ann, "made up"))
fits(found[401] >= 60 and found[429] >= 60, "nor does the server look up any number of made-up proofs", found)

found = often(120, lambda i: ask("POST", f"{CLIENT}/register", {"username": f"name{i}", "password": "a long pass phrase"}))
fits(found[429] >= 40, "asking for one name after the other comes to an end", found)
found = often(120, lambda i: from_afar(f"2001:db8:5:7:{i:x}::1", {"username": f"far{i}", "password": "a long pass phrase"}))
fits(found[429] >= 40, "also from all the addresses of one network", found)
fits(from_afar("2001:db8:5:8::1", {"username": "far", "password": "a long pass phrase"})[0] != 429, "which the next network doesn't notice")

old = ssl.create_default_context()
old.maximum_version = ssl.TLSVersion.TLSv1_2
try:
    old.wrap_socket(socket.create_connection(("127.0.0.1", 443), 20), server_hostname=TURN)
    fits(False, "calls over port 443 take TLS 1.3 only")
except (ssl.SSLError, ConnectionResetError):
    fits(True, "calls over port 443 take TLS 1.3 only")
for hello in (b"\x16\x03\x01", b""):
    silent = socket.create_connection(("127.0.0.1", 443), 20)
    silent.sendall(hello)
    start = time.time()
    fits(silent.recv(1) == b"" and time.time() - start < 10, "a visitor who says nothing is shown out")

for one in ("synapse", "livekit", "caddy", "nacre-ticket", "nginx"):
    shown = subprocess.run(["systemctl", "show", "-p", "MemoryMax,RestrictNamespaces,NoNewPrivileges", one], check=True, capture_output=True, text=True).stdout
    fits("infinity" not in shown and "RestrictNamespaces=no" not in shown, f"{one} has its own corner", shown)

    begun = subprocess.run(["systemctl", "show", "-p", "MainPID", "--value", one], check=True, capture_output=True, text=True).stdout.strip()
    fits("NoNewPrivs:\t1" in Path(f"/proc/{begun}/status").read_text(), f"{one} runs in it")

# Each can't listen where another one belongs, and nothing that it says from there gets anywhere.
for one, theirs in (("livekit", 8008), ("nacre-ticket", 8009), ("synapse", 8090), ("caddy", 8008), ("www-data", 7880)):
    first = subprocess.run(["iptables", "-S", "OUTPUT"], check=True, capture_output=True, text=True).stdout
    number = pwd.getpwnam(one).pw_uid
    rule = [line for line in first.splitlines() if f"--uid-owner {number} " in line and "REJECT" in line]
    fits(any(re.search(rf"[ ,]{theirs}[, ]", line) for line in rule), f"{one} doesn't get to speak for another service", first)
    unit = "nginx" if one == "www-data" else one
    shown = subprocess.run(["systemctl", "show", "-p", "SocketBindDeny", unit], check=True, capture_output=True, text=True).stdout
    fits(re.search(rf"\btcp:?{theirs}\b", shown), f"nor {unit} to take its place", shown)

# Nobody can go on as somebody else with a copy of the database.
with tempfile.TemporaryDirectory() as place:
    made = subprocess.run(["nacre-copy", f"{place}/copy"], capture_output=True, text=True)
    fits(made.returncode == 0, "a copy is made", made.stderr)
    inside = subprocess.run(["pg_restore", "-l", f"{place}/copy"], check=True, capture_output=True, text=True).stdout
    held = set(re.findall(r"TABLE DATA public (\S+)", inside))
    fits({"users", "events", "devices"} <= held, "with what belongs in it", held)
    fits(not {one for one in held if one.endswith("_tokens") and one != "threepid_guest_access_tokens" or one.startswith("ui_auth")}, "and without the sign-ins", held)

# Nothing of this is to be left for the tests after it.
_, proof = ask("POST", f"{CLIENT}/user/{ben['user_id']}/openid/request_token", {}, ben["access_token"])
for one in (ann, ben, new_phone[1]):
    ask("POST", f"{CLIENT}/logout", {}, one["access_token"])
found = ticket(ben, proof["access_token"])
fits(found[0] in (401, 403), "a device that was signed out gets into no call with an older proof", found)
subprocess.run(["nacre-check"], check=True)
