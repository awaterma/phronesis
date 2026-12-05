"""Disposable SQLite deployment target for the experimental LIFECYCLE handlers.

A throwaway model of a provider that holds one active policy, not a
production system and not part of Phronesis.

- ``Target`` is the only writer. An activation is one transaction: a
  compare-and-set on the generation, the new active pointer, and one row in
  ``activation``.
- ``Reader`` opens its own read-only connection. Mutation counts in a report
  come from here, never from the writer's return value.
- A target whose file does not exist is unreachable: every read raises.
"""
from contextlib import closing
import sqlite3

from observation import digest

SCHEMA = """
CREATE TABLE active (slot INTEGER PRIMARY KEY CHECK (slot = 0), generation INTEGER NOT NULL,
                     label TEXT, binding TEXT, receipt TEXT);
CREATE TABLE activation (generation INTEGER PRIMARY KEY, label TEXT NOT NULL,
                         binding TEXT NOT NULL, receipt TEXT NOT NULL);
"""


def adoption_binding(revision):
    return digest({"adopted_revision": revision})


def create(path, label=None, binding=None):
    """Declared initial state: generation 0, optionally already serving `label`."""
    receipt = digest({"initial": label, "binding": binding}) if label is not None else None
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript(SCHEMA)
        db.execute("INSERT INTO active VALUES (0, 0, ?, ?, ?)", (label, binding, receipt))


class Target:
    def __init__(self, path):
        self.path = path

    def activate(self, label, binding, expected_generation):
        """Returns ("ACTIVATED", receipt) or ("STALE", current generation)."""
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute("BEGIN IMMEDIATE")
            generation = db.execute("SELECT generation FROM active").fetchone()[0]
            if generation != expected_generation:
                db.execute("ROLLBACK")
                return "STALE", generation
            generation += 1
            receipt = digest({"generation": generation, "label": label, "binding": binding})
            db.execute("UPDATE active SET generation=?, label=?, binding=?, receipt=?",
                       (generation, label, binding, receipt))
            db.execute("INSERT INTO activation VALUES (?, ?, ?, ?)",
                       (generation, label, binding, receipt))
            db.execute("COMMIT")
        return "ACTIVATED", receipt


class Reader:
    """Read-only view of the target."""

    def __init__(self, path):
        self.uri = f"file:{path}?mode=ro"

    def _rows(self, query, *args):
        with closing(sqlite3.connect(self.uri, uri=True)) as db:
            return db.execute(query, args).fetchall()

    def generation(self):
        return self._rows("SELECT generation FROM active")[0][0]

    def mutations(self):
        return self._rows("SELECT COUNT(*) FROM activation")[0][0]

    def lookup_ref(self, label, binding):
        """COMMITTED with its receipt if exactly this is active now, else NO_EFFECT."""
        rows = self._rows("SELECT receipt FROM active WHERE label=? AND binding=?", label, binding)
        return ("COMMITTED", rows[0][0]) if rows else ("NO_EFFECT", None)
