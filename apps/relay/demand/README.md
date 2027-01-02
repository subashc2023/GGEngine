# Start a relay on demand

This launcher exercises real regional invitations on one Unix machine.

The directory can launch only a loopback relay. It makes no cloud requests.
The [Ohio template](Ohio.md) prepares a separate, restricted trial offline.
Neither path changes DNS, installs trust roots or needs provider credentials.

## Run two copies of Shards

Use Python 3.9 or newer with TLS 1.3 and ALPN, plus OpenSSL 1.1.1 or newer on PATH.
On macOS use a current Python and OpenSSL. The system copies may lack these features.
Run the commands from the workspace root. Choose a short, private path outside the checkout.

First build both programs, initialize a directory once, then serve it in its own terminal.

```sh
cargo build --locked -p relay -p shards
python3 -I apps/relay/demand/broker.py init "$HOME/.gg-demand"
python3 -I apps/relay/demand/broker.py serve "$HOME/.gg-demand" --relay target/debug/gg-relay
```

### From the game's menu

Start each player in a separate terminal. Only the first launcher can start a relay.

```sh
python3 -I apps/relay/demand/play.py menu --socket "$HOME/.gg-demand/control.sock" \
    --token-file "$HOME/.gg-demand/host.token" -- target/debug/gg-shards
```

```sh
python3 -I apps/relay/demand/play.py menu --socket "$HOME/.gg-demand/control.sock" \
    -- target/debug/gg-shards
```

1. In the first window, press Escape or Start and choose **Multiplayer → Host game**.
   Hosting starts the relay. Choose **Copy code** once the invitation appears.
2. In the second window, choose **Multiplayer**. Paste the invitation and choose **Join game**.
   You can also type just the 12 symbols. An explicit region must match.
3. Both menus close on connection. Click a window to steer its player.
   Choose **Multiplayer → Leave game** on both sides before hosting again.

This mode uses only loopback. The launcher rejects fallback and command-line session options.
Cancelling discards the pending session. A relay already starting still counts toward the daily limit.

### From the command line

In a second terminal, host a game. The launcher waits for verified TLS before starting Shards.

```sh
python3 -I apps/relay/demand/play.py host --socket "$HOME/.gg-demand/control.sock" \
    --token-file "$HOME/.gg-demand/host.token" -- target/debug/gg-shards --no-menu
```

In a third terminal, join. Enter the entire invitation including its region at the hidden prompt.
For automation, supply it in the guest's `GG_CODE`. Keep it out of arguments and logs.

```sh
python3 -I apps/relay/demand/play.py join --socket "$HOME/.gg-demand/control.sock" \
    -- target/debug/gg-shards --no-menu
```

`OH` labels the local simulation. Use the same `--region` on the directory and both launchers to change it.
For an existing TLS fallback, give both launchers `--fallback PR=tls://relay.example.com:7801` before `--`.
Use `--fallback-ca FILE` for private roots or if Python cannot locate a system PEM bundle.
A fallback can send real traffic. Omit it for a local test.

## Lifetime and trust

- The directory accepts one request at a time on a private Unix socket. A host presents a random token.
  A guest looks up only the invitation's region. The directory sees no game code.
- A supervisor creates a fresh one-day TLS leaf per launch. It holds the private files until the process ends.
  A short expiry warning is expected. A menu session pins that exact certificate for its lifetime.
  Command-line sessions get a temporary trust bundle for the game process.
- Hosts share the running relay. A host claims a separate random room for its 30-second reconnect lease during startup.
  A command-line host [chooses a responsive region](../../../ARCHITECTURE.md#trust-and-transport) before printing the code.
  If startup fails, a configured fallback remains eligible. A guest never changes regions.
- The relay exits after five idle minutes by default. A host, reconnect lease, waiting ticket or connected pair keeps it busy.
  Use `--idle SECONDS` on the directory to shorten the test.
- The supervisor stops its relay on directory loss, including Ctrl-C, or at the hard two-hour limit.
  **That limit can end active matches.** Set `--lifetime SECONDS` to shorten it.
  New hosts cannot use the relay in its final idle interval or final quarter, whichever is shorter.
- Each directory allows four attempts per rolling day by default. Set `--starts N` from 1 to 24.
  Failed launches also spend an attempt. Reuse and lookups cost none. Keep the history across restarts.

Run only trusted local games. The directory, game and launcher share a Unix account.
The token protects provisioning requests. It does not isolate programs under that account or authenticate hosts to the relay.
Other local users can reach the loopback listener. Never expose the socket or this launcher as a public service.
