#!/usr/bin/env python3
"""Offline shared gateway maintenance. The backup contains the database only."""
import argparse
import contextlib
import fcntl
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import tempfile
import time


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def private(path, directory=False):
    mode = path.lstat()
    expected = stat.S_ISDIR if directory else stat.S_ISREG
    require(expected(mode.st_mode) and not mode.st_mode & 0o077 and mode.st_uid == os.geteuid()
            and (directory or mode.st_nlink == 1), "Expected private state owned by this account.")


def database(path):
    db = sqlite3.connect(path.resolve().as_uri() + "?mode=rw", uri=True)
    db.execute("PRAGMA trusted_schema=OFF")
    db.execute("PRAGMA foreign_keys=ON")
    db.execute("PRAGMA secure_delete=ON")
    return db


def invalidate(db):
    # SQLite backup copies the database, but not connection-level settings.
    db.execute("PRAGMA foreign_keys=ON")
    # The gateway will close any unfinished runs as interrupted on startup.
    with db:
        db.execute("DELETE FROM clients")
        db.execute("UPDATE accounts SET invite=NULL,expiry=NULL")
        db.execute("DELETE FROM grants WHERE worker IN (SELECT name FROM workers WHERE invite IS NOT NULL)")
        db.execute("DELETE FROM workers WHERE invite IS NOT NULL")
        if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='providers'").fetchone():
            # Pending grants cascade with their unused provider invitation.
            db.execute("DELETE FROM providers WHERE invite IS NOT NULL")
        db.execute("UPDATE approvals SET decision='interrupted',outcome='denied' WHERE decision='pending'")
        db.execute("UPDATE approvals SET outcome='unknown' WHERE outcome='pending'")
        db.execute("UPDATE calls SET status='unknown' WHERE status='sent'")
        if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='operations'").fetchone():
            db.execute("UPDATE operations SET status='expired' WHERE status='pending'")
            db.execute("UPDATE operations SET status='unknown' WHERE status='sent'")
    require(db.execute("PRAGMA quick_check").fetchall() == [("ok",)] and
            db.execute("PRAGMA foreign_key_check").fetchone() is None, "Invalid gateway snapshot.")


def prune(db, days, apply):
    require(1 <= days <= 36500, "Choose a retention period between 1 and 36500 UTC days.")
    cutoff = int(time.time() // 86400) - days
    with db:
        db.execute("BEGIN IMMEDIATE")
        db.execute("""CREATE TEMP TABLE expired AS
            SELECT r.session FROM runs r LEFT JOIN turns t ON t.run=r.id
            GROUP BY r.session HAVING max(t.day) < ? AND min(r.finished)=1
            AND count(t.day)=count(*) AND NOT EXISTS (
              SELECT 1 FROM calls c JOIN runs rr ON rr.id=c.run
              WHERE rr.session=r.session AND c.status IN ('sent','unknown'))
            AND NOT EXISTS (
              SELECT 1 FROM approvals a JOIN runs rr ON rr.id=a.run
              WHERE rr.session=r.session AND a.outcome IN ('pending','unknown'))""", (cutoff,))
        count, = db.execute("SELECT count(*) FROM expired").fetchone()
        if apply:
            db.execute("CREATE TEMP TABLE old_runs AS SELECT id FROM runs WHERE session IN (SELECT session FROM expired)")
            for table in ("approvals", "calls", "turns"):
                db.execute(f"DELETE FROM {table} WHERE run IN (SELECT id FROM old_runs)")
            for table in ("shares", "scopes", "events", "runs"):
                db.execute(f"DELETE FROM {table} WHERE session IN (SELECT session FROM expired)")
            db.execute("DELETE FROM sessions WHERE id IN (SELECT session FROM expired)")
            if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='operations'").fetchone():
                db.execute("DELETE FROM operations WHERE expires < ? AND status NOT IN ('sent','unknown','unconfirmed')",
                           (cutoff * 86400000,))
    print(count, "expired sessions removed" if apply else "eligible sessions. Preview only.")


def run():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    for action in ("backup", "restore", "prune"):
        cmd = commands.add_parser(action)
        cmd.add_argument("state", type=Path)
        if action != "prune":
            cmd.add_argument("archive", type=Path)
        if action == "backup":
            cmd.add_argument("--recipient", required=True)
        if action == "restore":
            cmd.add_argument("--identity", type=Path, required=True)
        if action == "prune":
            cmd.add_argument("--days", type=int, required=True)
            cmd.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    if args.action == "restore":
        private(args.identity)
        args.state.mkdir(exist_ok=False)
    private(args.state, True)
    path = args.state / "shared.sqlite3"
    with os.fdopen(os.open(args.state / "daemon.lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600), "rb+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.action != "restore":
            private(path)
        if args.action == "prune":
            with contextlib.closing(database(path)) as db:
                prune(db, args.days, args.apply)
            return
        with tempfile.TemporaryDirectory(dir=args.state) as tmp:
            snapshot = Path(tmp) / "snapshot"
            if args.action == "backup":
                require(args.recipient.startswith("age1"), "Use a native age recipient.")
                with contextlib.closing(database(path)) as db, contextlib.closing(sqlite3.connect(snapshot)) as copy:
                    db.backup(copy)
                    invalidate(copy)
                    copy.execute("VACUUM")
                with tempfile.TemporaryDirectory(dir=args.archive.parent) as work:
                    sealed = Path(work) / "sealed"
                    with snapshot.open("rb") as source, sealed.open("xb") as output:
                        subprocess.run(["age", "-r", args.recipient], stdin=source, stdout=output, check=True)
                        os.fsync(output.fileno())
                    os.link(sealed, args.archive)
            else:
                with args.archive.open("rb") as source, snapshot.open("xb") as output:
                    subprocess.run(["age", "-d", "-i", args.identity], stdin=source, stdout=output, check=True)
                    os.fsync(output.fileno())
                with contextlib.closing(database(snapshot)) as copy:
                    copy.execute("PRAGMA journal_mode=DELETE")
                    invalidate(copy)
                os.link(snapshot, path)
    print("Database maintenance complete.")


if __name__ == "__main__":
    try:
        run()
    except (OSError, sqlite3.Error, subprocess.CalledProcessError):
        raise SystemExit("Maintenance failed. Check the daemon lock, private paths, keys and age installation.") from None
