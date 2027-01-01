#!/usr/bin/env python3
"""Checks what the chat server kept after the live tests.

It reads the test server's own database and media folder, the way someone who
took over the server would, and fails when it finds
- any of the words, file contents or file names that the tests sent,
- a message in a chat that isn't encrypted,
- an encrypted device-to-device message that isn't Olm version 3,
- a one-time key or key backup without the post-quantum part,
- a one-time key without a post-quantum signature, or no device that shows a certificate,
- a kind of readable data that docs/PRIVACY.md doesn't know of.

    check_server_is_blind.py path/to/homeserver.db path/to/media_store [user name]

With `postgres` in place of the database file it asks the PostgreSQL database `synapse` on this
computer, as hosting/server/install.sh sets it up.

The user name is one that the tests made. It has to be found, or the search
itself doesn't work.
"""

import collections, json, pathlib, sqlite3, subprocess, sys, tempfile

postgres = sys.argv[1] == "postgres"
media = pathlib.Path(sys.argv[2])
if postgres:
    folder = tempfile.TemporaryDirectory()
    database = pathlib.Path(folder.name, "everything.sql")
    subprocess.run(["pg_dump", "-f", database, "synapse"], check=True)
else:
    database = pathlib.Path(sys.argv[1])
V3 = "io.github.orion2809.olm.v3.curve25519-mlkem-aes-sha2"
SIGNED = "io.github.orion2809.signed_curve25519_mlkem1024_mldsa65"
# Apps from before the post-quantum signatures look for a last-resort key under this name.
BEFORE = "io.github.orion2809.signed_curve25519_mlkem1024"
BACKUP = "io.github.orion2809.megolm_backup.v1.xchacha20-poly1305"
USER = (sys.argv[3] if len(sys.argv) > 3 else "alice").encode()
SECRETS = [b"MARKER", "MARKER".encode("utf-16-le"), b"TUFSS0VS"]  # the last one is base64
# What people write in tests/ui/e2e.mjs, and the file they send.
SECRETS += [
    b"old pier", b"needs paint", b"Ines for the key", b"Which color", b"From last summer", b"sandpaper",
    b"list.txt", b"pier.jpg", b"clip.webm", b"blue pot", b"bring gloves", b"A surprise for", b"The code is",
    b"see the lights", b"secret for", b"without a mouse", "Hej Tom\u00e1s".encode(), "\u2764\ufe0f".encode(),
]
if postgres:
    # A dump writes binary columns as hexadecimal digits.
    SECRETS += [word.hex().encode() for word in SECRETS if len(word) > 5]
problems, seen = [], collections.Counter()

def signed(key, name="io.github.orion2809.ml_dsa_65", length=4412):
    """The server knows nothing of it, so it can only be looked for. 4412 letters are 3309 bytes."""
    found = [value for one in key.get("signatures", {}).values() for kind, value in one.items() if kind.split(":")[0] == name]
    return bool(found) and all(len(value) >= length for value in found)

def holds(word):
    return any(word in path.read_bytes() for path in files)

files = [database, *database.parent.glob(database.name + "-*")]
files += [path for path in media.rglob("*") if path.is_file()] if media.exists() else []
for path in files:
    content = path.read_bytes()
    seen["files searched"] += 1
    problems += [f"{path.name} holds a word from the tests" for word in SECRETS if word in content]

if not holds(USER):
    problems.append("the search doesn't even find a user name, so it proves nothing")
if postgres:
    import psycopg2

    link = psycopg2.connect(dbname="synapse", host="/var/run/postgresql")

    def ask(query):
        with link.cursor() as at:
            at.execute(query)
            return at.fetchall()
else:
    ask = sqlite3.connect(f"file:{database}?mode=ro", uri=True).execute
# The last one is what tests/ui/e2e.mjs sends by hand, past the app, to see whether that empties a chat.
ALLOWED = {"m.room.encrypted", "m.room.redaction", "example.unseen"}
for kind, state_key, count in ask(
    "SELECT type, state_key IS NOT NULL, count(*) FROM events GROUP BY 1, 2"
):
    if not state_key:
        seen[f"events of type {kind}"] = count
        if kind not in ALLOWED:
            problems.append(f"{count} events of type {kind} aren't encrypted")

