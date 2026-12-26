"""Small, bounded, local-only inputs. No path resolution through symlinks."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import stat

MAX_JSON = 512 * 1024
MAX_FILE = 8 * 1024 * 1024
MAX_TOTAL = 32 * 1024 * 1024
MAX_MODEL = 8 * 1024**3
HEX = re.compile("[0-9a-f]{64}")
COMPONENT = re.compile(r"[A-Za-z0-9_-][A-Za-z0-9_.-]{0,127}")


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def canonical(value) -> bytes:
    """Local identity v1 uses sorted UTF-8 JSON. It never replaces a byte hash."""
    return json.dumps(
        value, sort_keys=True, separators=(",", ":"), ensure_ascii=False, allow_nan=False
    ).encode("utf-8")


def identity(value) -> str:
    return digest(canonical(value))


def _unique(items):
    record = {}
    for key, value in items:
        if key in record:
            raise ValueError("duplicate JSON key")
        record[key] = value
    return record


def _invalid(token):
    raise ValueError("non-finite JSON number")


def document(raw: bytes) -> dict:
    if len(raw) > MAX_JSON:
        raise ValueError("JSON size exceeds profile")
    try:
        value = json.loads(raw.decode("utf-8"), object_pairs_hook=_unique, parse_constant=_invalid)
        canonical(value)  # reject overflow to infinity and unpaired surrogates
    except RecursionError as exc:
        raise ValueError("JSON nesting too deep") from exc
    if not isinstance(value, dict):
        raise ValueError("expected one JSON object")
    return value


def components(path: str) -> list[str]:
    if not isinstance(path, str) or len(path) > 512:
        raise ValueError("invalid path")
    parts = path.split("/")
    if len(parts) > 6 or not all(COMPONENT.fullmatch(s) for s in parts):
        raise ValueError("expected a bounded, local relative path")
    return parts


class Bundle:
    """Read an explicit bundle on POSIX. Hash exactly the bytes parsed."""

    def __init__(self, root):
        self.root = Path(root)
        self.reads = {}
        self.remaining = MAX_TOTAL

    def _open(self, rel, limit):
        *parents, name = components(rel)
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        parent = os.open(self.root, flags | os.O_DIRECTORY)
        try:
            for part in parents:
                next_fd = os.open(part, flags | os.O_DIRECTORY, dir_fd=parent)
                os.close(parent)
                parent = next_fd
            fd = os.open(name, flags, dir_fd=parent)
        finally:
            os.close(parent)
        state = os.fstat(fd)
        if not stat.S_ISREG(state.st_mode) or state.st_size > limit:
            os.close(fd)
            raise ValueError("file type or size outside profile")
        return os.fdopen(fd, "rb")

    def read(self, rel, limit=MAX_JSON):
        cap = min(limit, self.remaining)
        with self._open(rel, cap) as src:
            raw = src.read(cap + 1)
        if len(raw) > cap:
            raise ValueError("input byte budget exceeded")
        self.remaining -= len(raw)
        self.reads[rel] = {"size": len(raw), "sha256": digest(raw)}
        return raw

    def model_hash(self, rel):
        hasher = hashlib.sha256()
        total = 0
        with self._open(rel, MAX_MODEL) as src:
            while chunk := src.read(1024 * 1024):
                total += len(chunk)
                if total > MAX_MODEL:
                    raise ValueError("model too large")
                hasher.update(chunk)
        if not total:
            raise ValueError("empty artifact")
        self.reads[rel] = {"size": total, "sha256": hasher.hexdigest()}
        return hasher.hexdigest()

    def optional(self, rel):
        try:
            return document(self.read(rel))
        except FileNotFoundError:
            return None
