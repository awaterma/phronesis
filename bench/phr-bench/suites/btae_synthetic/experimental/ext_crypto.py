"""Ed25519 helpers for fixture-only keys, via the OpenSSL CLI (3.x).

Every key used by this extension is a throwaway fixture key. Private keys are
generated only inside temporary directories by ext_author.py or the tests and
are deleted with them; only fixture public keys are kept.
"""
from base64 import b64decode
import os
from pathlib import Path
import re
import subprocess
import tempfile

# DER prefix of an Ed25519 SubjectPublicKeyInfo (RFC 8410).
_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")


def _openssl(args, cwd):
    return subprocess.run(["openssl", *map(str, args)], cwd=cwd,
                          env={"PATH": os.defpath, "LANG": "C", "HOME": str(cwd)},
                          capture_output=True, timeout=8, check=False)


def generate_keypair(directory, name):
    directory = Path(directory)
    private, public = directory / f"{name}.key", directory / f"{name}.pem"
    for args in (["genpkey", "-algorithm", "ed25519", "-out", private],
                 ["pkey", "-in", private, "-pubout", "-out", public]):
        if _openssl(args, directory).returncode != 0:
            raise RuntimeError("openssl could not create a fixture key")
    return private, public


def sign(private_path, data):
    with tempfile.TemporaryDirectory(prefix="btae-ext-sign-") as tmp:
        message, out = Path(tmp) / "m", Path(tmp) / "s"
        message.write_bytes(data)
        run = _openssl(["pkeyutl", "-sign", "-rawin", "-inkey", private_path,
                        "-in", message, "-out", out], tmp)
        if run.returncode != 0:
            raise RuntimeError("openssl signing failed")
        return out.read_bytes()


def raw_ed25519(public_pem):
    """Return the 32-byte Ed25519 key from a PEM SPKI, or None if not one."""
    if not isinstance(public_pem, (bytes, bytearray)):
        return None
    match = re.fullmatch(rb"-----BEGIN PUBLIC KEY-----\s*([A-Za-z0-9+/=\s]+?)\s*-----END PUBLIC KEY-----\s*",
                         bytes(public_pem))
    if match is None:
        return None
    try:
        der = b64decode(b"".join(match.group(1).split()), validate=True)
    except ValueError:
        return None
    if len(der) != 44 or not der.startswith(_SPKI_PREFIX):
        return None
    return der[len(_SPKI_PREFIX):]


def verify(public_pem, data, signature):
    """Verify against exactly the given public key; any failure is False."""
    if raw_ed25519(public_pem) is None or len(signature) != 64:
        return False
    with tempfile.TemporaryDirectory(prefix="btae-ext-verify-") as tmp:
        root = Path(tmp)
        (root / "k.pem").write_bytes(public_pem)
        (root / "m").write_bytes(data)
        (root / "s").write_bytes(signature)
        run = _openssl(["pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", root / "k.pem",
                        "-in", root / "m", "-sigfile", root / "s"], tmp)
    return run.returncode == 0
