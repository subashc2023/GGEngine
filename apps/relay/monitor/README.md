# Check a TLS relay

Run `check-health` on the Linux machine serving the relay.

Use Python 3.9 or newer, systemd with journal access and an IPv4 loopback listener.
Keep the relay's default info logging and [hourly renewal](../gg-renew@.service) with `--confirm`.
The probe opens one TLS connection and checks the UDP socket table. It neither hosts nor joins a game.

```sh
./check-health --name relay.example.com
```

For a second instance, use the unit names without suffixes.
The renewal service and timer must share a name.
Use `--ca /path/to/roots.pem` for independent private roots. The default uses system trust.

```sh
./check-health --name relay.example.com --port 7801 --relay gg-relay-next --renew gg-renew-next
```

Add `--require-host-trust` to require host certificates, revocations and persistent rollback protection.
Keep the current process's `relay.start` in the journal.
The check also needs a healthy `relay.crl_state` within 90 minutes.
Missing evidence fails the check.

## Schedule

As root, create a dedicated account. The service grants it system journal access while it runs.
Give it no private keys, issuer credentials or write access to relay files.

```sh
useradd --system --user-group --no-create-home --shell /usr/sbin/nologin gg-health
install -m 0755 check-health /usr/local/bin/gg-health
install -m 0644 ../gg-health@.service ../gg-health@.timer /etc/systemd/system/
install -d -m 0755 /etc/gg-health
echo 'OPTIONS="--name relay.example.com"' >/etc/gg-health/relay.conf
systemctl daemon-reload
systemctl start gg-health@relay.service
journalctl -u gg-health@relay.service -n 10
systemctl enable --now gg-health@relay.timer
```

Each run prints one JSON report. The timer runs every five minutes, even after an error.
Send service failures and missed runs to your alerting system. The checker sends no notifications.

| Exit | Status | What to check |
|---|---|---|
| 0 | ok | The relay is healthy locally. Test remote access and gameplay separately. |
| 1 | warning | Inspect limits, drops, recent warnings, journal truncation and certificates within 14 days of expiry. |
| 2 | critical | Check service state, UDP binding, TLS trust, expiry within seven days, renewal and recent errors or rollback alerts. |

Renewal must have confirmed the live leaf in the last two hours. Check the timer and the renewal journal before replacing a certificate.
For a failed relay check, use the [event descriptions](../gg-relay.service) and the relay's journal.

Counts cover up to 1,025 recent journal entries in ten minutes. They overlap across checks.
Drops count ended pairs. At least 20 refusals, any limit event or any drop triggers a warning.
Task and memory counts warn at 80% of a finite service limit. Restarts count systemd's automatic retries.
