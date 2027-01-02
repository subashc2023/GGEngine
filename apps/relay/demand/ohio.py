"""Print a CloudFormation template for one restricted Ohio trial, entirely offline."""

import argparse
import ipaddress
import json
import re
from datetime import datetime, timedelta, timezone

# The image already holds the binary. Neither the image nor user data carries a private key.
BOOT = r"""#!/bin/bash
set -euo pipefail
trap 'systemctl --no-block poweroff' EXIT
umask 077
echo '@HASH@  /usr/local/bin/gg-relay' | sha256sum -c -

meta=http://169.254.169.254/latest
token=$(curl -fsS --max-time 5 -X PUT -H 'X-aws-ec2-metadata-token-ttl-seconds: 60' "$meta/api/token")
ip=$(curl -fsS --max-time 5 -H "X-aws-ec2-metadata-token: $token" "$meta/meta-data/public-ipv4")
[[ $ip =~ ^[0-9.]+$ ]]
install -d -m 0750 -g gg-relay /run/gg-demand
cd /run/gg-demand
openssl req -x509 -days 1 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
    -subj /CN=gg-demand -addext "subjectAltName=IP:$ip" -addext basicConstraints=CA:FALSE \
    -addext keyUsage=digitalSignature -addext extendedKeyUsage=serverAuth -out leaf -keyout key
chgrp gg-relay leaf key
chmod 0640 leaf key

left=$((@EXPIRY@ - $(date +%s)))
(( left > 300 && left <= 1200 ))
systemd-run --unit=gg-demand --service-type=exec --uid=gg-relay --gid=gg-relay \
    -p RuntimeMaxSec="$left" -p SuccessAction=poweroff -p FailureAction=poweroff \
    -p NoNewPrivileges=yes -p ProtectSystem=strict -p ProtectHome=yes -p PrivateDevices=yes \
    -p IPAddressDeny=link-local -p MemoryMax=512M -p TasksMax=512 \
    /usr/local/bin/gg-relay --listen 0.0.0.0:7801 --host-ip @HOST@ --journal --idle-exit 300 \
    --tls-cert /run/gg-demand/leaf --tls-key /run/gg-demand/key

# Image-wide drop-ins can override even a transient unit. Check before publishing the leaf.
for field in User=gg-relay NoNewPrivileges=yes ProtectSystem=strict ProtectHome=yes \
             PrivateDevices=yes SuccessAction=poweroff FailureAction=poweroff; do
    [[ $(systemctl show gg-demand -p "${field%=*}") == "$field" ]]
done
systemctl is-active --quiet gg-demand
printf 'GG_RELAY_LEAF %s\n' "$(base64 -w0 leaf)" > /dev/console
trap - EXIT
"""


def plan(players, digest, now):
    if not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("expected the Linux relay's lowercase SHA-256 digest")
    if not 1 <= len(players) <= 2 or len(set(players)) != len(players):
        raise ValueError("supply one or two distinct player addresses")
    ingress = []
    for address in players:
        ip = ipaddress.IPv4Address(address)
        if (
            str(ip) != address
            or not ip.is_global
            or ip.is_multicast
            or address.startswith(("192.0.0.", "192.88.99."))
        ):
            raise ValueError("only public IPv4 player addresses are allowed")
        for protocol in ("tcp", "udp"):
            ingress.append(
                {"IpProtocol": protocol, "CidrIp": f"{ip}/32", "FromPort": 7801, "ToPort": 7801}
            )

    end = (now.astimezone(timezone.utc) + timedelta(minutes=20)).replace(microsecond=0)
    utc = end.strftime("%Y-%m-%dT%H:%M:%S")
    boot = BOOT.replace("@HASH@", digest).replace("@HOST@", players[0])
    boot = boot.replace("@EXPIRY@", str(int(end.timestamp())))
    group = {
        "GroupDescription": "Restricted GGEngine relay trial",
        "VpcId": {"Ref": "Vpc"},
        "SecurityGroupIngress": ingress,
        # A missing egress list would allow all outbound traffic.
        "SecurityGroupEgress": [{"IpProtocol": "-1", "CidrIp": "127.0.0.1/32"}],
    }
    expiry = {
        "ScheduleExpression": f"at({utc})",
        "ScheduleExpressionTimezone": "UTC",
        "FlexibleTimeWindow": {"Mode": "OFF"},
        "Target": {
            "Arn": "arn:aws:scheduler:::aws-sdk:cloudformation:deleteStack",
            "RoleArn": {"Fn::Sub": "arn:aws:iam::${AWS::AccountId}:role/gg-relay-expiry"},
            "Input": {"Fn::Sub": '{"StackName":"${AWS::StackId}"}'},
            "RetryPolicy": {"MaximumRetryAttempts": 10, "MaximumEventAgeInSeconds": 3600},
        },
    }
    server = {
        "ImageId": {"Ref": "Image"},
        "InstanceType": "t3.micro",
        "CreditSpecification": {"CPUCredits": "standard"},
        "MetadataOptions": {"HttpTokens": "required", "HttpPutResponseHopLimit": 1},
        "InstanceInitiatedShutdownBehavior": "terminate",
        "BlockDeviceMappings": [
            {
                "DeviceName": "/dev/xvda",
                "Ebs": {
                    "VolumeType": "gp3",
                    "VolumeSize": 8,
                    "Encrypted": True,
                    "DeleteOnTermination": True,
                },
            }
        ],
        "NetworkInterfaces": [
            {
                "DeviceIndex": "0",
                "SubnetId": {"Ref": "Subnet"},
                "GroupSet": [{"Ref": "Players"}],
                "AssociatePublicIpAddress": True,
                "DeleteOnTermination": True,
            }
        ],
        "UserData": {"Fn::Base64": boot},
        "Tags": [{"Key": "GgTrialEnds", "Value": utc + "Z"}],
        "PropagateTagsToVolumeOnCreation": True,
    }
    return {
        "Parameters": {
            "Image": {"Type": "AWS::EC2::Image::Id"},
            "Vpc": {"Type": "AWS::EC2::VPC::Id"},
            "Subnet": {"Type": "AWS::EC2::Subnet::Id"},
        },
        "Conditions": {"Ohio": {"Fn::Equals": [{"Ref": "AWS::Region"}, "us-east-2"]}},
        "Resources": {
            "Players": {"Condition": "Ohio", "Type": "AWS::EC2::SecurityGroup", "Properties": group},
            "Expiry": {"Condition": "Ohio", "Type": "AWS::Scheduler::Schedule", "Properties": expiry},
            "Relay": {
                "Condition": "Ohio",
                "Type": "AWS::EC2::Instance",
                "Properties": server,
                "DependsOn": "Expiry",
            },
        },
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--allow",
        action="append",
        required=True,
        metavar="PLAYER_IPV4",
        help="host first, then optionally the guest",
    )
    parser.add_argument("--sha256", required=True, metavar="RELAY_SHA256")
    args = parser.parse_args()
    try:
        print(json.dumps(plan(args.allow, args.sha256, datetime.now(timezone.utc)), indent=2))
    except ValueError as error:
        parser.error(str(error))
