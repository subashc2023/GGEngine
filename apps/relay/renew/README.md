# Renew certificates in staging

These hooks run under [gg-renew@.service](../gg-renew@.service) on Linux.
Start with the users, directories, initial bundles and `OPTIONS` from that unit.
Install only the hooks for the machine's role. Their standard output can contain private keys.

## Relay with Certbot

Use a dedicated test relay and a DNS name you control. Install Certbot 4 or later,
OpenSSL and Python 3. The relay must accept connections on IPv4 loopback.

1. Choose the [Let's Encrypt staging directory](https://letsencrypt.org/docs/staging-environment/)
   or a private [ACME server](https://smallstep.com/docs/step-ca/acme-basics/).
   Put the issuing hierarchy's **roots only** in `/etc/gg-renew/relay-ca.pem`.
   Give test games these roots through `SSL_CERT_FILE` at startup.
   Never add staging roots to system trust, production clients or `--host-ca`.
2. Install the hooks as root from this directory. Use fresh private state for each CA and relay name.

   ```sh
   install -m 0755 issue-acme /etc/gg-renew/issue-relay
   install -m 0755 check-relay /etc/gg-renew/check-relay
   install -d -m 0700 -o gg-relay-renew -g gg-relay-tls /var/lib/gg-relay-renew
   ```

3. Register the staging account once as `gg-relay-renew`. Review the CA's terms
   interactively. For a private directory, substitute its URL and set
   `REQUESTS_CA_BUNDLE` to its HTTPS root for registration.

   ```sh
   umask 077
   cd /var/lib/gg-relay-renew
   certbot register --config /dev/null --config-dir "$PWD/config" \
       --work-dir "$PWD/work" --logs-dir "$PWD/logs" \
       --server https://acme-staging-v02.api.letsencrypt.org/directory
   find config/accounts -name regr.json -printf '%h\n'
   ```

4. Add these settings to `/etc/gg-renew/relay.conf`. Use the last directory name
   from the matching account path as the ID. The hook gets the DNS name from
   `--relay-name`. For private ACME, set `GG_ACME_DIRECTORY` to its HTTPS URL
   and `GG_ACME_ROOT` to the absolute path of its HTTPS root.

   ```ini
   GG_ACME_DIRECTORY=https://acme-staging-v02.api.letsencrypt.org/directory
   GG_ACME_ACCOUNT=replace-with-certbot-account-id
   GG_RELAY_PORT=7800
   ```

5. Choose [Cloudflare DNS](#cloudflare-dns) or [a webroot](#webroot) for this relay.
   Install only that method's drop-in with `systemctl edit gg-renew@relay.service`.

Choose `--before` within [Certbot's renewal window](https://eff-certbot.readthedocs.io/en/stable/using.html#renewing-certificates).
For a 90-day certificate, 21 days is 1814400 seconds. Run only the GG timer on this
state directory. The hook retries an unpublished candidate before placing another order.
If validation keeps failing, inspect the chain and roots and the private Certbot logs under
`/var/lib/gg-relay-renew/logs`. A fresh TLS connection checks the active leaf on every run.

### Cloudflare DNS

Use Let's Encrypt staging and install [certbot-dns-cloudflare](https://certbot-dns-cloudflare.readthedocs.io/en/stable/)
in Certbot's environment. The plugin creates and removes a TXT record. No inbound web port is needed.

Grant only **Zone → DNS → Edit** on the single test zone. This permits changes to every record
in that zone. [Restrict the token](https://developers.cloudflare.com/fundamentals/api/how-to/restrict-tokens/)
to the renewal machine's outgoing addresses and set an expiry. Replace the token before it expires.
Keep the global API key off the machine.

Store one line, `dns_cloudflare_api_token = TOKEN`, in a root-owned file
`/etc/gg-renew/cloudflare.ini` with mode 0600. Keep the value out of environment variables and command lines.
The drop-in gives only this job a private copy. The copy has mode 0400 even on systems where
systemd grants access to credentials through an ACL.

```ini
[Service]
LoadCredential=cloudflare.ini:/etc/gg-renew/cloudflare.ini
RuntimeDirectory=gg-relay-renew
RuntimeDirectoryMode=0700
ExecStartPre=/usr/bin/install -m 0400 %d/cloudflare.ini %t/gg-relay-renew/cloudflare.ini
Environment=GG_ACME_CLOUDFLARE_CREDENTIALS=%t/gg-relay-renew/cloudflare.ini
```

Leave `GG_ACME_WEBROOT` unset. The plugin waits 60 seconds for DNS by default.
Set `GG_ACME_DNS_PROPAGATION_SECONDS` in `relay.conf` to 1–180 seconds to adjust it.
After the test, check that the challenge value is gone from the authoritative nameservers.
If cleanup failed, remove only the test value.

### Webroot

Create `/var/lib/gg-relay-challenge` as root with owner `gg-relay-renew`, group `gg-relay-tls`
and mode 0755. Set `GG_ACME_WEBROOT=/var/lib/gg-relay-challenge` in `relay.conf`.
Serve only `/.well-known/acme-challenge/` under that webroot as static files on
[TCP port 80](https://letsencrypt.org/docs/challenge-types/#http-01-challenge).
Disable symlinks and directory indexes. Keep the web server separate from the relay.
Give the job write access with this drop-in.

```ini
[Service]
ReadWritePaths=/var/lib/gg-relay-challenge
```

## Game host with Smallstep

Use a separate private [step-ca](https://smallstep.com/docs/step-cli/reference/ca/rekey/)
dedicated to game hosts. Install the `step` CLI and OpenSSL on the game server.
Enroll the host once with a client certificate that permits mutual TLS and rekeying.
Use the private CA root for the job's `--ca` and the relay's `--host-ca`.
The CA's HTTPS certificate must also chain to that private root.

```sh
install -m 0755 issue-step /etc/gg-renew/issue-shards
```

Set `GG_STEP_CA_URL=https://hosts-ca.example.test:9444` in `/etc/gg-renew/shards.conf`.
The hook authenticates with the installed bundle and generates a new key on the game server.
Schedule renewal while the current certificate still works. An expired or revoked identity
can require fresh enrollment. Keep host confirmation and revocation checks as described
in [the renewal unit](../gg-renew@.service) and [relay deployment](../gg-relay.service).

## Check a rotation

Start with a short-lived certificate inside the renewal window. Keep a pair connected
and run the service once before enabling its timer. Check `relay.renewal` for
`published` and `confirmed` with the same fingerprint. Confirm the original pair still
exchanges data and a new player can join. Run the service again. Expect `current`
and `confirmed` without a new CA order. Never revoke the old leaf on publication alone.
