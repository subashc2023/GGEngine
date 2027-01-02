"""Check the Ohio trial's resource and expiry bounds without contacting AWS."""

import json
import runpy
import subprocess
import unittest
from datetime import datetime, timezone
from pathlib import Path

plan = runpy.run_path(str(Path(__file__).with_name("ohio.py")))["plan"]
NOW = datetime(2027, 1, 1, 23, 50, tzinfo=timezone.utc)
HASH = "12" * 32


class Ohio(unittest.TestCase):
    def test_allow_only_named_players(self):
        players = ["1.1.1.1", "8.8.8.8"]
        template = json.loads(json.dumps(plan(players, HASH, NOW)))
        self.assertEqual(
            template["Conditions"]["Ohio"]["Fn::Equals"], [{"Ref": "AWS::Region"}, "us-east-2"]
        )
        resources = template["Resources"]
        self.assertEqual(set(resources), {"Players", "Relay", "Expiry"})
        self.assertTrue(all(resource["Condition"] == "Ohio" for resource in resources.values()))
        group = resources["Players"]["Properties"]
        self.assertCountEqual(
            group["SecurityGroupIngress"],
            [
                {"IpProtocol": protocol, "CidrIp": f"{ip}/32", "FromPort": 7801, "ToPort": 7801}
                for ip in players
                for protocol in ("tcp", "udp")
            ],
        )
        self.assertEqual(group["SecurityGroupEgress"], [{"IpProtocol": "-1", "CidrIp": "127.0.0.1/32"}])
        machine = resources["Relay"]["Properties"]
        script = machine["UserData"]["Fn::Base64"]
        self.assertIn("--host-ip 1.1.1.1 ", script)
        self.assertNotIn("--host-ip 8.8.8.8", script)
        self.assertLess(script.index("systemctl is-active"), script.index("GG_RELAY_LEAF"))
        self.assertEqual(machine["InstanceType"], "t3.micro")
        self.assertEqual(machine["CreditSpecification"]["CPUCredits"], "standard")
        self.assertEqual(machine["MetadataOptions"]["HttpTokens"], "required")
        self.assertNotIn("KeyName", machine)
        self.assertNotIn("IamInstanceProfile", machine)
        (nic,) = machine["NetworkInterfaces"]
        self.assertEqual(nic["GroupSet"], [{"Ref": "Players"}])
        self.assertTrue(nic["DeleteOnTermination"])
        (disk,) = machine["BlockDeviceMappings"]
        self.assertEqual(
            disk["Ebs"],
            {"VolumeType": "gp3", "VolumeSize": 8, "DeleteOnTermination": True, "Encrypted": True},
        )

    def test_expiry_precedes_launch_and_matches_the_boot_deadline(self):
        resources = plan(["1.1.1.1"], HASH, NOW)["Resources"]
        self.assertEqual(resources["Relay"]["DependsOn"], "Expiry")
        expiry = resources["Expiry"]["Properties"]
        self.assertEqual(expiry["ScheduleExpression"], "at(2027-01-02T00:10:00)")
        self.assertEqual(expiry["ScheduleExpressionTimezone"], "UTC")
        self.assertTrue(expiry["Target"]["Arn"].endswith(":cloudformation:deleteStack"))
        self.assertEqual(
            json.loads(expiry["Target"]["Input"]["Fn::Sub"]), {"StackName": "${AWS::StackId}"}
        )
        machine = resources["Relay"]["Properties"]
        self.assertEqual(machine["InstanceInitiatedShutdownBehavior"], "terminate")
        script = machine["UserData"]["Fn::Base64"]
        self.assertIn(str(int(NOW.timestamp()) + 1200), script)
        self.assertIn(HASH, script)
        self.assertIn("--idle-exit 300", script)
        self.assertIn("SuccessAction=poweroff", script)
        self.assertIn("FailureAction=poweroff", script)
        subprocess.run(["/bin/bash", "-n"], input=script, text=True, env={}, check=True)

    def test_reject_unsafe_inputs(self):
        for players in (
            [],
            ["1.1.1.1"] * 2,
            ["1.1.1.1", "8.8.8.8", "8.8.4.4"],
            ["0.0.0.0/0"],
            ["1.1.1.1/24"],
            ["::1"],
            ["169.254.169.254"],
            ["10.0.0.1"],
            ["127.0.0.1"],
            ["224.0.0.1"],
            ["100.64.0.1"],
        ):
            with self.subTest(players=players), self.assertRaises(ValueError):
                plan(players, HASH, NOW)
        with self.assertRaises(ValueError):
            plan(["1.1.1.1"], HASH + "'\n", NOW)


if __name__ == "__main__":
    unittest.main()
