"""Test launch accounting and supervise a real relay when TLS 1.3 is available."""

import json
import os
import runpy
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace

HERE = Path(__file__).resolve().parent
broker = runpy.run_path(str(HERE / "broker.py"))
play = runpy.run_path(str(HERE / "play.py"))
RELAY = os.getenv("GG_TEST_RELAY")


class Directory(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(work.cleanup)
        self.state = Path(work.name) / "directory"
        self.socket = self.state / "control.sock"
        self.command = [sys.executable, "-I", HERE / "broker.py"]
        subprocess.run([*self.command, "init", self.state], check=True)
        self.history = self.state / "starts.json"
        self.token = play["token"](self.state / "host.token")

    def test_launch_reservations_survive_restart_and_expire_after_one_day(self):
        reserve = broker["reserve"]
        self.assertTrue(reserve(self.state, 2, 10))
        self.assertTrue(reserve(self.state, 2, 11))
        self.assertFalse(reserve(self.state, 2, 86409))
        self.assertTrue(reserve(self.state, 2, 86410))
        self.assertEqual(json.loads(self.history.read_bytes()), [11, 86410])
        with self.assertRaises(ValueError):
            reserve(self.state, 2, 0)
        self.history.write_text("{}")
        with self.assertRaises(ValueError):
            reserve(self.state, 2, 90000)

    def start(self, executable):
        cmd = [*self.command, "serve", self.state, "--relay", executable, "--starts", "1"]
        process = subprocess.Popen(cmd, stderr=subprocess.DEVNULL)
        self.addCleanup(self.stop, process)
        self.wait_for(lambda: self.socket.is_socket() or process.poll() is not None)
        self.assertIsNone(process.poll())
        return process

    def stop(self, process):
        process.terminate()
        process.wait(timeout=10)

    def wait_for(self, condition):
        until = time.monotonic() + 8
        while not condition():
            if time.monotonic() > until:
                self.fail("relay supervisor timed out")
            time.sleep(0.025)

    def test_lookup_and_rejected_hosts_cannot_launch(self):
        proc = self.start("/usr/bin/false")
        for tag, token in [("OH", None), ("OH", "invalid"), ("EU", self.token)]:
            with self.assertRaises(play["Invalid"]):
                play["request"](self.socket, tag, token)
        self.assertEqual(json.loads(self.history.read_bytes()), [])
        # A failed startup still costs one reservation.
        with self.assertRaises(play["Invalid"]):
            play["request"](self.socket, "OH", self.token)
        self.stop(proc)
        self.assertFalse(self.socket.exists())
        self.start("/usr/bin/false")
        with self.assertRaises(play["Invalid"]):
            play["request"](self.socket, "OH", self.token)
        self.assertEqual(len(json.loads(self.history.read_bytes())), 1)

    @unittest.skipUnless(RELAY and ssl.HAS_TLSv1_3 and ssl.HAS_ALPN, "needs gg-relay and TLS 1.3")
    def test_concurrent_hosts_share_one_listener_until_controller_loss(self):
        proc = self.start(RELAY)
        with ThreadPoolExecutor(2) as pool:
            replies = list(
                pool.map(lambda t: play["request"](self.socket, "OH", t), [self.token, self.token])
            )
        address, cert = play["request"](self.socket, "OH", None)
        self.assertEqual(replies, [(address, cert)] * 2)
        self.assertEqual(play["verify"](address, cert, hosting=True), cert)
        self.assertEqual(len(json.loads(self.history.read_bytes())), 1)
        proc.kill()
        proc.wait(timeout=5)
        self.wait_for(lambda: not list(self.state.rglob("key.pem")))
        with self.assertRaises(OSError):
            play["verify"](address, cert)

    @unittest.skipUnless(RELAY and ssl.HAS_TLSv1_3 and ssl.HAS_ALPN, "needs gg-relay and TLS 1.3")
    def test_supervisor_loss_retires_the_listener_and_its_key(self):
        args = SimpleNamespace(
            region="OH",
            state=self.state,
            lifetime=120,
            idle=60,
            starts=1,
            relay=Path(RELAY).resolve(),
            openssl=shutil.which("openssl"),
        )
        with self.history.open("rb") as lock:
            node = broker["Local"](args, lock.fileno())
            self.addCleanup(node.close)
            offer = node.request({"op": "start", "region": "OH", "token": self.token}, self.token)
            port = int(offer["address"].rsplit(":", 1)[1])
            self.assertTrue(list(self.state.rglob("key.pem")))
            node.worker.kill()
            node.worker.wait(timeout=5)
            self.assertEqual(
                node.request({"op": "lookup", "region": "OH"}, self.token), {"error": "offline"}
            )
            self.assertFalse(list(self.state.rglob("key.pem")))

            def stopped():
                with socket.socket() as probe:
                    probe.settimeout(0.5)
                    return probe.connect_ex(("127.0.0.1", port)) != 0

            self.wait_for(stopped)


if __name__ == "__main__":
    unittest.main()
