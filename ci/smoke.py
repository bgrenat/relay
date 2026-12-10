#!/usr/bin/env python3
"""Run the shipped demo against an isolated server; no third-party packages."""

import argparse
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
START_TIMEOUT = 15
DEMO_TIMEOUT = 20
STOP_TIMEOUT = 5
POLL_INTERVAL = 0.05
EXPECTED_CHECKS = ("CHECK chat:", "CHECK money:")


def stop_server(server):
    """Reap a test server even if it does not react to termination."""
    if server.poll() is None:
        server.terminate()
    try:
        server.wait(timeout=STOP_TIMEOUT)
    except subprocess.TimeoutExpired:
        server.kill()
        server.wait(timeout=STOP_TIMEOUT)


def wait_ready(server, log_path):
    """Return the bound ephemeral port and identity key, or fail within 15 s."""
    deadline = time.monotonic() + START_TIMEOUT
    while time.monotonic() < deadline:
        if server.poll() is not None:
            raise RuntimeError(f"server exited during startup ({server.returncode})")
        text = log_path.read_text(encoding="utf-8", errors="replace")
        address = re.search(r"udp://0\.0\.0\.0:(\d+)\b", text)
        key = re.search(r"server key: ([0-9a-f]{64})\b", text)
        if address and key:
            return address.group(1), key.group(1)
        time.sleep(POLL_INTERVAL)
    raise RuntimeError("server startup timed out")


def run(server_binary, client_binary):
    """Exercise login/chat/donation; always reap the server and remove its data."""
    with tempfile.TemporaryDirectory(prefix="relay-smoke-") as temporary:
        work = Path(temporary)
        config = work / "server.cfg"
        # Port 0 is allocated by the OS. Relative data paths stay in this
        # temporary directory, independent of the developer's server.cfg.
        config.write_text(
            '[server]\nudp_port = 0\ndb_path = "smoke.db"\n'
            'log_level = "warn"\nstats_interval_s = 0\n'
            '[resources]\n'
            f'resources_dir = "{(ROOT / "resources").as_posix()}"\n'
            'enabled_resources = ["chat", "money_donor"]\n',
            encoding="utf-8",
        )
        log_path = work / "server.log"
        with log_path.open("w", encoding="utf-8") as log:
            server = subprocess.Popen(
                [str(server_binary), "-c", str(config)],
                cwd=work,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
            try:
                port, key = wait_ready(server, log_path)
                result = subprocess.run(
                    [str(client_binary), "--server", f"127.0.0.1:{port}",
                     "--server-key", key, "--profile", str(work / "profiles"), "--demo"],
                    cwd=work,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=DEMO_TIMEOUT,
                )
                print(result.stdout, end="")
                print(result.stderr, end="", file=sys.stderr)
                if result.returncode != 0:
                    raise RuntimeError(f"demo failed ({result.returncode})")
                if not all(check in result.stdout for check in EXPECTED_CHECKS):
                    raise RuntimeError("demo exited without confirming chat and donation")
                if server.poll() is not None:
                    raise RuntimeError("server exited during the demo")
            finally:
                stop_server(server)
                log.flush()
                print("--- server log ---")
                print(log_path.read_text(encoding="utf-8", errors="replace"), end="")


def main():
    """Locate debug binaries by default, with overrides for release builds."""
    suffix = ".exe" if sys.platform == "win32" else ""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, default=ROOT / "target/debug" / f"relay-server{suffix}")
    parser.add_argument("--client", type=Path, default=ROOT / "target/debug" / f"relay-client{suffix}")
    args = parser.parse_args()
    try:
        run(args.server.resolve(), args.client.resolve())
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"Smoke test failed: {error}", file=sys.stderr)
        return 1
    print("Relay smoke test passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
