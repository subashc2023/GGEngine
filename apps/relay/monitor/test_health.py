"""Exercise the operator's report without systemd, network access or credentials."""

import contextlib
import io
import json
from pathlib import Path
import runpy
import ssl
from types import SimpleNamespace
import unittest
from unittest.mock import patch


check = runpy.run_path(str(Path(__file__).with_name("check-health")))["check"]
LEAF = "a" * 64


class Health(unittest.TestCase):
    def setUp(self):
        self.relay = dict(ActiveState="active", SubState="running", InvocationID="id",
                          UID="1234", TasksCurrent="4", TasksMax="10240", NRestarts="0",
                          MemoryCurrent="1500000", MemoryMax="infinity")
        self.timer = dict(ActiveState="active", SubState="waiting", Triggers="renew.service")
        self.job = dict(ActiveState="inactive", LoadState="loaded", Result="success")
        self.start = ["0.003 INFO relay::relay [relay.start] Relaying  "
                      "host_ca=true host_crl=true host_crl_state=true"]
        self.history = ["5.001 INFO relay::control [relay.crl_state] Checked  status=healthy"]
        self.renew = ["0.300 INFO relay::control [relay.renewal] Confirmed  "
                      f"role=relay status=confirmed fingerprint={LEAF}"]
        self.events = []
        self.args = SimpleNamespace(name="relay.test", port=7801, ca=None,
                                    relay="relay", renew="renew", require_host_trust=True)

    def command(self, *args):
        if args[0] == "/usr/bin/systemctl":
            unit = {"relay.service": self.relay, "renew.timer": self.timer,
                    "renew.service": self.job}[args[-1]]
            return [f"{key}={value}".encode() for key, value in unit.items()]
        self.assertEqual(args[0], "/usr/bin/journalctl")
        if "_SYSTEMD_UNIT=renew.service" in args:
            self.assertIn("--since=-2h", args)
            rows = self.renew
        elif "_SYSTEMD_INVOCATION_ID=id" in args:
            rows = self.history if "--since=-90min" in args else self.start
        else:
            self.assertIn("--since=-10min", args)
            rows = self.events
        return [json.dumps({"MESSAGE": line}).encode() for line in rows]

    def report(self, expected, udp=True, leaf=LEAF):
        def probe(*_):
            if not leaf:
                raise ssl.SSLCertVerificationError("private details")
            return leaf

        with patch.dict(check.__globals__, command=self.command, udp=lambda *_: udp, listener=probe):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                status = check(self.args)
        self.assertNotIn("private", out.getvalue())
        self.assertNotIn(LEAF, out.getvalue())
        self.assertEqual(status, expected, out.getvalue())
        return json.loads(out.getvalue())

    def test_idle_and_busy(self):
        self.assertEqual(self.report(0)["status"], "ok")
        self.relay.update(TasksCurrent="8192", MemoryMax="1600000")
        self.events = [
            "2.012  INFO  relay::relay    [relay.paired] Paired  room=private",
            "3.002  INFO  relay::relay    [relay.refused] Refused  unlogged=25",
            "3.106  INFO  relay::relay    [relay.limited] Dropping datagrams",
            "4.005  INFO  relay::relay    [relay.ended] Ended  room=private "
            "joiner_dropped=10 host_dropped=3 secs=1.5",
        ]
        data = self.report(1)
        self.assertEqual(data["warning"], ["relay.limits", "relay.memory", "relay.tasks"])
        self.assertEqual(data["metrics"]["dropped"], 13)
        self.assertEqual(data["metrics"]["refused"], 26)

    def test_independent_failures(self):
        self.timer["ActiveState"] = "inactive"
        self.job["Result"] = "exit-code"
        self.renew = []
        self.events = [
            "0.113 WARN relay::control [relay.crl_rollback] Rejected  issuer=private",
            "0.114 WARN relay::control [relay.tls] Kept  status=rejected error=private",
        ]
        data = self.report(2, udp=False, leaf=None)
        self.assertEqual(data["critical"], ["relay.crl_rollback", "relay.udp", "renewal.job",
                                            "renewal.timer", "renewal.unconfirmed", "tls.verify"])
        self.assertEqual(data["warning"], ["relay.tls"])

    def test_missing_or_disabled_trust(self):
        self.history = []
        self.assertEqual(self.report(2)["critical"], ["trust.evidence"])
        self.start = ["0.003 INFO relay::relay [relay.start] Relaying  host_ca=false"]
        self.assertEqual(self.report(2)["critical"], ["trust.disabled"])
        self.args.require_host_trust = False
        self.assertEqual(self.report(2, leaf="b" * 64)["critical"], ["renewal.mismatch"])

    def test_incomplete_logs_are_visible(self):
        self.events = ["unknown"] * 1025
        self.assertEqual(self.report(1)["warning"], ["journal.truncated"])
        self.events = [None]
        self.assertEqual(self.report(2)["critical"], ["journal.check"])


if __name__ == "__main__":
    unittest.main()