# Whatever is new here can be read on the server. If that's right, it belongs into docs/PRIVACY.md too.
READABLE = {
    "room settings": {
        "m.room.create", "m.room.member", "m.room.power_levels", "m.room.join_rules", "m.room.guest_access",
        "m.room.history_visibility", "m.room.encryption", "m.room.name", "m.room.topic", "m.room.avatar",
        "org.matrix.msc3401.call.member", "io.github.orion2809.disappearing",
        "io.github.orion2809.people", "io.github.orion2809.goes",
    },
    "account data": {
        "m.direct", "m.ignored_user_list", "m.cross_signing.master", "m.cross_signing.self_signing",
        "m.cross_signing.user_signing", "m.secret_storage.default_key", "m.secret_storage.key",
        "io.github.orion2809.megolm_backup.v1", "io.github.orion2809.checked", "io.github.orion2809.aside", "io.github.orion2809.sign_ins",
    },
    "data of a person about a chat": {"m.fully_read", "m.marked_unread", "io.github.orion2809.people"},
    "marks of a chat": {"m.favourite", "u.nacre.archived"},
}
# These end in the number of a key or of a person.
NUMBERED = ("m.secret_storage.key.", "io.github.orion2809.checked.")
for what, query in {
    "room settings": "SELECT DISTINCT type FROM events WHERE state_key IS NOT NULL",
    "account data": "SELECT DISTINCT account_data_type FROM account_data",
    "data of a person about a chat": "SELECT DISTINCT account_data_type FROM room_account_data",
    "marks of a chat": "SELECT DISTINCT tag FROM room_tags",
}.items():
    kinds = {next((one[:-1] for one in NUMBERED if kind.startswith(one)), kind) for (kind,) in ask(query)}
    seen[f"kinds of {what}"] = len(kinds)
    problems += [f"{what}: {kind} can be read, and docs/PRIVACY.md doesn't know of it" for kind in kinds - READABLE[what]]

for table in ("device_inbox",):
    for (message,) in ask(f"SELECT message_json FROM {table}"):
        message = json.loads(message)
        content = message.get("content", {})
        if message.get("type") == "m.room.encrypted":
            seen[f"waiting device messages, {content.get('algorithm')}"] += 1
            if content.get("algorithm") != V3:
                problems.append("a device message isn't Olm version 3")

for table, allowed in (("e2e_one_time_keys_json", {SIGNED}), ("e2e_fallback_keys_json", {SIGNED, BEFORE})):
    for algorithm, count in ask(f"SELECT algorithm, count(*) FROM {table} GROUP BY 1"):
        seen[f"{table}, {algorithm}"] = count
        if algorithm not in allowed:
            problems.append(f"{count} keys in {table} are {algorithm}")
    # The name alone proves nothing: the signature has to be there, and has its known length.
    for algorithm, key in ask(f"SELECT algorithm, key_json FROM {table}"):
        if algorithm == SIGNED and not signed(json.loads(key)):
            problems.append(f"a key in {table} has no post-quantum signature")

for (keys,) in ask("SELECT key_json FROM e2e_device_keys_json"):
    # It holds the keys and signatures of the device and of whoever owns it.
    seen["devices with a certificate"] += signed(json.loads(keys), "io.github.orion2809.certificate", 10_000)
if not seen["devices with a certificate"]:
    problems.append("no device shows a post-quantum certificate")

for algorithm, count in ask("SELECT algorithm, count(*) FROM e2e_room_keys_versions GROUP BY 1"):
    seen[f"backups, {algorithm}"] = count
    if algorithm != BACKUP:
        problems.append(f"{count} backups use {algorithm}")
for (data,) in ask("SELECT session_data FROM e2e_room_keys"):
    seen["backed up room keys"] += 1
    if set(json.loads(data)) != {"nonce", "ciphertext"}:
        problems.append("a backed up room key has fields that it shouldn't have")

for (content,) in ask(
    "SELECT json FROM event_json JOIN events USING (event_id) WHERE type = 'm.room.encrypted'"
):
    if "m.relates_to" in json.loads(content)["content"]:
        problems.append("a message shows the server which other message it belongs to")

for name, count in sorted(seen.items()):
    print(f"{count:6}  {name}")
if not seen["backed up room keys"] or not seen["events of type m.room.encrypted"]:
    problems.append("there's nothing to check: run the live tests first")
print(*(["", *sorted(set(problems))] if problems else ["", "The server can't read anything the tests sent."]), sep="\n")
sys.exit(bool(problems))
