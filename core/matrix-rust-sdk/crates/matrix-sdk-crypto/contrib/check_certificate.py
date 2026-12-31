#!/usr/bin/env python3
"""Check stored device certificates and one-time keys with a second implementation.

This follows the format in docs/DESIGN.md, section 8a, not the Rust code, and shares nothing
with it. The primitives come from the `cryptography` package, so ML-DSA is
OpenSSL's or AWS-LC's and not libcrux's.

    pip install cryptography
    python3 contrib/check_certificate.py
"""
import base64
import hashlib
import json
import pathlib
import struct

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey, MLDSA65PublicKey
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

LABEL = b"io.github.orion2809.nacre/signature/1"
SEED_INFO = b"io.github.orion2809.nacre/ml-dsa-65/seed/1/"
KEY, SIGNATURE = 1952, 64 + 3309


def b64(text):
    return base64.b64decode(text + "=" * (-len(text) % 4))


def message(purpose, *fields):
    parts = [purpose, *fields]
    return LABEL + b"\0" + b"".join(struct.pack(">I", len(part)) + part for part in parts)


def verify(ed25519, ml_dsa, signature, data):
    """Raises InvalidSignature if one half is wrong."""
    Ed25519PublicKey.from_public_bytes(ed25519).verify(signature[:64], data)
    MLDSA65PublicKey.from_public_bytes(ml_dsa).verify(signature[64:], data, LABEL)


def public_keys(seed, role):
    """What belongs to the seed that an identity's key is stored as."""
    ml_dsa = HKDF(hashes.SHA256(), 32, None, SEED_INFO + role).derive(seed)
    return (
        Ed25519PrivateKey.from_private_bytes(seed).public_key().public_bytes_raw(),
        MLDSA65PrivateKey.from_seed_bytes(ml_dsa).public_key().public_bytes_raw(),
    )


def canonical(signed):
    """What Ed25519 signs of a JSON object."""
    says = {key: value for key, value in signed.items() if key not in ("signatures", "unsigned")}
    return json.dumps(says, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()


def check(stored, expected):
    device = stored["device_keys"]
    user, name = device["user_id"].encode(), device["device_id"]
    certificate = b64(device["signatures"][device["user_id"]]["io.github.orion2809.certificate:" + name])

    parts, at = [], 0
    for length in (1, KEY, KEY, SIGNATURE, KEY, SIGNATURE):
        parts.append(certificate[at : at + length])
        at += length
    version, master, self_signing, by_master, device_key, by_self_signing = parts
    assert at == len(certificate) == 12603 and version == expected

    master_ed25519 = b64(*stored["master_key"]["keys"].values())
    self_signing_ed25519 = b64(*stored["self_signing_key"]["keys"].values())
    assert public_keys(b64(stored["master_seed"]), b"master") == (master_ed25519, master)
    assert public_keys(b64(stored["self_signing_seed"]), b"self-signing") == (
        self_signing_ed25519,
        self_signing,
    )

    identity = message(b"identity", user, master_ed25519, master, self_signing_ed25519, self_signing)
    verify(master_ed25519, master, by_master, identity)

    statement = message(
        {1: b"device", 2: b"device that signs its keys"}[version[0]],
        user,
        name.encode(),
        hashlib.sha256(identity).digest(),
        b64(device["keys"]["ed25519:" + name]),
        b64(device["keys"]["curve25519:" + name]),
        device_key,
        hashlib.sha256(canonical(device)).digest(),
    )
    verify(self_signing_ed25519, self_signing, by_self_signing, statement)

    fingerprint = hashlib.sha256(message(b"fingerprint", user, master_ed25519, master)).digest()
    assert fingerprint == b64(stored["fingerprint"])
    assert device_key == b64(stored["device_ml_dsa_key"])

    device_ed25519 = b64(device["keys"]["ed25519:" + name])
    for key in stored.get("one_time_keys", []):
        signatures = key["signatures"][device["user_id"]]
        statement = message(
            b"fallback key" if key.get("fallback") else b"one-time key",
            user,
            name.encode(),
            device_ed25519,
            b64(key["key"]),
            b64(key["kem_key"]),
        )
        ml_dsa = b64(signatures["io.github.orion2809.ml_dsa_65:" + name])
        MLDSA65PublicKey.from_public_bytes(device_key).verify(ml_dsa, statement, LABEL)
        ed25519 = b64(signatures["ed25519:" + name])
        Ed25519PublicKey.from_public_bytes(device_ed25519).verify(ed25519, canonical(key))


folder = pathlib.Path(__file__).parent.parent / "src/identities/testdata"
# Its signatures are right, but the app doesn't take that version any more.
check(json.loads((folder / "certificate_1.json").read_text()), b"\1")
new = json.loads((folder / "certificate.json").read_text())
assert [key.get("fallback") for key in new["one_time_keys"]] == [None, True]
check(new, b"\2")

print("The stored certificates and one-time keys are valid.")
