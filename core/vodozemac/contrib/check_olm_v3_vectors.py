#!/usr/bin/env python3
"""Check the Olm version 3 test vectors with a second implementation.

This follows docs/DESIGN.md, not the Rust code, and shares nothing with it. The
primitives come from the `cryptography` package, so ML-KEM is OpenSSL's or
AWS-LC's and not libcrux's.

    pip install cryptography
    python3 contrib/check_olm_v3_vectors.py
"""
import base64
import hashlib
import hmac
import json
import pathlib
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


def dh(secret, public):
    return X25519PrivateKey.from_private_bytes(secret).exchange(X25519PublicKey.from_public_bytes(public))


def x25519_public(secret):
    return X25519PrivateKey.from_private_bytes(secret).public_key().public_bytes_raw()


def fields(data):
    """Decode the protobuf subset Olm uses."""
    out, at = {}, 0

    def varint():
        nonlocal at
        value = shift = 0
        while True:
            byte = data[at]
            at += 1
            value |= (byte & 0x7F) << shift
            shift += 7
            if byte < 0x80:
                return value

    while at < len(data):
        tag = varint()
        if tag & 7 == 2:
            length = varint()
            out[tag >> 3], at = data[at : at + length], at + length
        else:
            assert tag & 7 == 0
            out[tag >> 3] = varint()
    return out


def parse(data):
    assert data[0] == 5, "version byte"
    f = fields(data[1:-32])
    return {"T": f[1], "index": f.get(2, 0), "body": f[4], "K": f[5], "ct": f.get(6),
            "signed": data[:-32], "mac": data[-32:]}


def open_message(chain_key, message):
    for _ in range(message["index"]):
        chain_key = hmac.digest(chain_key, b"\x02", "sha256")
    key = hmac.digest(chain_key, b"\x01", "sha256")
    keys = hkdf(b"\x00" * 32, key, b"OLM_KEYS", 80)
    assert hmac.compare_digest(hmac.digest(keys[32:64], message["signed"], "sha256"), message["mac"]), "MAC"
    decryptor = Cipher(algorithms.AES(keys[:32]), modes.CBC(keys[64:])).decryptor()
    padded = decryptor.update(message["body"]) + decryptor.finalize()
    unpadder = padding.PKCS7(128).unpadder()
    return unpadder.update(padded) + unpadder.finalize()


def ratchet(root, our_t, our_seed, message):
    """The step the receiver of a new chain makes."""
    kem = MLKEM768PrivateKey.from_seed_bytes(our_seed)
    our_k = kem.public_key().public_bytes_raw()
    ss = kem.decapsulate(message["ct"])
    h = hashlib.sha256(PROTOCOL + b"_STEP" + x25519_public(our_t) + message["T"] + our_k
                       + message["ct"] + message["K"]).digest()
    out = hkdf(root, dh(our_t, message["T"]) + ss, PROTOCOL + b"_RATCHET" + h, 64)
    return out[:32], out[32:]


def main():
    path = pathlib.Path(__file__).parent.parent / "src/olm/testdata/olm_v3_vectors.json"
    v = json.loads(path.read_text())
    raw = {name: (m["type"], b64(m["body"])) for name, m in v["messages"].items()}

    # Setup, as Bob.
    kind, first = raw["first"]
    assert kind == 0 and first[0] == 5
    f = fields(first[1:])
    eb, ea, ia, inner, ct = f[1], f[2], f[3], f[4], f[5]
    account = v["bob_account"]
    ib_secret = bytes(account["diffie_hellman_key"])
    otks = account["one_time_keys"]
    key_id, eb_secret = next((i, bytes(s)) for i, s in otks["private_keys"].items() if x25519_public(bytes(s)) == eb)
    kem = MLKEM1024PrivateKey.from_seed_bytes(b64(otks["kem_keys"][key_id]))
    ib, kb = x25519_public(ib_secret), kem.public_key().public_bytes_raw()

    ss = kem.decapsulate(ct)
    secret = dh(eb_secret, ia) + dh(ib_secret, ea) + dh(eb_secret, ea)
    transcript = hashlib.sha256(PROTOCOL + b"_SETUP" + ia + ib + ea + eb + kb + ct).digest()
    out = hkdf(b"\x00" * 32, b"\xff" * 32 + secret + ss, PROTOCOL + b"_ROOT" + transcript, 64)
    root, chain = out[:32], out[32:]

    message = parse(inner)
    assert message["ct"] is None
    assert open_message(chain, message) == b"first message"
    second = parse(fields(raw["second"][1][1:])[4])
    assert open_message(chain, second) == b"second message"
    session_id = hashlib.sha256(ia + ea + eb + hashlib.sha256(ct).digest()).digest()
    assert base64.b64encode(session_id).decode().rstrip("=") == v["session_id"]

    # The reply, as Alice. Her state holds only what she needs to receive it.
    alice = v["alice_session_after_second"]["sending_ratchet"]
    assert bytes(alice["active_ratchet"]["root_key"]) == root
    reply = parse(raw["reply"][1])
    root, chain = ratchet(root, bytes(alice["active_ratchet"]["ratchet_key"]), b64(alice["kem_key"]["secret_key"]), reply)
    assert open_message(chain, reply) == b"the reply"

    # The answer, as Bob.
    bob = v["bob_session_after_reply"]["sending_ratchet"]
    assert bytes(bob["active_ratchet"]["root_key"]) == root
    answer = parse(raw["answer"][1])
    root, chain = ratchet(root, bytes(bob["active_ratchet"]["ratchet_key"]), b64(bob["kem_key"]["secret_key"]), answer)
    assert open_message(chain, answer) == b"the answer"
    print("All Olm version 3 vectors match the second implementation.")


if __name__ == "__main__":
    sys.exit(main())
