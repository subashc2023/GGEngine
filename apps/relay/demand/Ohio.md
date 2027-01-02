# Prepare an Ohio relay trial

[ohio.py](ohio.py) prints a CloudFormation template offline.
It reads no credentials and creates no resources.
The local controller cannot submit it. The cloud path still needs a live trial with an approved budget.

Supply the checksum of the Linux executable and one or two approved public IPv4 addresses.
Keep the output private because it contains both players' addresses.

```sh
python3 -I ohio.py --sha256 "$RELAY_SHA256" --allow "$HOST_IP" --allow "$GUEST_IP"
```

The template limits TCP and UDP port 7801 to those addresses.
Only the first address can register rooms. Anyone behind that router shares that permission.
It requests one `t3.micro` with standard CPU credits, a temporary IPv4 address and an encrypted 8 GiB disk.
It grants no SSH access or instance role.

## Before a paid trial

- Verify the account, the `us-east-2` region and spending approval. Limit the controller to one trial stack at a time.
- Supply `Vpc` and `Subnet` for an existing public IPv4 subnet with an internet gateway in that VPC.
- Pin `Image` to a trusted x86-64 Debian 13 AMI with one root device, `/dev/xvda`, no larger than 8 GiB.
  Include cloud-init, curl, OpenSSL 3, the `gg-relay` system user and group, and `/usr/local/bin/gg-relay` with idle exit.
  Disable other listeners. Boot needs no downloads.
- Use a dedicated CloudFormation service role restricted to creating and removing the trial's resources.
  Allow passing only the existing `gg-relay-expiry` role to EventBridge Scheduler.
  That role must trust Scheduler in this account and allow [DeleteStack](https://docs.aws.amazon.com/AWSCloudFormation/latest/APIReference/API_DeleteStack.html) only on the trial stack.
- Verify the clock and generate a fresh template immediately before use.
  The [one-time schedule](https://docs.aws.amazon.com/scheduler/latest/UserGuide/schedule-types.html) targets this stack's unique ID 20 minutes after generation.
  Reject stale templates and never update or reuse a trial stack.

## Future controller handoff

1. Check the stack, schedule, instance ID, approved image, public address and actual firewall against the plan.
   Refuse admission on a mismatch or if there is too little time to finish the trial.
2. Get [latest console output](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_GetConsoleOutput.html) through the authenticated EC2 API for that instance.
   Require exactly one `GG_RELAY_LEAF` record and decode its base64 PEM.
   The private key stays in `/run` on the VM.
3. Require TLS 1.3, `gg-relay/2`, the approved IP and the exact unexpired leaf before passing the endpoint to players.
   Limit that trust to this launch. Fail closed if the record is late or incomplete.
4. Withdraw discovery and request stack deletion after the trial or any failure.
   Confirm the instance, interface, disk, firewall group, schedule and stack are gone before permitting another trial.

The VM powers off on relay failure, after five idle minutes or at the deadline, even during a match.
Poweroff requests termination. The schedule requests stack deletion independently of the VM.
Charges can continue if cleanup fails. Alert on failures and check for tagged leftovers.
Include the AMI's snapshot storage and outbound traffic in any budget.
