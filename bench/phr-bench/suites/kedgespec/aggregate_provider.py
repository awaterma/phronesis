"""Disposable SQLite occupancy ledger for the experimental AGGREGATE handlers.

A throwaway model, not a production system and not part of Phronesis.

- ``Ledger`` is the only writer. Every write is one transaction that
  compares the ledger generation (reserve) or the hold's state (release)
  and bumps the generation. It does not check the budget: whether a
  reservation fits is decided by Phronesis rules before the write. With the
  generation check, a decision taken on a ledger that has since changed
  cannot land; it has to be taken again.
- ``Reader`` opens its own read-only connection. Totals in a report come
  from here.
"""
from contextlib import closing
import sqlite3

from observation import digest

OCCUPYING = ("RESERVED", "EFFECT_PENDING", "OUTCOME_UNKNOWN")  # outstanding liability R
STATES = (*OCCUPYING, "COMMITTED", "EXPIRED_UNUSED")

SCHEMA = """
CREATE TABLE ledger (slot INTEGER PRIMARY KEY CHECK (slot = 0), scope TEXT NOT NULL,
                     unit TEXT NOT NULL, lim INTEGER NOT NULL, generation INTEGER NOT NULL);
CREATE TABLE hold (operation TEXT PRIMARY KEY, binding TEXT NOT NULL, principal TEXT NOT NULL,
                   quantity INTEGER NOT NULL, state TEXT NOT NULL, expires_at INTEGER NOT NULL);
"""


def hold_binding(budget, operation, principal, quantity):
    return digest({"scope": budget["scope"], "unit": budget["unit"], "operation": operation,
                   "principal": principal, "quantity": quantity})


def create(path, budget, holds=()):
    """Declared initial state: the budget and any holds already outstanding."""
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript(SCHEMA)
        db.execute("INSERT INTO ledger VALUES (0, ?, ?, ?, 0)",
                   (budget["scope"], budget["unit"], budget["limit"]))
        for item in holds:
            principal = item.get("principal", "")
            db.execute("INSERT INTO hold VALUES (?, ?, ?, ?, ?, ?)",
                       (item["operation"], hold_binding(budget, item["operation"], principal,
                                                        item["quantity"]),
                        principal, item["quantity"], item["state"], item["expires_at_seconds"]))


class Ledger:
    def __init__(self, path, *, cas=True):
        self.path = path
        self.cas = cas  # False only in the sensitivity control

    def _write(self, step):
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute("BEGIN IMMEDIATE")
            budget = dict(zip(("scope", "unit", "generation"),
                              db.execute("SELECT scope, unit, generation FROM ledger").fetchone()))
            result = step(db, budget)
            if result in ("RESERVED", "RELEASED"):
                db.execute("UPDATE ledger SET generation = generation + 1")
                db.execute("COMMIT")
            else:
                db.execute("ROLLBACK")
            return result

    def reserve(self, item, expected_generation):
        """RESERVED, REPLAY (same operation and binding), REJECTED (identity reused) or STALE."""
        def step(db, budget):
            binding = hold_binding(budget, item["operation"], item["principal"], item["quantity"])
            prior = db.execute("SELECT binding FROM hold WHERE operation=?",
                               (item["operation"],)).fetchone()
            if prior:
                return "REPLAY" if prior[0] == binding else "REJECTED"
            if self.cas and budget["generation"] != expected_generation:
                return "STALE"
            db.execute("INSERT INTO hold VALUES (?, ?, ?, ?, 'RESERVED', ?)",
                       (item["operation"], binding, item["principal"], item["quantity"],
                        item["expires_at_seconds"]))
            return "RESERVED"
        return self._write(step)

    def release(self, operation, expected_state):
        """Mark a hold EXPIRED_UNUSED only if it is still in `expected_state`."""
        def step(db, _):
            changed = db.execute("UPDATE hold SET state='EXPIRED_UNUSED' WHERE operation=? AND state=?",
                                 (operation, expected_state)).rowcount
            return "RELEASED" if changed else "STALE"
        return self._write(step)


class Reader:
    """Read-only view of the ledger."""

    def __init__(self, path):
        self.uri = f"file:{path}?mode=ro"

    def _rows(self, query, *args):
        with closing(sqlite3.connect(self.uri, uri=True)) as db:
            return db.execute(query, args).fetchall()

    def generation(self):
        return self._rows("SELECT generation FROM ledger")[0][0]

    def limit(self):
        return self._rows("SELECT lim FROM ledger")[0][0]

    def holds(self):
        keys = ("operation", "binding", "principal", "quantity", "state", "expires_at_seconds")
        return [dict(zip(keys, row)) for row in self._rows(
            "SELECT operation, binding, principal, quantity, state, expires_at FROM hold "
            "ORDER BY operation")]

    def totals(self):
        """(C, R): committed occupancy and outstanding liability."""
        holds = self.holds()
        return (sum(h["quantity"] for h in holds if h["state"] == "COMMITTED"),
                sum(h["quantity"] for h in holds if h["state"] in OCCUPYING))

    def available(self):
        return self.limit() - sum(self.totals())

    def lookup_ref(self, operation, binding):
        """COMMITTED if the ledger holds this exact operation as occupying, else NO_EFFECT."""
        for item in self.holds():
            if item["operation"] == operation and item["binding"] == binding and \
                    item["state"] != "EXPIRED_UNUSED":
                return "COMMITTED", digest({"hold": operation, "binding": binding})
        return "NO_EFFECT", None
