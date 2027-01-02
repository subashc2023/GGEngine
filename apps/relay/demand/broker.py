"""Serve a private relay directory. Only the local process provider can run here."""

import argparse
import contextlib
import fcntl
import json
import os
import re
import secrets
import select
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def initialize(state):
    state.mkdir(mode=0o700)
    (state / "host.token").write_text(secrets.token_hex(32) + "\n")
    (state / "starts.json").write_text("[]\n")


def private(path, kind):
    info = path.lstat()
    if not kind(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError("expected private state owned by this account")


def reserve(state, limit, now):
    """Charge a whole launch before starting it, including failed attempts."""
    path = state / "starts.json"
    private(path, stat.S_ISREG)
    stamps = json.loads(path.read_bytes())
    if not isinstance(stamps, list) or any(type(t) is not int or not 0 <= t <= now for t in stamps):
        raise ValueError("invalid launch history or clock rollback")
    recent = [t for t in stamps if now - t < 86400]
    if len(recent) >= limit:
        return False
    with tempfile.NamedTemporaryFile(mode="w", dir=state, delete=False) as out:
        json.dump(recent + [now], out)
        out.flush()
        os.fsync(out.fileno())
    os.replace(out.name, path)
    return True


class Local:
    def __init__(self, args, lock):
        self.args = args
        self.lock = lock
        self.worker = None
        self.directory = None
        self.ready = None

    def reap(self):
        if self.worker is not None and (
            self.worker.poll() is not None or time.monotonic() >= self.deadline
        ):
            self.close()

    def close(self):
        if self.worker is not None:
            # The same EOF reaches the supervisor if this process crashes.
            self.worker.stdin.close()
            try:
                failed = self.worker.wait(timeout=10) != 0
            except subprocess.TimeoutExpired:
                failed = True
            if failed:
                # The supervisor might have died before reaping the relay. Its
                # private process group and directory still belong to this launch.
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(self.worker.pid, signal.SIGKILL)
                self.worker.wait()
            self.worker.stdout.close()
            self.worker = self.ready = None
        if self.directory is not None:
            self.directory.cleanup()
            self.directory = None

    def launch(self):
        args = self.args
        self.deadline = time.monotonic() + args.lifetime
        self.directory = tempfile.TemporaryDirectory(dir=args.state)
        self.worker = subprocess.Popen(
            [
                sys.executable,
                "-I",
                Path(__file__).with_name("node.py"),
                args.relay,
                args.openssl,
                str(args.idle),
                str(args.lifetime),
            ],
            cwd=self.directory.name,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            env={"PATH": os.defpath},
            pass_fds=(self.lock,),
            start_new_session=True,
        )
        if not select.select([self.worker.stdout], [], [], 8)[0]:
            raise TimeoutError()
        response = json.loads(self.worker.stdout.readline(8192))
        self.ready = dict(region=args.region, **response)

    def request(self, data, token):
        args = self.args
        if not isinstance(data, dict) or data.get("region") != args.region:
            return {"error": "unknown region"}
        self.reap()
        if data == {"op": "lookup", "region": args.region}:
            return self.ready or {"error": "offline"}
        credential = data.get("token")
        if (
            set(data) != {"op", "region", "token"}
            or data["op"] != "start"
            or not isinstance(credential, str)
            or not credential.isascii()
            or not secrets.compare_digest(credential, token)
        ):
            return {"error": "denied"}
        if self.ready is None:
            if not reserve(args.state, args.starts, int(time.time())):
                return {"error": "launch limit"}
            try:
                self.launch()
            except (OSError, ValueError, subprocess.SubprocessError):
                self.close()
                return {"error": "startup failed"}
        # Leave a retiring relay available to guests and reconnects only.
        if self.deadline - time.monotonic() < min(args.idle, args.lifetime / 4):
            return {"error": "retiring"}
        return self.ready


def receive(conn):
    deadline = time.monotonic() + 1
    data = bytearray()
    while len(data) < 1024:
        conn.settimeout(max(0, deadline - time.monotonic()))
        chunk = conn.recv(1024 - len(data))
        if not chunk:
            break
        data.extend(chunk)
        if data.endswith(b"\n"):
            return json.loads(data.decode("ascii"))
    raise ValueError("incomplete request")


def serve(args):
    state = args.state
    private(state, stat.S_ISDIR)
    key = state / "host.token"
    private(key, stat.S_ISREG)
    token = key.read_text().strip()
    if not re.fullmatch("[a-f0-9]{64}", token):
        raise ValueError("invalid token file")
    address = state / "control.sock"
    with (state / "owner.lock").open("a") as lock, socket.socket(socket.AF_UNIX) as server:
        # The supervisor inherits this lock until its relay is gone.
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if address.is_socket():
            address.unlink()
        server.bind(str(address))
        node = Local(args, lock.fileno())
        try:
            server.listen(16)
            server.settimeout(0.25)
            while True:
                node.reap()
                try:
                    conn, _ = server.accept()
                except socket.timeout:
                    continue
                with conn, contextlib.suppress(OSError):
                    try:
                        result = node.request(receive(conn), token)
                    except (ValueError, OSError, RecursionError):
                        result = {"error": "unavailable"}
                    conn.sendall(json.dumps(result).encode("ascii") + b"\n")
        finally:
            address.unlink(missing_ok=True)
            node.close()


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    commands.add_parser("init").add_argument("state", type=Path)
    run = commands.add_parser("serve")
    run.add_argument("state", type=Path)
    run.add_argument("--relay", required=True, type=Path)
    run.add_argument("--region", default="OH")
    run.add_argument("--idle", type=int, default=300, help="seconds after all rooms expire")
    run.add_argument("--lifetime", type=int, default=7200, help="hard limit in seconds")
    run.add_argument("--starts", type=int, default=4, help="launch attempts per rolling day")
    args = parser.parse_args()
    if args.mode == "init":
        initialize(args.state)
        return
    if not (1 <= args.idle < args.lifetime <= 7200 and 1 <= args.starts <= 24):
        parser.error("require 1 <= idle < lifetime <= 7200 and 1 to 24 starts")
    if not re.fullmatch("[A-Z]{1,3}", args.region):
        parser.error("use one to three capital letters for the region")
    openssl = shutil.which("openssl")
    if not openssl:
        parser.error("OpenSSL 1.1.1 or newer is required")
    args.openssl = Path(openssl).absolute()
    args.relay = args.relay.resolve(strict=True)
    args.state = args.state.absolute()
    if not args.relay.is_file() or not os.access(args.relay, os.X_OK):
        parser.error("relay must be an executable file")
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    serve(args)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
    except (OSError, ValueError) as error:
        sys.exit(f"relay directory unavailable: {error}")
