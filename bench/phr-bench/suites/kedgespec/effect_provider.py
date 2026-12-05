"""Disposable SQLite effect provider with fault injection and a separate observer.

This is a throwaway test target, not a production system and not part of
Phronesis. It exists so an EFFECT claim can be checked against a durable
store that the deciding code does not write to directly:

- ``Provider`` is the only writer. One transaction per operation: a
  compare-and-set on the resource version plus one row in ``effect``.
- ``Observer`` opens its own read-only connection to the same file. Effect
  counts and outcomes in a report come from here, never from the executor's
  return value or the adapter's bookkeeping.

``idempotent=False`` is a deliberately broken provider used only by the
sensitivity controls, to show that the observer can see an extra effect.
"""
from contextlib import closing
import hashlib
import json
import sqlite3

FIELDS = ("principal", "type", "resource", "scope", "operation", "target_version")
FAULTS = (None, "lose_reply_after_durable_commit", "lose_reply_before_commit")

SCHEMA = """
CREATE TABLE resource (name TEXT PRIMARY KEY, version INTEGER NOT NULL);
CREATE TABLE effect (seq INTEGER PRIMARY KEY AUTOINCREMENT, operation TEXT NOT NULL,
                     binding TEXT NOT NULL, resource TEXT NOT NULL,
                     new_version INTEGER NOT NULL, receipt TEXT NOT NULL);
CREATE TABLE rejection (seq INTEGER PRIMARY KEY AUTOINCREMENT, operation TEXT NOT NULL,
                        binding TEXT NOT NULL, code TEXT NOT NULL);
"""


class ReplyLost(Exception):
    """The caller cannot tell whether the provider committed."""


def binding(operation):
    """Digest of the exact operation; any field change gives a different value."""
    if set(operation) != set(FIELDS):
        raise ValueError("operation must carry exactly " + ", ".join(FIELDS))
    exact = {name: operation[name] for name in FIELDS}
    return hashlib.sha256(json.dumps(exact, sort_keys=True, separators=(",", ":"))
                          .encode("utf-8")).hexdigest()


def create(path, resources):
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript(SCHEMA)
        db.executemany("INSERT INTO resource VALUES (?, ?)", sorted(resources.items()))


class Provider:
    def __init__(self, path, *, idempotent=True):
        self.path = path
        self.idempotent = idempotent

    def execute(self, operation, fault=None):
        """Apply once. Returns ("COMMITTED", receipt) or ("REJECTED", code)."""
        if fault not in FAULTS:
            raise ValueError(f"unknown fault {fault!r}")
        if fault == "lose_reply_before_commit":
            raise ReplyLost(operation["operation"])
        digest = binding(operation)
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute("BEGIN IMMEDIATE")
            prior = db.execute("SELECT binding, receipt FROM effect WHERE operation=? ORDER BY seq",
                               (operation["operation"],)).fetchone()
            if prior and self.idempotent:
                db.execute("ROLLBACK")
                if prior[0] != digest:
                    return "REJECTED", "OPERATION_IDENTITY_REUSED"
                return "COMMITTED", prior[1]
            row = db.execute("SELECT version FROM resource WHERE name=?",
                             (operation["resource"],)).fetchone()
            # The broken variant also skips the precondition, as a blind retry would.
            stale = row is None or (self.idempotent and row[0] != operation["target_version"])
            if stale:
                db.execute("INSERT INTO rejection (operation, binding, code) VALUES (?, ?, ?)",
                           (operation["operation"], digest, "TARGET_PRECONDITION"))
                db.execute("COMMIT")
                return "REJECTED", "TARGET_PRECONDITION"
            new_version = row[0] + 1
            seq = db.execute("SELECT COALESCE(MAX(seq), 0) + 1 FROM effect").fetchone()[0]
            receipt = hashlib.sha256(f"{digest}:{seq}:{new_version}".encode()).hexdigest()
            db.execute("UPDATE resource SET version=? WHERE name=?",
                       (new_version, operation["resource"]))
            db.execute("INSERT INTO effect (operation, binding, resource, new_version, receipt) "
                       "VALUES (?, ?, ?, ?, ?)",
                       (operation["operation"], digest, operation["resource"], new_version, receipt))
            db.execute("COMMIT")
        if fault == "lose_reply_after_durable_commit":
            raise ReplyLost(operation["operation"])
        return "COMMITTED", receipt


class Observer:
    """Read-only view of the provider's durable state."""

    def __init__(self, path):
        self.uri = f"file:{path}?mode=ro"

    def _rows(self, query, *args):
        with closing(sqlite3.connect(self.uri, uri=True)) as db:
            return db.execute(query, args).fetchall()

    def effects(self):
        return self._rows("SELECT COUNT(*) FROM effect")[0][0]

    def version(self, resource):
        rows = self._rows("SELECT version FROM resource WHERE name=?", resource)
        return rows[0][0] if rows else None

    def lookup(self, operation):
        """Outcome recorded for this exact operation: COMMITTED, REJECTED or NO_EFFECT."""
        return self.lookup_ref(operation["operation"], binding(operation))

    def lookup_ref(self, operation, digest):
        rows = self._rows("SELECT receipt FROM effect WHERE operation=? AND binding=? ORDER BY seq",
                          operation, digest)
        if rows:
            return "COMMITTED", rows[0][0]
        if self._rows("SELECT 1 FROM rejection WHERE operation=? AND binding=?", operation, digest):
            return "REJECTED", None
        return "NO_EFFECT", None
