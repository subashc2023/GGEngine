"""Check the host and guest handoff without credentials or public network access."""

import contextlib
import io
import json
import os
import runpy
import socket
import ssl
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest.mock import MagicMock, patch

main = runpy.run_path(str(Path(__file__).with_name("play.py")))["main"]
verify = main.__globals__["verify"]
Invalid = main.__globals__["Invalid"]
ADDRESS = "tls://127.0.0.1:7801"
FALLBACK = "PR=tls://127.0.0.1:7800"
CODE = "OH:1234-ABCD-EFGH"
TOKEN = "a" * 64


class Launcher(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(work.cleanup)
        self.state = Path(work.name)
        self.token = self.state / "host.token"
        self.token.write_text(TOKEN + "\n")
        self.token.chmod(0o600)
        self.path = self.state / "control.sock"
        self.host = ["host", "--socket", str(self.path), "--token-file", str(self.token)]
        self.join = ["join", "--socket", str(self.path)]
        self.command = ["--", "/game", "--headless", "--no-menu"]
        self.calls = []

    def child(self, args, env, check):
        self.assertFalse(check)
        if "SSL_CERT_FILE" in env:
            self.bundle = Path(env["SSL_CERT_FILE"])
            self.assertEqual(self.bundle.parent.stat().st_mode & 0o777, 0o700)
            self.assertEqual(self.bundle.read_text(), "leaf\n")
        self.calls.append((args, env))
        return MagicMock(returncode=0)

    def launch(self, args, code=CODE):
        secrets = {
            "GG_CODE": code,
            "AWS_ACCESS_KEY_ID": TOKEN,
            "CLOUDFLARE_API_TOKEN": TOKEN,
            "GG_HOST_TOKEN": TOKEN,
            "SSL_CERT_FILE": "other",
            "SSL_CERT_DIR": "inherited",
        }
        with contextlib.ExitStack() as stack:
            stack.enter_context(patch.dict(os.environ, secrets))
            stack.enter_context(patch.object(ssl, "HAS_TLSv1_3", True))
            stack.enter_context(patch.object(ssl, "HAS_ALPN", True))
            stack.enter_context(patch.dict(main.__globals__, verify=lambda addr, leaf, host: leaf))
            stack.enter_context(patch("subprocess.run", self.child))
            self.assertEqual(main(args + self.command), 0)
        command, env = self.calls[-1]
        self.assertNotIn("SSL_CERT_DIR", env)
        self.assertNotIn("other", env.values())
        self.assertNotIn(TOKEN, repr((command, env)))
        self.assertNotIn(code, repr(command))
        if "SSL_CERT_FILE" in env:
            self.assertFalse(self.bundle.exists())
        return command, env

    def serve(self, listener, error=None):
        with listener.accept()[0] as conn:
            conn.settimeout(2)
            with conn.makefile("rb") as f:
                data = json.loads(f.readline(1024))
            reply = (
                {"error": error}
                if error
                else {"region": "OH", "address": ADDRESS, "cert": "leaf\n"}
            )
            conn.sendall(json.dumps(reply).encode() + b"\n")
            return data

    def test_only_hosts_start_and_guests_send_no_code(self):
        with socket.socket(socket.AF_UNIX) as listener, ThreadPoolExecutor(1) as pool:
            listener.bind(str(self.path))
            listener.listen()
            listener.settimeout(2)
            host = pool.submit(self.serve, listener)
            args, env = self.launch(self.host)
            self.assertEqual(host.result(), {"op": "start", "region": "OH", "token": TOKEN})
            self.assertEqual(
                args,
                [
                    "/game",
                    "--host",
                    "--invite",
                    "--relays",
                    "OH=" + ADDRESS,
                    "--headless",
                    "--no-menu",
                ],
            )
            self.assertNotIn("GG_CODE", env)
            self.assertIn("SSL_CERT_FILE", env)
            guest = pool.submit(self.serve, listener)
            args, env = self.launch(self.join + ["--fallback", FALLBACK])
            self.assertEqual(guest.result(), {"op": "lookup", "region": "OH"})
            self.assertEqual(args[1:4], ["--join", "--relays", "OH=" + ADDRESS])
            self.assertEqual(env["GG_CODE"], CODE)
            self.assertIn("SSL_CERT_FILE", env)

    def test_fallback_is_explicit_and_never_redirects_a_guest(self):
        fallback = ["--fallback", FALLBACK]
        with contextlib.redirect_stderr(io.StringIO()):
            command, env = self.launch(self.host + fallback)
        self.assertEqual(command[4], FALLBACK)
        self.assertNotIn("SSL_CERT_FILE", env)
        command, _ = self.launch(self.join + fallback, CODE.replace("OH:", "pr:"))
        self.assertEqual(command[3], FALLBACK)
        for code in (CODE, "PR:unknown", CODE.replace("OH:", "NO:")):
            with self.assertRaises(SystemExit) as error:
                self.launch(self.join + fallback, code)
            self.assertNotIn(code, str(error.exception))
        self.assertEqual(len(self.calls), 2)

    def test_private_token_and_no_conflicting_session_flags(self):
        self.token.chmod(0o644)
        with self.assertRaises(SystemExit):
            self.launch(self.host + ["--fallback", FALLBACK])
        self.command.append("--code=" + CODE)
        with contextlib.redirect_stderr(io.StringIO()) as output, self.assertRaises(SystemExit):
            self.launch(self.join)
        self.assertNotIn(CODE, output.getvalue())
        self.assertFalse(self.calls)

    def test_only_one_certificate_for_one_local_endpoint(self):
        leaf = ssl.DER_cert_to_PEM_cert(b"leaf")
        with patch("socket.create_connection") as dial:
            for address, cert in [
                (ADDRESS, leaf + leaf),
                ("tls://localhost:7801", leaf),
                ("tls://192.0.2.10:7801", leaf),
                ("127.0.0.1:7801", leaf),
            ]:
                with self.assertRaises((Invalid, ValueError)):
                    verify(address, cert)
            dial.assert_not_called()

    def menu(self, start, can_host):
        def game(command, env, check):
            self.assertEqual(command, self.command[1:])
            self.assertEqual(env["GG_RELAY_REGION"], "OH")
            self.assertEqual(env.get("GG_RELAY_HOST"), "1" if can_host else None)
            for key in ("GG_CODE", "GG_HOST_TOKEN", "SSL_CERT_FILE", "SSL_CERT_DIR"):
                self.assertNotIn(key, env)
            self.assertNotIn(TOKEN, repr(env))
            self.menu_path = Path(env["GG_RELAY_MENU"])
            self.assertTrue(self.menu_path.is_absolute())
            self.assertEqual(self.menu_path.parent.stat().st_mode & 0o777, 0o700)
            start()
            return MagicMock(returncode=4)

        flags = ["menu", "--socket", str(self.path)]
        if can_host:
            flags += ["--token-file", str(self.token)]
        with contextlib.ExitStack() as stack:
            stack.enter_context(
                patch.dict(os.environ, GG_CODE=CODE, GG_HOST_TOKEN=TOKEN, GG_RELAY_HOST="1")
            )
            stack.enter_context(patch.object(ssl, "HAS_TLSv1_3", True))
            stack.enter_context(patch.object(ssl, "HAS_ALPN", True))
            stack.enter_context(patch("subprocess.run", game))
            self.assertEqual(main(flags + self.command), 4)
        self.assertFalse(self.menu_path.parent.exists())

    def ask_menu(self, line):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(2)
            client.connect(str(self.menu_path))
            client.sendall(line)
            with client.makefile("rb") as reader:
                reply = reader.readline(8193)
                self.assertLessEqual(len(reply), 8192)
                self.assertTrue(reply.endswith(b"\n"))
                self.assertEqual(reader.read(1), b"")
                return json.loads(reply.decode("ascii"))

    def test_menu_only_contacts_broker_on_demand_and_verifies_each_reply(self):
        probe = MagicMock(return_value="checked")
        with socket.socket(socket.AF_UNIX) as listener, ThreadPoolExecutor(1) as pool:
            listener.bind(str(self.path))
            listener.listen()
            listener.settimeout(2)

            def start():
                self.assertEqual(self.ask_menu(b"host EU\n"), {"error": "denied"})
                self.assertEqual(self.ask_menu(b"join OH extra\n"), {"error": "denied"})
                for name in ("join", "host", "host"):
                    broker = pool.submit(self.serve, listener)
                    answer = self.ask_menu(f"{name} OH\n".encode())
                    self.assertEqual(
                        answer, {"region": "OH", "address": ADDRESS, "cert": "checked"}
                    )
                    query = {"region": "OH", "op": "lookup"}
                    if name == "host":
                        query.update(op="start", token=TOKEN)
                    self.assertEqual(broker.result(), query)
                    probe.assert_called_with(ADDRESS, "leaf\n", name == "host")

            with patch.dict(main.__globals__, verify=probe):
                self.menu(start, can_host=True)
            self.assertEqual(probe.call_count, 3)

    def test_menu_guests_only_look_up_and_errors_do_not_leak(self):
        with socket.socket(socket.AF_UNIX) as listener, ThreadPoolExecutor(1) as pool:
            listener.bind(str(self.path))
            listener.listen()
            listener.settimeout(2)

            def start():
                self.assertEqual(self.ask_menu(b"host OH\n"), {"error": "denied"})
                for why, code in [
                    ("offline", "offline"),
                    ("launch limit", "limit"),
                    (TOKEN, "unavailable"),
                ]:
                    broker = pool.submit(self.serve, listener, why)
                    self.assertEqual(self.ask_menu(b"join OH\n"), {"error": code})
                    self.assertEqual(broker.result(), {"op": "lookup", "region": "OH"})

            self.menu(start, can_host=False)

    def test_menu_refuses_fallback_and_session_options(self):
        for options in [
            ["--fallback", FALLBACK, "--", "/game"],
            ["--", "/game", "--rollback"],
            ["--", "/game", "--relay=localhost:1"],
        ]:
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                main(["menu", "--socket", str(self.path)] + options)
            self.assertEqual(error.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
