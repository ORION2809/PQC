#!/usr/bin/env python3
"""Check the ML-DSA test vectors with a second implementation.

This follows docs/DESIGN.md, section 8a, not the Rust code, and shares nothing with it. The
primitives come from the `cryptography` package, so ML-DSA is OpenSSL's or
AWS-LC's and not libcrux's.

    pip install cryptography
    python3 contrib/check_ml_dsa_vectors.py
"""
import base64
import json
import pathlib
import struct

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey, MLDSA65PublicKey
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

LABEL = b"io.github.orion2809.nacre/signature/1"
SEED_INFO = b"io.github.orion2809.nacre/ml-dsa-65/seed/1/"
TESTDATA = pathlib.Path(__file__).parent.parent / "src/types/testdata"


def b64(text):
    return base64.b64decode(text + "=" * (-len(text) % 4))


def derive(ed25519_seed, role):
    seed = HKDF(hashes.SHA256(), 32, None, SEED_INFO + role.encode()).derive(ed25519_seed)
    return MLDSA65PrivateKey.from_seed_bytes(seed)


def message(purpose, fields):
    parts = [purpose.encode(), *fields]
    return LABEL + b"\0" + b"".join(struct.pack(">I", len(part)) + part for part in parts)


def accepts(key, signature, data, context):
    try:
        MLDSA65PublicKey.from_public_bytes(key).verify(signature, data, context)
        return True
    except InvalidSignature:
        return False


own = json.loads((TESTDATA / "ml_dsa_nacre.json").read_text())
signed = message(own["purpose"], [b64(field) for field in own["fields"]])
assert signed == b64(own["message"])
assert list(own["keys"]) == ["device", "master", "self-signing"]
for role, values in own["keys"].items():
    key, signature = b64(values["public_key"]), b64(values["signature"])
    assert derive(b64(own["ed25519_seed"]), role).public_key().public_bytes_raw() == key
    assert accepts(key, signature, signed, LABEL)
    assert not accepts(key, signature, signed, b"")
    assert not accepts(key, signature, signed + b"x", LABEL)

nist = json.loads((TESTDATA / "ml_dsa_acvp.json").read_text())
for test in nist["key_generation"]:
    key = MLDSA65PrivateKey.from_seed_bytes(bytes.fromhex(test["seed"]))
    assert key.public_key().public_bytes_raw() == bytes.fromhex(test["pk"])
for test in nist["verification"]:
    values = [bytes.fromhex(test[name]) for name in ("pk", "signature", "message", "context")]
    assert accepts(*values) == test["valid"]

print("The ML-DSA vectors match.")
