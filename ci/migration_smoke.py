#!/usr/bin/env python3
"""Verify upgrade, saved credentials and restart against the real binaries."""

from contextlib import closing
import hashlib
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile

from smoke import ROOT, DEMO_TIMEOUT, stop_server, wait_ready

TABLES = ("accounts", "balances", "donations", "chat_log", "custom_resource", "player_balances")
TOKEN = "saved-token"  # Synthetic fixture credential, never a developer account.


def snapshot(database):
    """Read all fixture data with connections closed before Windows cleanup."""
    with closing(sqlite3.connect(database)) as db:
        return {table: db.execute(f"SELECT * FROM {table}").fetchall() for table in TABLES}


def run(server_binary, client_binary):
    """Upgrade a fixed unversioned fixture twice, then reject a future schema."""
    fixture = ROOT / "crates/server/migrations/fixtures/legacy.sql"
    with tempfile.TemporaryDirectory(prefix="relay-migration-") as temporary:
        work = Path(temporary)
        database = work / "legacy.db"
        with closing(sqlite3.connect(database)) as db, db:
            db.executescript(fixture.read_text(encoding="utf-8"))
            db.execute("UPDATE accounts SET token_hash = ?", (hashlib.sha256(TOKEN.encode()).digest(),))
        saved = snapshot(database)
        profile = work / "profiles"
        profile.mkdir()
        (profile / "old_player.token").write_text(TOKEN, encoding="utf-8")
        config = work / "server.cfg"
        config.write_text(
            '[server]\nudp_port = 0\ndb_path = "legacy.db"\nlog_level = "warn"\n'
            '[resources]\n'
            f'resources_dir = "{(ROOT / "resources").as_posix()}"\n'
            'enabled_resources = ["chat", "money_donor"]\n', encoding="utf-8",
        )
        for restart in range(2):
            log_path = work / "server.log"
            with log_path.open("w", encoding="utf-8") as log:
                server = subprocess.Popen(
                    [str(server_binary), "-c", str(config)], stdin=subprocess.DEVNULL,
                    stdout=log, stderr=subprocess.STDOUT, cwd=work,
                )
                try:
                    port, key = wait_ready(server, log_path)
                    result = subprocess.run(
                        [str(client_binary), "--server", f"127.0.0.1:{port}",
                         "--server-key", key, "--profile", str(profile),
                         "--name", "old_player", "--seconds", "1"],
                        capture_output=True, text=True, encoding="utf-8", errors="replace",
                        timeout=DEMO_TIMEOUT, cwd=work,
                    )
                    if result.returncode or "account 41" not in result.stdout or "new account" in result.stdout:
                        raise RuntimeError(f"saved account login failed: {result.stdout}\n{result.stderr}")
                    if server.poll() is not None:
                        raise RuntimeError("server exited during migration smoke test")
                finally:
                    stop_server(server)
                    log.flush()
                    print(log_path.read_text(encoding="utf-8", errors="replace"), end="")
            with closing(sqlite3.connect(database)) as db:
                if db.execute("SELECT version FROM schema_version").fetchone() != (1,):
                    raise RuntimeError("expected schema version 1")
            if snapshot(database) != saved:
                raise RuntimeError("legacy data changed after migration/restart")
            print(f"Restart {restart + 1}: saved credentials and all legacy data preserved")

        with closing(sqlite3.connect(database)) as db, db:
            db.execute("UPDATE schema_version SET version = 2")
        result = subprocess.run(
            [str(server_binary), "-c", str(config)], capture_output=True, text=True,
            encoding="utf-8", errors="replace", timeout=DEMO_TIMEOUT, cwd=work,
        )
        if not result.returncode or "schema version 2" not in result.stderr:
            raise RuntimeError("future database schema was not refused")
        if snapshot(database) != saved:
            raise RuntimeError("future schema rejection changed legacy data")
        print("Future schema refused without changing legacy data")


def main():
    """Use debug server/client binaries built in the independent Relay workspace."""
    suffix = ".exe" if sys.platform == "win32" else ""
    try:
        run(ROOT / f"target/debug/relay-server{suffix}", ROOT / f"target/debug/relay-client{suffix}")
    except (OSError, sqlite3.Error, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"Migration smoke test failed: {error}", file=sys.stderr)
        return 1
    print("Relay migration smoke test passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
