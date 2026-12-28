#!/usr/bin/env python3
"""Goes through a random conversation in Olm version 3 with a second implementation.

    OLM_V3_CONVERSATION=/tmp/conversation.json cargo test write_conversation -- --ignored
    pip install cryptography
    python3 contrib/check_olm_v3_conversation.py /tmp/conversation.json

It follows docs/DESIGN.md, sections 4 and 5, and takes only the private keys from the file. From them it
computes the keys of the setup and of every ratchet step, and opens every message. For each it also tries
to do without the X25519 part, and without the ML-KEM part: neither may open anything.
"""
import base64
import hashlib
import hmac
import json
import sys

from cryptography.hazmat.primitives import hashes, padding
from cryptography.hazmat.primitives.asymmetric.mlkem import MLKEM768PrivateKey, MLKEM1024PrivateKey
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

PROTOCOL = b"OLM_V3_CURVE25519_SHA-256_ML-KEM-1024_ML-KEM-768"


def b64(text):
    return base64.b64decode(text + "=" * (-len(text) % 4))


def hkdf(salt, ikm, info, length):
    return HKDF(algorithm=hashes.SHA256(), length=length, salt=salt, info=info).derive(ikm)


def public(secret):
    return X25519PrivateKey.from_private_bytes(secret).public_key().public_bytes_raw()


def dh(secret, other):
    return X25519PrivateKey.from_private_bytes(secret).exchange(X25519PublicKey.from_public_bytes(other))


def number(data, at):
    value = shift = 0
    while True:
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, at


def fields(data):
    """The fields of a protobuf message: numbers, and strings of bytes."""
    found, at = {}, 0
    while at < len(data):
        tag, at = number(data, at)
        value, at = number(data, at)
        if tag & 7 == 2:
            value, at = data[at : at + value], at + value
        found[tag >> 3] = value
    return found


class Message:
    def __init__(self, raw):
        assert raw[0] == 5, f"version {raw[0]}"
        found = fields(raw[1:-32])
        self.ratchet_key, self.index, self.text = found[1], found.get(2, 0), found[4]
        self.kem_key, self.kem_ciphertext = found[5], found.get(6)
        self.signed, self.mac = raw[:-32], raw[-32:]

    def open(self, chain_key):
        """The text, or None if the MAC doesn't fit."""
        for _ in range(self.index):
            chain_key = hmac.digest(chain_key, b"\x02", "sha256")
        keys = hkdf(None, hmac.digest(chain_key, b"\x01", "sha256"), b"OLM_KEYS", 80)
        if not hmac.compare_digest(hmac.digest(keys[32:64], self.signed, "sha256"), self.mac):
            return None
        decryptor = Cipher(algorithms.AES(keys[:32]), modes.CBC(keys[64:])).decryptor()
        unpadder = padding.PKCS7(128).unpadder()
        return unpadder.update(decryptor.update(self.text) + decryptor.finalize()) + unpadder.finalize()


def first_keys(account, outer):
    """Root and chain key of a new session, as a function of its two secrets, and those."""
    one_time_key, base_key, identity_key, ciphertext = (outer[at] for at in (1, 2, 3, 5))
    ours = bytes(account["diffie_hellman_key"])
    keys = account["one_time_keys"]
    name, one_time = next((n, bytes(k)) for n, k in keys["private_keys"].items() if public(bytes(k)) == one_time_key)
    kem = MLKEM1024PrivateKey.from_seed_bytes(b64(keys["kem_keys"][name]))
    transcript = identity_key + public(ours) + base_key + one_time_key + kem.public_key().public_bytes_raw() + ciphertext
    digest = hashlib.sha256(PROTOCOL + b"_SETUP" + transcript).digest()
    curve = dh(one_time, identity_key) + dh(ours, base_key) + dh(one_time, base_key)
    return (
        lambda curve, kem: hkdf(b"\0" * 32, b"\xff" * 32 + curve + kem, PROTOCOL + b"_ROOT" + digest, 64),
        curve,
        kem.decapsulate(ciphertext),
    )


def next_keys(root_key, session, message):
    """The same for a ratchet step."""
    ratchet = session["sending_ratchet"]
    ours = bytes(ratchet["active_ratchet"]["ratchet_key"])
    kem = MLKEM768PrivateKey.from_seed_bytes(b64(ratchet["kem_key"]["secret_key"]))
    transcript = public(ours) + message.ratchet_key + kem.public_key().public_bytes_raw() + message.kem_ciphertext + message.kem_key
    digest = hashlib.sha256(PROTOCOL + b"_STEP" + transcript).digest()
    return (
        lambda curve, kem: hkdf(root_key, curve + kem, PROTOCOL + b"_RATCHET" + digest, 64),
        dh(ours, message.ratchet_key),
        kem.decapsulate(message.kem_ciphertext),
    )


def main(path):
    chains, root_key, steps = {}, None, 0
    received = json.load(open(path))
    for one in received:
        raw = b64(one["message"]["body"])
        outer = fields(raw[1:]) if one["message"]["type"] == 0 else None
        message = Message(outer[4] if outer else raw)
        if message.ratchet_key not in chains:
            derive, curve, kem = first_keys(one["account"], outer) if outer else next_keys(root_key, one["session"], message)
            for half in ((curve, b""), (curve, b"\0" * len(kem)), (b"", kem), (b"\0" * len(curve), kem)):
                assert message.open(derive(*half)[32:]) is None, "one half was enough"
            keys = derive(curve, kem)
            root_key, chains[message.ratchet_key] = keys[:32], keys[32:]
            steps += 1
        text = message.open(chains[message.ratchet_key])
        assert text == one["text"].encode(), f"{one['text']}: {text}"
    assert steps > 20, "too short to say anything"
    print(f"{len(received)} messages, {steps} times new keys, all equal, and neither half is enough")


main(sys.argv[1])
