//! The command-line flags every app shares.

use std::ffi::OsString;
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gg_core::{Error, Result};
use gg_renderer::{MAX_TEXTURE_SIZE, MIN_RENDER_SCALE};

use crate::codes;
use crate::net::JoinCode;
use crate::net::regions::{Region, Routing, split_code};

#[derive(Debug, PartialEq)]
pub(crate) struct Args {
    pub(crate) headless: bool,
    /// The run renders offscreen in real time and publishes its view through the tool API to the
    /// tool that started it, such as the editor.
    pub(crate) embedded: bool,
    /// The run ends once stdin ends, for example when its supervisor (`gg run`) ends.
    pub(crate) supervised: bool,
    /// Whether the run opens on its front end's menus, if said
    /// ([`Opens`](crate::front_end::Opens)).
    pub(crate) menu: Option<bool>,
    /// A run of the game that hung started this one ([`again`]).
    pub(crate) restarted: bool,
    /// The game's launcher started this run, which opens past it.
    pub(crate) launched: bool,
    /// A headless run ticks in real time instead of a tick a frame as fast as it can.
    pub(crate) real_time: bool,
    pub(crate) frames: Option<u64>,
    /// A headless run's frame size in pixels, if not 1280 by 720. A docked view takes less.
    pub(crate) size: Option<[u32; 2]>,
    /// The frame captured through RenderDoc, from 1.
    pub(crate) capture: Option<NonZeroU64>,
    pub(crate) gpu: Option<String>,
    pub(crate) validation: bool,
    pub(crate) vsync: bool,
    /// A windowed run's cap ([`Context::set_max_fps`](crate::Context::set_max_fps)).
    pub(crate) max_fps: Option<NonZeroU32>,
    /// The view's render scale for the run, over the player's
    /// ([`Context::set_render_scale`](crate::Context::set_render_scale)). `None` without the flag.
    pub(crate) render_scale: Option<f32>,
    /// Threads for the simulation's jobs, including the main thread.
    pub(crate) threads: NonZeroUsize,
    /// Where the run is recorded: its seed, layers' commands and the world's hash each tick.
    pub(crate) record: Option<PathBuf>,
    /// The recording replayed, without a window or GPU, instead of a run.
    pub(crate) replay: Option<PathBuf>,
    /// Where the replay stops to write the world.
    pub(crate) dump: Option<Dump>,
    /// Each tick runs again on a copy of the world from the tick's start, in a replay too.
    pub(crate) sync_test: bool,
    /// A development build serves the tool API.
    pub(crate) api: bool,
    /// A thread reads the machine as the run goes, and the run logs `engine.system`.
    pub(crate) system: bool,
    /// The snapshot to start from, instead of the world the layers attach.
    pub(crate) restore: Option<PathBuf>,
    /// Without a snapshot, the run starts stopped on the world as edited, until the tool API's
    /// `play`.
    pub(crate) stopped: bool,
    /// Without a snapshot, the run starts paused at tick 0, until the tool API's `resume`.
    pub(crate) paused: bool,
    /// The session the run hosts, joins, serves or connects to.
    pub(crate) net: Option<Net>,
    /// Only command-line sessions choose a region, before the first frame.
    pub(crate) routing: Option<Routing>,
    /// A joiner's or client's code. A host's or server's code names its key.
    pub(crate) code: Option<JoinCode>,
    pub(crate) invite: bool,
    /// The file of a host's or server's key, or of a joiner's or client's host's (`--key`). A host
    /// or server not given one makes a key for its session.
    pub(crate) key: Option<KeyFile>,
    /// The relay for sessions started from the game's UI ([`Context::host`](crate::Context::host)),
    /// instead of its project's relay. It comes from `--relay` without a session flag.
    pub(crate) relay: Option<String>,
    /// Peers predict inputs and roll back on a miss, instead of waiting.
    pub(crate) rollback: bool,
    /// What the links do to received packets.
    pub(crate) link: Option<Conditions>,
    /// The mods folder, instead of the installed mods.
    pub(crate) mods: Option<PathBuf>,
    /// The package the run reads its asset root's files from.
    pub(crate) package: Option<PathBuf>,
    /// The debug overlays on as the run starts, by name. They replace those kept. `none` means
    /// none.
    pub(crate) overlays: Option<Vec<String>>,
    /// The arguments a build without `dev` ignored, not knowing them: the names of those that start
    /// with `-`, up to any `=`, and how many others.
    ///
    /// Values are left out, because launchers pass tokens such as `-AUTH_PASSWORD=<token>`.
    pub(crate) ignored: (Vec<String>, usize),
}

/// A run's end of a networked session: a lockstep host or joiner, or a server or its client.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Net {
    Host(Listen),
    Join(Endpoint),
    Serve(Listen),
    Connect(Endpoint),
}

/// A temporary relay keeps the same certificate through registration retries and reconnects.
#[derive(Clone, PartialEq)]
pub(crate) struct RelayAddress {
    address: String,
    leaf: Option<Arc<str>>,
}

impl RelayAddress {
    #[cfg(unix)]
    pub(crate) fn local(address: String, leaf: String) -> Self {
        Self {
            address,
            leaf: Some(leaf.into()),
        }
    }

    pub(crate) fn endpoint(&self) -> std::io::Result<gg_relay::Endpoint<'_>> {
        match &self.leaf {
            Some(leaf) => gg_relay::Endpoint::pinned(&self.address, leaf.as_bytes()),
            None => gg_relay::Endpoint::new(&self.address),
        }
    }

    /// A malformed URL might include credentials.
    fn logged(&self) -> &str {
        if crate::package::is_relay(&self.address) {
            &self.address
        } else {
            "<invalid relay address>"
        }
    }
}

impl From<String> for RelayAddress {
    fn from(address: String) -> Self {
        Self {
            address,
            leaf: None,
        }
    }
}

impl From<&str> for RelayAddress {
    fn from(address: &str) -> Self {
        address.to_owned().into()
    }
}

impl fmt::Debug for RelayAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.logged(), f)
    }
}

impl fmt::Display for RelayAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.logged())
    }
}

/// Where a host or server takes joiners or clients from: its listen address, the relay where it
/// registers its room, or both. A regional host sets its relay at startup, before listening.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Listen {
    pub(crate) address: Option<String>,
    pub(crate) relay: Option<RelayAddress>,
    /// Only an explicit host or server can present credentials at its chosen TLS relay.
    pub(crate) identity: Option<RelayIdentity>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RelayIdentity {
    pub(crate) cert: PathBuf,
    pub(crate) key: PathBuf,
}

impl Listen {
    /// Hosting through the game's relay, without a client certificate.
    pub(crate) fn through(relay: impl Into<RelayAddress>) -> Self {
        Self {
            address: None,
            relay: Some(relay.into()),
            identity: None,
        }
    }

    /// Listening only at `address`.
    #[cfg(test)]
    pub(crate) fn at(address: &str) -> Self {
        Self {
            address: Some(address.to_owned()),
            relay: None,
            identity: None,
        }
    }
}

/// Where a joiner or client finds its host or server: its address, or the session's room (from
/// its code) at a relay.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Endpoint {
    Address(String),
    Relay(RelayAddress),
}

/// Where `--key` keeps a run's key.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum KeyFile {
    /// The file `--key` names.
    At(PathBuf),
    /// [`KEY_FILE`] in the app's per-user folder, beside its settings, for `--key` alone.
    BesideSettings,
}

/// The name of the key's file that `--key` alone names.
pub(crate) const KEY_FILE: &str = "session.key";

impl KeyFile {
    /// The file's path, given the app's per-user folder `settings`, if the OS gives one.
    ///
    /// Fails with `net.key` for [`KeyFile::BesideSettings`] without that folder.
    pub(crate) fn path(&self, settings: Option<PathBuf>) -> Result<PathBuf> {
        match self {
            Self::At(path) => Ok(path.clone()),
            Self::BesideSettings => Ok(settings
                .ok_or_else(|| {
                    let why = "`--key` alone keeps the run's key beside the game's settings, and \
                               the OS gives no per-user folder: give it a file";
                    Error::new(codes::NET_KEY, why)
                })?
                .join(KEY_FILE)),
        }
    }
}

/// What `--link` does to what a peer receives.
///
/// Each packet is held `latency` plus up to `jitter`, which may reorder packets. A share `loss` of
/// packets is lost, from 0 up to 1. The session's stream is held `latency` in order and loses
/// none, like TCP.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Conditions {
    pub(crate) latency: Duration,
    pub(crate) jitter: Duration,
    pub(crate) loss: f64,
}

/// The session flag given. It's kept until `--relay` is known, because `--relay` may follow it.
#[derive(Clone, Copy)]
enum End {
    Host,
    Join,
    Serve,
    Connect,
}

impl End {
    fn flag(self) -> &'static str {
        match self {
            Self::Host => "--host",
            Self::Join => "--join",
            Self::Serve => "--serve",
            Self::Connect => "--connect",
        }
    }
}

/// Where a replay stops to write the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Dump {
    Attach,
    Tick(u64),
}

/// The run flags a replay refuses, because a replay renders, records and serves nothing.
const NOT_REPLAYED: [&str; 34] = [
    "--record",
    "--restore",
    "--headless",
    "--real-time",
    "--embedded",
    "--restarted",
    "--launched",
    "--frames",
    "--size",
    "--capture",
    "--gpu",
    "--validation",
    "--no-validation",
    "--vsync",
    "--max-fps",
    "--render-scale",
    "--menu",
    "--no-menu",
    "--no-api",
    "--stopped",
    "--paused",
    "--host",
    "--join",
    "--serve",
    "--connect",
    "--relay",
    "--relays",
    "--relay-host-cert",
    "--relay-host-key",
    "--code",
    "--key",
    "--rollback",
    "--link",
    "--mods",
];

/// The help text, for the program called `program`.
pub(crate) fn usage(program: &str) -> String {
    format!(
        "Usage: {program} [options]

Options:
  --headless          Run without a window, offscreen, a tick a frame as fast as frames run; each
                      tick is drawn as it ends, without blending
  --embedded          For the tool that started it, such as the editor: offscreen in real time, a
                      frame once the tool took the last through the API's `view`, input by `input`
  --supervised        End as the tool API's `quit` does once stdin ends, as when the supervisor
                      holding it (`gg run`) ends, however it ends; a run still going 3 s later,
                      hung, ends at once; a replay ends at its end alone
  --restarted         For the game itself, which starts again with it after a hang: wait up to 5 s
                      for the run before to end, and only end if this run hangs too
  --launched          For the game its launcher starts: open past the launcher
  --real-time         With --headless, a tick's time a frame: a watched game, or peers over --link,
                      play as windowed ones do; --frames and --capture count frames as they come
  --frames <N>        Exit after N frames
  --size <WxH>        With --headless, the frame's size in pixels, such as `320x180` (1280x720);
                      development builds dock the view below a tab bar, as `status` gives it
  --capture <N>       Capture frame N through RenderDoc, in a run under `renderdoccmd capture`
  --gpu <NAME>        Use the GPU whose name contains NAME, such as `amd`
  --validation        Run under Vulkan validation (the default in debug builds)
  --no-validation     Run without it (the default in release builds)
  --vsync             Present at the display's refresh rate, in place of the frame rate limit a
                      development build's title bar keeps; the default without `dev` and on macOS
  --max-fps <N>       In a window, render at most N frames a second, in place of that limit; an
                      embedded run goes at its tool's pace
  --render-scale <S>  Render the view at S of its pixels across and down, 0.25 to 1, upscaled to its
                      size (the player's setting in a run with menus, else 1)
  --menu              Open on the game's logos, title and menus, if it has them, as a player's run
                      does, where it wouldn't: headless, under `gg run` or in the editor
  --no-menu           Open in the game's start scene, without its menus or the player's settings
  --threads <N>       Run the simulation's jobs on N threads, the main one among them (CPUs less 1),
                      and its ticks on one more
  --no-system         Read nothing of the machine as the run goes, and log no `engine.system`
  --mods <DIR>        Run DIR's mods, not those a windowed run runs from the game's per-user folder
  --package <PATH>    Read the asset root's files from the package at PATH, which `tools/cook`
                      writes, as a build without `dev` reads `<executable>.ggpk` beside it
  -h, --help          Print this help

Development builds (`dev`) serve the tool API and apply a scene file or script a layer loaded
(`Context::load_scene_file`, `Scripts::load`) as it's saved. Serving the API, they reload assets
as their files change, logging `shader.reloaded`, `model.reloaded` and the like, or a warning.
  --no-api            Serve no tool API
  --stopped           Start stopped until the API's `play`: the world the layers attach is the world
                      as edited, which only the API's edits, `scene open` and `scene new`, and scene
                      files' saves change. With --restore, stopped or playing as the snapshot's was
  --paused            Start paused until the API's `resume`, so a tool steps from the first tick.
                      With --restore, paused or not as the snapshot's was
  --restore <PATH>    Start from a snapshot, which the API's `snapshot` writes, not a fresh world
  --overlays <LIST>   Start with these debug overlays on, as `fps,colliders`, in place of those
                      the last run kept, or `none`: the key below Esc opens their bar

Determinism:
  --record <PATH>     Record the run: its seed, its layers' commands and its hash each tick
  --replay <PATH>     Replay a recording without a window or a GPU, checking each hash; one that
                      diverges names the tick and the part of the hash (`replay.diverged`)
  --dump <TICK>       With --replay, stop after TICK, or at `attach`, and print the world a field a
                      line: run where the replay diverges and where it doesn't, and diff the two
  --sync-test         Run each tick again with its commands, a replay's too, on a copy of the world
                      from the tick's start, as rollback does; end where the two diverge
                      (`sync_test.diverged`), naming the field and values

Networking: use --host, --join, --serve or --connect with an ADDRESS such as `0.0.0.0:7700`,
--relay or --relays. A host or server can use an address and --relay together. --relay alone is for
the sessions the game starts from its own UI, in place of its project's relay. Peers whose worlds
diverge log `net.desync`, the joiner `net.desync_field`, naming the field and values.
  --host [ADDRESS]    Host a lockstep session, as player 0
  --join [ADDRESS]    Join a lockstep session, as player 1, from the host's world
  --rollback          Of both peers: predict the other's inputs 8 to 16 ticks on, as far as the link
                      needs, rolling back where a prediction missed, at an input delay of 2 ticks
                      rather than lockstep's 2 to 16, which follows the link
  --serve [ADDRESS]   Serve the world to the clients that connect, owning it: without a window or a
                      GPU, in real time, until Ctrl+C, or --frames frames of a tick's time
  --connect [ADDRESS] Play as a client, from the server's world, as the player it gives, predicting
                      the world; the other players are drawn as the server last had them
  --relay <ADDRESS>   Meet through `gg-relay`. Use `tls://relay.example.com:7800` to require TLS 1.3
                      for registration. The game checks the relay's certificate against the system's
                      trusted roots. A bare `host:port` registers in plain text. The code finds the
                      session's room. Packets go direct where the routers let them, else through it
  --relays <LIST>     Choose among up to eight TLS relays with one to three letters per region.
                      For example, EU=tls://eu.example.com:7800,NA=tls://na.example.com:7800
                      The host or server adds its fastest region to the code. Join with the same
                      list and the entire code, including the region and colon. Requires a session
                      flag without a direct address, --relay, --key or host certificates
  --relay-host-cert <FILE>
                      Present this PEM client certificate chain, leaf first, when registering at a
                      relay with --host-ca. Requires --host or --serve and --relay tls://HOST:PORT
  --relay-host-key <FILE>
                      Unencrypted PEM private key for --relay-host-cert. Give both files together.
                      Keep the key private and outside game assets. It is separate from --key.
                      The host reloads both files together. Use one PEM path for an atomic update
  --invite            Print a one-use 12-symbol invitation for --host through a TLS relay without
                      --key or a direct address. Expires in five minutes or after five attempts.
                      Join with --join and GG_CODE or --code on the same TLS relay
  --code <CODE>       The code the host or server prints to stdout. Keep it private. --join takes
                      a 12-symbol invitation or a 20-symbol code. --connect takes a 20-symbol code.
                      Both also take GG_CODE or --key instead of --code
  --key [FILE]        A host's or server's key, which its code names, kept in FILE so that the code
                      stays across runs, and made there if missing; without FILE, `session.key`
                      beside the game's settings in its per-user folder. Keep it out of repositories
                      and logs: it lets a run pose as the host. Without --key, a host makes a key,
                      and so a code, for each session. A joiner or client given it joins that host
  --link <MS,MS,%>    Hold each packet this run receives the first MS, plus up to the second, and
                      lose the percent, such as `100,20,5`; hold its stream the first MS

Each run writes a JSON log, and logs its path as it starts: `logs` beside the executable in a
development build, else in the user's state directory. A run that doesn't end in an error logs
`engine.perf` as it ends: its frame times, where they went, and its memory. Each run logs
`engine.system` as it starts and ends: the machine's CPU, busiest other processes, power and heat.

Environment:
  RUST_LOG            The log filter, such as `debug`. Without it, info and above, and the engine's
                      debug events in debug builds. Targets alone, as `gg_gpu=trace` (optimized
                      builds have no trace events), add to that; a level for every target, as
                      `info` or `info,gg_gpu=trace`, replaces it
  NO_COLOR            Turns the console's colors off
  GG_CODE             The session's code, for a joiner or client given no --code or --key: other
                      users see a process's arguments, but not its environment

Exits 0 on success; 1 on an error, a validation message, a replay that diverges or a tick that
diverges run again; 2 on bad arguments. A build without `dev` ignores arguments it doesn't know,
as launchers pass, warning `engine.args`.

A run with an installed mod, another run's world or a server's clients in play ends itself once it
hangs (`engine.hung`), with 1: in a tick or a drawing of the world for 15 s, in a load far past its
time, or in ticks, drawings or loads of over 2 s each for minutes. A build with debug assertions
gives 5 times as long. A windowed build without `dev` then starts the game again, without its
session, --restore and --record.
"
    )
}

/// Parses the arguments after the program name, or returns `None` for `--help`.
///
/// A joiner or client given no `--code` or `--key` takes the session's code from `GG_CODE`. Other
/// users can read arguments in the process list, but they can't read `GG_CODE` there.
///
/// A build without `dev` ignores arguments it doesn't know ([`Args::ignored`]), because launchers
/// and stores pass their own, such as Epic's `-epicapp=<NAME>`. A development build refuses them.
pub(crate) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Option<Args>> {
    parse_with(args, std::env::var_os(CODE_VAR), cfg!(feature = "dev"))
}

/// The environment variable a session's code may come in.
pub(crate) const CODE_VAR: &str = "GG_CODE";

/// [`parse`], with `GG_CODE`'s value given, refusing unknown arguments if `strict`.
fn parse_with(
    args: impl IntoIterator<Item = OsString>,
    code_var: Option<OsString>,
    strict: bool,
) -> Result<Option<Args>> {
    let mut parsed = Args {
        headless: false,
        embedded: false,
        supervised: false,
        menu: None,
        restarted: false,
        launched: false,
        real_time: false,
        frames: None,
        size: None,
        capture: None,
        gpu: None,
        validation: cfg!(debug_assertions),
        vsync: false,
        max_fps: None,
        render_scale: None,
        threads: std::thread::available_parallelism()
            .ok()
            .and_then(|cpus| NonZeroUsize::new(cpus.get() - 1))
            .unwrap_or(NonZeroUsize::MIN),
        record: None,
        replay: None,
        dump: None,
        sync_test: false,
        api: true,
        system: true,
        restore: None,
        stopped: false,
        paused: false,
        net: None,
        routing: None,
        code: None,
        invite: false,
        key: None,
        relay: None,
        rollback: false,
        link: None,
        mods: None,
        package: None,
        overlays: None,
        ignored: (Vec::new(), 0),
    };
    // The first flag given that a replay refuses.
    let mut not_replayed = None;
    // The session flag, its address if given, and the relay.
    let mut session: Option<(End, Option<String>)> = None;
    let mut relay = RelayArgs::default();
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        let arg = match arg.into_string() {
            Ok(arg) => arg,
            Err(_) if !strict => {
                parsed.ignored.1 += 1;
                continue;
            }
            Err(arg) => return Err(bad(format!("{arg:?} isn't valid Unicode"))),
        };
        // `--frames=60` and `--frames 60` both work.
        let (flag, mut value) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        // A session flag's address. It's left out where the next argument is another flag.
        let address = |value: &mut Option<String>, args: &mut std::iter::Peekable<_>| {
            value.take().or_else(|| {
                let next = args.peek().and_then(|next: &OsString| next.to_str());
                next.filter(|next| !next.starts_with('-'))?;
                args.next()
                    .and_then(|next: OsString| next.into_string().ok())
            })
        };
        let end = match flag {
            "--host" => Some(End::Host),
            "--join" => Some(End::Join),
            "--serve" => Some(End::Serve),
            "--connect" => Some(End::Connect),
            _ => None,
        };
        if let Some(end) = end {
            if session.is_some() {
                return Err(bad(
                    "a run takes part in one networked session, so it takes one `--host`, \
                     `--join`, `--serve` or `--connect`"
                        .to_owned(),
                ));
            }
            session = Some((end, address(&mut value, &mut args)));
            not_replayed.get_or_insert_with(|| flag.to_owned());
            continue;
        }
        // Its file is left out like a session flag's address.
        if flag == "--key" {
            parsed.key = Some(match address(&mut value, &mut args) {
                None => KeyFile::BesideSettings,
                Some(file) if file.is_empty() => {
                    return Err(bad("`--key` takes a file, not nothing".to_owned()));
                }
                Some(file) => KeyFile::At(file.into()),
            });
            not_replayed.get_or_insert_with(|| flag.to_owned());
            continue;
        }
        let mut value_of = |flag: &str| {
            value
                .take()
                .or_else(|| args.next().and_then(|value| value.into_string().ok()))
                .ok_or_else(|| bad(format!("`{flag}` needs a value")))
        };
        if NOT_REPLAYED.contains(&flag) {
            not_replayed.get_or_insert_with(|| flag.to_owned());
        }
        if matches!(flag, "-h" | "--help") {
            return Ok(None);
        }
        let taken = option(&mut parsed, flag, &mut value_of)?
            || development(&mut parsed, flag, &mut value_of)?
            || determinism(&mut parsed, flag, &mut value_of)?
            || networking(&mut parsed, &mut relay, flag, &mut value_of)?;
        if !taken && !strict {
            match arg.split_once('=').map_or(arg.as_str(), |(name, _)| name) {
                name if name.starts_with('-') => parsed.ignored.0.push(name.to_owned()),
                _ => parsed.ignored.1 += 1,
            }
            continue;
        }
        if !taken {
            return Err(bad(format!("unknown argument `{arg}`")));
        }
        if value.is_some() {
            return Err(bad(format!("`{flag}` takes no value")));
        }
    }
    if parsed.replay.is_some()
        && let Some(flag) = not_replayed
    {
        return Err(bad(format!(
            "`--replay` runs the recording's ticks alone, rendering and recording nothing, so it \
             takes no `{flag}`"
        )));
    }
    // Only a joiner or client reads GG_CODE. Keep even a rejected code out of errors.
    let end = session.as_ref().map(|(end, _)| *end);
    if parsed.code.is_none()
        && parsed.key.is_none()
        && matches!(end, Some(End::Join | End::Connect))
        && let Some(code) = code_var
    {
        let code = code.to_str().ok_or_else(|| {
            bad(format!(
                "`{CODE_VAR}` takes the session's code, which isn't valid Unicode"
            ))
        })?;
        parsed.code = Some(relay.code(CODE_VAR, code)?);
    }
    parsed.routing = relay.routing(session.as_ref(), parsed.key.is_some())?;
    let (relay, identity) = relay.finish(end)?;
    parsed.net = match session {
        // The relay for sessions started from the game's own UI.
        None => {
            parsed.relay = relay;
            None
        }
        Some((end, address)) => Some(match (end, address, relay.map(RelayAddress::from)) {
            (_, None, None) if parsed.routing.is_none() => {
                return Err(bad(format!(
                    "`{}` takes an address, or meets the session's other runs through `--relay`",
                    end.flag()
                )));
            }
            (End::Join | End::Connect, Some(_), Some(_)) => {
                return Err(bad(format!(
                    "`{}` finds its host or server at its address or through `--relay`, so it \
                     takes one of them",
                    end.flag()
                )));
            }
            (End::Host, address, relay) => Net::Host(Listen {
                address,
                relay,
                identity,
            }),
            (End::Serve, address, relay) => Net::Serve(Listen {
                address,
                relay,
                identity,
            }),
            (End::Join | End::Connect, None, None) => unreachable!("a regional guest has a relay"),
            (End::Join, Some(address), None) => Net::Join(Endpoint::Address(address)),
            (End::Join, None, Some(relay)) => Net::Join(Endpoint::Relay(relay)),
            (End::Connect, Some(address), None) => Net::Connect(Endpoint::Address(address)),
            (End::Connect, None, Some(relay)) => Net::Connect(Endpoint::Relay(relay)),
        }),
    };
    check(&parsed)?;
    Ok(Some(parsed))
}

/// The arguments a game starts again with, after a hang or as the player's settings ask, from
/// `args`, those its run was given: `--restarted` once, and all but these, with their values.
///
/// - A session's: the new run would go back to the host or server that hung this one.
/// - `--restore`'s: so would a snapshot of its world.
/// - `--record`'s: the new run would write over the recording of the run that hung.
pub(crate) fn again(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut again = Vec::new();
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        let text = arg.to_str().unwrap_or_default();
        let (flag, valued) = match text.split_once('=') {
            Some((flag, _)) => (flag, true),
            None => (text, false),
        };
        match flag {
            "--invite" | "--rollback" | "--restarted" => {}
            // The address is left out where the next argument is another flag, as `parse` reads it.
            "--host" | "--join" | "--serve" | "--connect" | "--key" => {
                let address = |next: &OsString| !next.to_string_lossy().starts_with('-');
                let _ = args.next_if(|next| !valued && address(next));
            }
            "--code" | "--relays" | "--link" | "--restore" | "--record" | "--relay-host-cert"
            | "--relay-host-key" => {
                let _ = args.next_if(|_| !valued);
            }
            _ => again.push(arg),
        }
    }
    again.push("--restarted".into());
    again
}

/// Takes `flag` into `parsed` if `flag` is one of `--help`'s options.
///
/// Reads the flag's value with `value_of`. Returns whether `flag` was taken.
fn option(
    parsed: &mut Args,
    flag: &str,
    value_of: &mut impl FnMut(&str) -> Result<String>,
) -> Result<bool> {
    match flag {
        "--invite" => parsed.invite = true,
        "--headless" => parsed.headless = true,
        "--embedded" => parsed.embedded = true,
        "--supervised" => parsed.supervised = true,
        "--menu" => parsed.menu = Some(true),
        "--no-menu" => parsed.menu = Some(false),
        "--restarted" => parsed.restarted = true,
        "--launched" => parsed.launched = true,
        "--real-time" => parsed.real_time = true,
        "--validation" => parsed.validation = true,
        "--no-validation" => parsed.validation = false,
        "--vsync" => parsed.vsync = true,
        "--no-system" => parsed.system = false,
        "--frames" => {
            let frames = value_of(flag)?;
            let frames = frames.parse().map_err(|_| {
                bad(format!(
                    "`--frames` takes a whole number of frames, not `{frames}`"
                ))
            })?;
            parsed.frames = Some(frames);
        }
        "--size" => {
            let size = value_of(flag)?;
            parsed.size = Some(sides(&size).ok_or_else(|| {
                bad(format!(
                    "`--size` takes the frame's width and height in pixels, each from 1 to \
                     {MAX_TEXTURE_SIZE}, such as `320x180`, not `{size}`"
                ))
            })?);
        }
        "--capture" => {
            let frame = value_of(flag)?;
            parsed.capture = Some(frame.parse().map_err(|_| {
                bad(format!(
                    "`--capture` takes a frame's number, from 1, not `{frame}`"
                ))
            })?);
        }
        "--max-fps" => {
            let max = value_of(flag)?;
            parsed.max_fps = Some(max.parse().map_err(|_| {
                bad(format!(
                    "`--max-fps` takes a whole number of frames a second, 1 or more, not \
                     `{max}`"
                ))
            })?);
        }
        "--render-scale" => {
            let text = value_of(flag)?;
            let scale = (text.parse::<f32>().ok())
                .filter(|scale| (MIN_RENDER_SCALE..=1.0).contains(scale))
                .ok_or_else(|| {
                    bad(format!(
                        "`--render-scale` takes the share of the view's pixels rendered across \
                         and down, from {MIN_RENDER_SCALE} to 1, not `{text}`"
                    ))
                })?;
            parsed.render_scale = Some(scale);
        }
        "--threads" => {
            let threads = value_of(flag)?;
            parsed.threads = threads.parse().map_err(|_| {
                bad(format!(
                    "`--threads` takes a number of threads, 1 or more, not `{threads}`"
                ))
            })?;
        }
        "--gpu" => parsed.gpu = Some(value_of(flag)?),
        "--mods" => parsed.mods = Some(value_of(flag)?.into()),
        "--package" => parsed.package = Some(value_of(flag)?.into()),
        _ => return Ok(false),
    }
    Ok(true)
}

/// Like `option`, for development flags.
fn development(
    parsed: &mut Args,
    flag: &str,
    value_of: &mut impl FnMut(&str) -> Result<String>,
) -> Result<bool> {
    match flag {
        "--no-api" => parsed.api = false,
        "--stopped" => parsed.stopped = true,
        "--paused" => parsed.paused = true,
        // The last one wins, because `gg run` gives its own after the game's.
        "--restore" => parsed.restore = Some(value_of(flag)?.into()),
        "--overlays" => {
            let list = value_of(flag)?;
            let names = list
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty());
            parsed.overlays = Some(names.map(str::to_owned).collect());
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Like `option`, for determinism's flags.
fn determinism(
    parsed: &mut Args,
    flag: &str,
    value_of: &mut impl FnMut(&str) -> Result<String>,
) -> Result<bool> {
    match flag {
        "--sync-test" => parsed.sync_test = true,
        "--record" => parsed.record = Some(value_of(flag)?.into()),
        "--replay" => parsed.replay = Some(value_of(flag)?.into()),
        "--dump" => {
            let at = value_of(flag)?;
            let dump = match at.as_str() {
                "attach" => Some(Dump::Attach),
                tick => tick.parse().ok().map(Dump::Tick),
            };
            parsed.dump = Some(dump.ok_or_else(|| {
                bad(format!(
                    "`--dump` takes a tick's number, or `attach`, not `{at}`"
                ))
            })?);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// The host's credentials and destination may come before its session flag.
#[derive(Default)]
struct RelayArgs {
    regions: Option<Vec<Region>>,
    tag: Option<String>,
    address: Option<String>,
    repeated: bool,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
}

impl RelayArgs {
    fn code(&mut self, flag: &str, text: &str) -> Result<JoinCode> {
        let invalid = |why: &str| {
            bad(format!(
                "`{flag}` takes a session code or invitation: {why}"
            ))
        };
        let (tag, code) = split_code(text).map_err(invalid)?;
        self.tag = tag;
        code.parse().map_err(|why: String| invalid(&why))
    }

    fn routing(
        &mut self,
        session: Option<&(End, Option<String>)>,
        keyed: bool,
    ) -> Result<Option<Routing>> {
        let Some(regions) = self.regions.take() else {
            if self.tag.is_some() {
                return Err(bad("a code with a region needs `--relays`".into()));
            }
            return Ok(None);
        };
        let Some((end, None)) = session else {
            return Err(bad(
                "`--relays` needs a session flag without a direct address".into(),
            ));
        };
        if self.address.is_some() || self.cert.is_some() || self.key.is_some() || keyed {
            let why = "`--relays` cannot be combined with `--relay`, `--key` or host credentials";
            return Err(bad(why.into()));
        }
        Ok(Some(match end {
            End::Host | End::Serve => Routing::Choose(regions),
            End::Join | End::Connect => {
                let missing =
                    || bad("prefix the code with a region from `--relays` and a colon".into());
                let tag = self.tag.take().ok_or_else(missing)?;
                self.address = Some(Region::follow(regions, &tag).ok_or_else(missing)?);
                Routing::Follow(tag)
            }
        }))
    }

    fn finish(self, end: Option<End>) -> Result<(Option<String>, Option<RelayIdentity>)> {
        let identity = match (self.cert, self.key) {
            (None, None) => None,
            (Some(cert), Some(key)) => {
                // The last --relay normally wins. A credential must have one clear destination.
                if self.repeated
                    || !matches!(end, Some(End::Host | End::Serve))
                    || !self.address.as_deref().is_some_and(|address| {
                        address.starts_with("tls://") && crate::package::is_relay(address)
                    })
                {
                    return Err(bad(
                        "`--relay-host-cert` and `--relay-host-key` need `--host` or `--serve` \
                         with one `--relay tls://host:port`"
                            .to_owned(),
                    ));
                }
                Some(RelayIdentity { cert, key })
            }
            _ => {
                return Err(bad(
                    "give `--relay-host-cert` and `--relay-host-key` together".to_owned(),
                ));
            }
        };
        Ok((self.address, identity))
    }
}

/// Like `option`, for networking flags except the session flags `parse` takes.
fn networking(
    parsed: &mut Args,
    relay: &mut RelayArgs,
    flag: &str,
    value_of: &mut impl FnMut(&str) -> Result<String>,
) -> Result<bool> {
    match flag {
        "--rollback" => parsed.rollback = true,
        "--link" => {
            let link = value_of(flag)?;
            parsed.link = Some(conditions(&link).ok_or_else(|| {
                bad(format!(
                    "`--link` takes the milliseconds each packet is held, the most more, and \
                     the percent lost, from 0 to less than 100, such as `100,20,5`, not \
                     `{link}`"
                ))
            })?);
        }
        "--relays" => {
            if relay.regions.is_some() {
                return Err(bad("give `--relays` once".into()));
            }
            relay.regions = Some(Region::parse(&value_of(flag)?).map_err(|why| bad(why.into()))?);
        }
        "--relay" => relay.repeated |= relay.address.replace(value_of(flag)?).is_some(),
        "--relay-host-cert" | "--relay-host-key" => {
            let path = if flag == "--relay-host-cert" {
                &mut relay.cert
            } else {
                &mut relay.key
            };
            let file = value_of(flag)?;
            if path.is_some() || file.is_empty() || file.starts_with("--") {
                return Err(bad(format!("give `{flag}` once with a file")));
            }
            *path = Some(file.into());
        }
        "--code" => parsed.code = Some(relay.code(flag, &value_of(flag)?)?),
        _ => return Ok(false),
    }
    Ok(true)
}

/// Fails at the first flag, in the order met, that another flag rules out or that lacks a flag
/// it needs.
fn check(parsed: &Args) -> Result<()> {
    if parsed.restore.is_some() && parsed.record.is_some() {
        return Err(bad(
            "`--restore` starts the run from a snapshot, which a recording, whose replay starts \
             from a seed, can't start from, so it takes no `--record`"
                .to_owned(),
        ));
    }
    if matches!(parsed.net, Some(Net::Join(_))) && parsed.record.is_some() {
        return Err(bad(
            "`--join` starts the run from the host's world, which a recording, whose replay starts \
             from a seed, can't start from, so it takes no `--record`"
                .to_owned(),
        ));
    }
    if matches!(parsed.net, Some(Net::Connect(_))) && parsed.record.is_some() {
        return Err(bad(
            "`--connect` starts the run from the server's world, and corrects it to the server's \
             after, which a recording, whose replay goes from a seed by its commands alone, can't \
             follow, so it takes no `--record`"
                .to_owned(),
        ));
    }
    if matches!(parsed.net, Some(Net::Serve(_))) {
        let renders = [
            (parsed.record.is_some(), "--record"),
            (parsed.embedded, "--embedded"),
            (parsed.capture.is_some(), "--capture"),
            (parsed.size.is_some(), "--size"),
            (parsed.gpu.is_some(), "--gpu"),
            (parsed.vsync, "--vsync"),
            (parsed.max_fps.is_some(), "--max-fps"),
            (parsed.render_scale.is_some(), "--render-scale"),
        ];
        if let Some((_, flag)) = renders.iter().find(|(given, _)| *given) {
            let why = if *flag == "--record" {
                "applies its clients' inputs as they come, which a recording can't keep yet"
            } else {
                "renders nothing, without a GPU"
            };
            return Err(bad(format!("`--serve` {why}, so it takes no `{flag}`")));
        }
    }
    if parsed.embedded && parsed.headless {
        return Err(bad(
            "`--headless` and `--embedded` each run without a window, a tick a frame or in real \
             time, so a run takes one"
                .to_owned(),
        ));
    }
    if parsed.real_time && !parsed.headless {
        return Err(bad(
            "`--real-time` paces a headless run's ticks, as windowed and embedded runs step in \
             real time already, so it needs `--headless`"
                .to_owned(),
        ));
    }
    if parsed.size.is_some() && !parsed.headless {
        return Err(bad(
            "`--size` is of a headless run's view, as a window's view is the window's and an \
             embedded run's the size its tool asks, so it needs `--headless`"
                .to_owned(),
        ));
    }
    if parsed.max_fps.is_some() && (parsed.headless || parsed.embedded) {
        return Err(bad(
            "`--max-fps` caps a window's frames, as `--real-time` paces a headless run's and an \
             embedded run goes at its tool's pace, so it takes no `--headless` or `--embedded`"
                .to_owned(),
        ));
    }
    if parsed.embedded && !(cfg!(feature = "dev") && parsed.api) {
        return Err(bad(
            "`--embedded` publishes the view through the tool API, which only development builds \
             serve, and not with `--no-api`"
                .to_owned(),
        ));
    }
    if parsed.stopped && !(cfg!(feature = "dev") && parsed.api) {
        return Err(bad(
            "`--stopped` starts the run stopped until the tool API's `play`, which only \
             development builds serve, and not with `--no-api`"
                .to_owned(),
        ));
    }
    if parsed.stopped && parsed.record.is_some() {
        return Err(bad(
            "`--stopped` starts the run stopped, and the tool API's `stop` brings back the world \
             as edited between ticks, taking its ticks back, which a recording's replay can't \
             follow, so it takes no `--record`"
                .to_owned(),
        ));
    }
    if parsed.paused && !(cfg!(feature = "dev") && parsed.api) {
        return Err(bad(
            "`--paused` starts the run paused until the tool API's `resume`, which only \
             development builds serve, and not with `--no-api`"
                .to_owned(),
        ));
    }
    if parsed.paused && parsed.net.is_some() {
        return Err(bad(
            "`--paused` starts the run paused, but a networked session's runs play from start to \
             end, so that their worlds don't part, so it takes no `--host`, `--join`, `--serve` or \
             `--connect`"
                .to_owned(),
        ));
    }
    if parsed.stopped && parsed.net.is_some() {
        return Err(bad(
            "`--stopped` starts the run stopped, but a networked session's runs play from start to \
             end, so that their worlds don't part, so it takes no `--host`, `--join`, `--serve` or \
             `--connect`"
                .to_owned(),
        ));
    }
    let peer = matches!(parsed.net, Some(Net::Host(_) | Net::Join(_)));
    if parsed.rollback && !peer {
        return Err(bad(
            "`--rollback` is of a lockstep session's peers, so it needs `--host` or `--join`"
                .to_owned(),
        ));
    }
    if parsed.link.is_some() && parsed.net.is_none() && parsed.relay.is_none() {
        return Err(bad(
            "`--link` is of a networked run's links, so it needs `--host`, `--join`, `--serve` or \
             `--connect`, or `--relay` for the sessions the game starts"
                .to_owned(),
        ));
    }
    if parsed.rollback && parsed.record.is_some() {
        return Err(bad(
            "`--rollback` runs ticks again as predictions miss, which a recording, written as \
             each tick runs, can't follow yet, so it takes no `--record`"
                .to_owned(),
        ));
    }
    if parsed.dump.is_some() && parsed.replay.is_none() {
        return Err(bad(
            "`--dump` stops a replay, so it needs `--replay`".to_owned()
        ));
    }
    if let (Some(capture), Some(frames)) = (parsed.capture, parsed.frames)
        && capture.get() > frames
    {
        return Err(bad(format!(
            "`--capture {capture}` names a frame past the last, as the run exits after \
             `--frames {frames}`"
        )));
    }
    if parsed.invite {
        let can_invite = match &parsed.net {
            Some(Net::Host(at)) if at.address.is_none() && parsed.key.is_none() => {
                at.relay
                    .as_ref()
                    .is_some_and(|relay| invitation_relay(&relay.address))
                    || parsed.routing.is_some()
            }
            _ => false,
        };
        if !can_invite {
            let why = "`--invite` needs `--host` through TLS without `--key` or a direct address";
            return Err(bad(why.into()));
        }
    }
    if matches!(parsed.code, Some(JoinCode::Short(_)))
        && !matches!(&parsed.net,
        Some(Net::Join(Endpoint::Relay(relay))) if invitation_relay(&relay.address))
    {
        return Err(bad(
            "a 12-symbol invitation needs `--join` through a TLS relay".into(),
        ));
    }
    for (given, flag) in [
        (parsed.code.is_some(), "--code"),
        (parsed.key.is_some(), "--key"),
    ] {
        if given && parsed.net.is_none() {
            return Err(bad(format!(
                "`{flag}` is a networked session's, so it needs `--host`, `--join`, `--serve` or \
                 `--connect`"
            )));
        }
    }
    let (flag, joins) = match parsed.net {
        Some(Net::Host(_)) => ("--host", false),
        Some(Net::Serve(_)) => ("--serve", false),
        Some(Net::Join(_)) => ("--join", true),
        Some(Net::Connect(_)) => ("--connect", true),
        None => return Ok(()),
    };
    if !joins && parsed.code.is_some() {
        return Err(bad(format!(
            "`{flag}`'s code names its key, which it makes for its session or `--key` keeps, so \
             it takes no `--code`"
        )));
    }
    if joins && parsed.code.is_some() && parsed.key.is_some() {
        return Err(bad(format!(
            "`{flag}` finds its host or server by its code or by its key's file, so it takes \
             `--code` or `--key`, one"
        )));
    }
    if joins && parsed.code.is_none() && parsed.key.is_none() {
        return Err(bad(format!(
            "`{flag}` takes part in a session kept to the runs given its code, which its host or \
             server printed, so it needs `--code`, the code in `{CODE_VAR}`, or its host's key's \
             file in `--key`"
        )));
    }
    Ok(())
}

pub(crate) fn invitation_relay(address: &str) -> bool {
    address.starts_with("tls://") && crate::package::is_relay(address)
}

fn bad(message: String) -> Error {
    Error::new(codes::ENGINE_ARGS, message)
}

/// Parses `--size`'s `text`, such as `320x180`: width and height in pixels.
///
/// Each side is from 1 to the largest texture side every device takes.
fn sides(text: &str) -> Option<[u32; 2]> {
    let (width, height) = text.split_once('x')?;
    let side = |text: &str| {
        text.parse()
            .ok()
            .filter(|side| (1..=MAX_TEXTURE_SIZE).contains(side))
    };
    Some([side(width)?, side(height)?])
}

/// Parses `--link`'s `text`, such as `100,20,5`.
///
/// The parts are whole milliseconds held, up to this many more, and the percent lost. The percent
/// is from 0 to under 100, because 100 would lose all.
fn conditions(text: &str) -> Option<Conditions> {
    let mut parts = text.split(',');
    let mut millis = || parts.next()?.parse().ok().map(Duration::from_millis);
    let (latency, jitter) = (millis()?, millis()?);
    let percent: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(0.0..100.0).contains(&percent) {
        return None;
    }
    Some(Conditions {
        latency,
        jitter,
        loss: percent / 100.0,
    })
}

/// [`parse`], for tests, refusing unknown arguments.
#[cfg(test)]
pub(crate) fn parse_strs(args: &[&str]) -> Result<Option<Args>> {
    parse_with(args.iter().map(OsString::from), None, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game starts again after a hang with the arguments it was given, except its session's,
    /// `--restore` and `--record`. What's left still parses.
    #[test]
    fn a_game_starts_again_without_its_session() {
        let code = "7KQ2-9XMB-4TZD-P0WH-3RNA";
        for (given, kept) in [
            (&[][..], &[][..]),
            (
                &[
                    "--mods",
                    "mine",
                    "--connect",
                    "a:1",
                    "--code",
                    code,
                    "--vsync",
                ],
                &["--mods", "mine", "--vsync"],
            ),
            (
                &["--connect=a:1", "--code=7KQ2", "--link=1,2,3", "--gpu=AMD"],
                &["--gpu=AMD"],
            ),
            // Through a relay, the session flag has no address. The relay is for the game's own
            // sessions too.
            (
                &["--join", "--relay", "r:1", "--code", code, "--rollback"],
                &["--relay", "r:1"],
            ),
            (
                &[
                    "--host",
                    "--relay=tls://r:1",
                    "--relay-host-cert",
                    "host.pem",
                    "--relay-host-key=host.key",
                ],
                &["--relay=tls://r:1"],
            ),
            (&["--host", "a:1", "--link", "1,2,3"], &[]),
            // A key's file is left out like an address, and so is `--key` alone.
            (
                &["--serve", "a:1", "--key", "server.key", "--vsync"],
                &["--vsync"],
            ),
            (&["--key", "--serve", "a:1", "--key=b.key"], &[]),
            (
                &["--restore", "a.snapshot", "--max-fps", "60"],
                &["--max-fps", "60"],
            ),
            (&["--record", "run.recording"], &[]),
            // A run started again starts again with the flag once.
            (&["--restarted", "--vsync"], &["--vsync"]),
            // A launcher's own, as a build without `dev` ignores them.
            (&["-epicapp=Game", "--host"], &["-epicapp=Game"]),
        ] {
            let again = again(given.iter().map(OsString::from));
            let expected: Vec<OsString> = (kept.iter().chain(&["--restarted"]))
                .map(OsString::from)
                .collect();
            assert_eq!(again, expected, "{given:?}");
            let parsed = parse_with(again, None, false).unwrap().unwrap();
            assert!(parsed.restarted && parsed.net.is_none(), "{given:?}");
        }
        assert!(!parse_strs(&[]).unwrap().unwrap().restarted);
        assert!(parse_strs(&["--replay", "a", "--restarted"]).is_err());
        assert!(parse_strs(&["--launched"]).unwrap().unwrap().launched);
        assert!(parse_strs(&["--replay", "a", "--launched"]).is_err());
    }

    #[test]
    fn invitations_need_a_fresh_tls_host_and_only_a_joiner_redeems_them() {
        let relay = "--relay=tls://relay.example.com:7801";
        let invite = "1234-ABCD-EFGH";
        let host = parse_strs(&["--host", "--invite", relay, "--rollback"])
            .unwrap()
            .unwrap();
        assert!(host.invite);
        let args = ["--join", relay];
        let joiner = parse_with(args.map(OsString::from), Some(invite.into()), true)
            .unwrap()
            .unwrap();
        assert_eq!(joiner.code, Some(invite.parse().unwrap()));
        assert!(!format!("{joiner:?}").contains(invite));
        for bad in [
            &["--host", "--invite", relay, "--key"][..],
            &["--host", "--invite", "127.0.0.1:7800", relay],
            &["--host", "--invite", "--relay=relay.example.com:7800"],
            &["--serve", "--invite", relay],
            &["--join", "--code", invite, "127.0.0.1:7800"],
            &["--join", "--code", invite, "--relay=relay.example.com:7800"],
            &["--connect", "--code", invite, relay],
        ] {
            let why = parse_strs(bad).unwrap_err();
            assert!(!why.to_string().contains(invite));
        }
        let restarted = again(["--host", "--invite", relay].map(OsString::from));
        assert_eq!(restarted, [relay, "--restarted"]);
    }

    #[test]
    fn parses_shared_flags_in_both_forms() {
        let args = parse_strs(&[
            "--headless",
            "--frames",
            "60",
            "--gpu=AMD Radeon",
            "--vsync",
        ])
        .unwrap()
        .unwrap();
        assert!(args.headless);
        assert!(args.vsync);
        assert_eq!(args.frames, Some(60));
        assert_eq!(args.gpu.as_deref(), Some("AMD Radeon"));
        assert_eq!(
            parse_strs(&["--frames=60"]).unwrap().unwrap().frames,
            Some(60)
        );
        assert_eq!(args.size, None);
        assert_eq!(args.max_fps, None);
        for args in [&["--max-fps", "60"][..], &["--max-fps=60"]] {
            let max_fps = parse_strs(args).unwrap().unwrap().max_fps;
            assert_eq!(max_fps, NonZeroU32::new(60), "{args:?}");
        }
        assert_eq!(args.render_scale, None);
        for (args, scale) in [
            (&["--render-scale", "0.5"][..], 0.5),
            (&["--render-scale=0.25"], 0.25),
            (&["--headless", "--render-scale", "1"], 1.0),
        ] {
            let parsed = parse_strs(args).unwrap().unwrap().render_scale;
            assert_eq!(parsed, Some(scale), "{args:?}");
        }
        for (size, expected) in [("320x180", [320, 180]), ("1x8192", [1, 8192])] {
            let args = parse_strs(&["--headless", "--size", size]);
            assert_eq!(args.unwrap().unwrap().size, Some(expected), "{size}");
        }
        // One thread per CPU, except the render thread's CPU.
        let cpus = std::thread::available_parallelism().unwrap().get();
        assert_eq!(
            parse_strs(&[]).unwrap().unwrap().threads.get(),
            cpus.saturating_sub(1).max(1)
        );
        for args in [&["--threads", "3"][..], &["--threads=3"]] {
            assert_eq!(parse_strs(args).unwrap().unwrap().threads.get(), 3);
        }
        // The last frame of a counted run may be captured.
        for args in [
            &["--capture", "3"][..],
            &["--capture=3"],
            &["--frames=3", "--capture=3"],
        ] {
            let capture = parse_strs(args).unwrap().unwrap().capture;
            assert_eq!(capture, NonZeroU64::new(3), "{args:?}");
        }
        // A replay takes any thread count, because ticks run the same on any count.
        let args = parse_strs(&["--replay", "run.recording", "--threads", "1"]);
        assert_eq!(args.unwrap().unwrap().threads, NonZeroUsize::MIN);
        let args = parse_strs(&["--record=run.recording", "--headless"])
            .unwrap()
            .unwrap();
        assert_eq!(args.record, Some(PathBuf::from("run.recording")));
        assert!(args.api);
        assert!(!args.real_time);
        let paced = parse_strs(&["--headless", "--real-time"]).unwrap().unwrap();
        assert!(paced.headless && paced.real_time);
        let paced = parse_strs(&["--headless", "--real-time", "--frames", "60"]);
        assert_eq!(paced.unwrap().unwrap().frames, Some(60));
        // Peers too.
        for peer in [
            &["--host", "0.0.0.0:7700"][..],
            &[
                "--join",
                "127.0.0.1:7700",
                "--code",
                "7KQ2-9XMB-4TZD-P0WH-3RNA",
            ],
        ] {
            let paced = parse_strs(&[&["--headless", "--real-time"][..], peer].concat());
            let paced = paced.unwrap().unwrap();
            assert!(paced.real_time && paced.net.is_some(), "{peer:?}");
        }
        assert!(!parse_strs(&["--no-api"]).unwrap().unwrap().api);
        assert!(!parse_strs(&["--no-system"]).unwrap().unwrap().system);
        // An embedded run publishes through the API, which only development builds serve.
        let embedded = parse_strs(&["--embedded"]).map(|args| args.unwrap().embedded);
        let expected = if cfg!(feature = "dev") {
            Ok(true)
        } else {
            Err("engine.args")
        };
        assert_eq!(embedded.map_err(|error| error.code().as_str()), expected);
        // A stopped start needs the API too, because only the API plays. That holds with the
        // snapshot `gg run` gives as well.
        let stopped = parse_strs(&["--stopped", "--restore", "a.snapshot"]);
        let stopped = stopped.map(|args| args.unwrap().stopped);
        assert_eq!(stopped.map_err(|error| error.code().as_str()), expected);
        // A paused start needs the API too, recorded or not, because only the API resumes.
        let paused = parse_strs(&["--paused", "--record", "run.recording"]);
        let paused = paused.map(|args| args.unwrap().paused);
        assert_eq!(paused.map_err(|error| error.code().as_str()), expected);
        // The last snapshot wins.
        let args = parse_strs(&["--restore", "a.snapshot", "--restore=b.snapshot"]);
        let restore = args.unwrap().unwrap().restore;
        assert_eq!(restore, Some(PathBuf::from("b.snapshot")));
        // `gg run` gives every game `--supervised`, a replay too. A replay still ends at its end.
        assert!(!parse_strs(&[]).unwrap().unwrap().supervised);
        for args in [
            &["--supervised"][..],
            &["--headless", "--supervised"],
            &["--replay", "run.recording", "--supervised"],
        ] {
            assert!(parse_strs(args).unwrap().unwrap().supervised, "{args:?}");
        }
        let host = parse_strs(&["--host", "0.0.0.0:7700"]).unwrap().unwrap();
        assert_eq!(host.net, Some(Net::Host(Listen::at("0.0.0.0:7700"))));
        // A host makes a key, and so a code, unless `--key` keeps one; a joiner's code is read as
        // written.
        assert_eq!((host.code, host.key), (None, None));
        let code = "7KQ2-9XMB-4TZD-P0WH-3RNA".parse::<JoinCode>().unwrap();
        let join = ["--join=127.0.0.1:7700", "--restore", "a.snapshot", "--code"];
        for given in ["7KQ2-9XMB-4TZD-P0WH-3RNA", "7kq2 9xmb 4tzd p0wh 3rna"] {
            let join = parse_strs(&[&join[..], &[given]].concat())
                .unwrap()
                .unwrap();
            let endpoint = Endpoint::Address("127.0.0.1:7700".to_owned());
            assert_eq!(join.net, Some(Net::Join(endpoint)));
            assert_eq!(join.code, Some(code));
        }
        // `--key` names its file, or alone the one beside the game's settings. The file is left
        // out before another flag, like a session flag's address.
        for (args, key) in [
            (
                &["--serve", "0.0.0.0:7700", "--key", "server.key"][..],
                KeyFile::At("server.key".into()),
            ),
            (
                &["--key=a.key", "--host", "--relay", "r:1"],
                KeyFile::At("a.key".into()),
            ),
            (
                &["--serve", "0.0.0.0:7700", "--key"],
                KeyFile::BesideSettings,
            ),
            (
                &["--key", "--host", "0.0.0.0:7700"],
                KeyFile::BesideSettings,
            ),
            (
                &["--connect", "127.0.0.1:7700", "--key", "server.key"],
                KeyFile::At("server.key".into()),
            ),
        ] {
            let parsed = parse_strs(args).unwrap().unwrap();
            assert_eq!(parsed.key, Some(key), "{args:?}");
        }
        let beside = KeyFile::BesideSettings.path(Some(PathBuf::from("game")));
        assert_eq!(beside.unwrap(), PathBuf::from("game").join(KEY_FILE));
        let nowhere = KeyFile::BesideSettings.path(None).unwrap_err();
        assert_eq!(nowhere.code(), "net.key");
        // A joiner or client given no `--code` or `--key` takes `GG_CODE`'s code. `--code` and
        // `--key` win, and a host's or a single player's run ignores `GG_CODE`. A bad code isn't
        // echoed.
        let var = |args: &[&str], var: &str| {
            parse_with(
                args.iter().map(OsString::from),
                Some(OsString::from(var)),
                true,
            )
        };
        let join = ["--join", "127.0.0.1:7700"];
        let joined = var(&join, "7kq2 9xmb 4tzd p0wh 3rna").unwrap().unwrap();
        assert_eq!(joined.code, Some(code));
        let other = "0000-0000-0000-7700-0000";
        let given = var(
            &[&join[..], &["--code", other]].concat(),
            "7KQ2-9XMB-4TZD-P0WH-3RNA",
        );
        assert_eq!(given.unwrap().unwrap().code, other.parse().ok());
        let keyed = var(&[&join[..], &["--key", "a.key"]].concat(), "not a code");
        assert_eq!(keyed.unwrap().unwrap().code, None);
        for unread in [&["--headless"][..], &["--serve", "0.0.0.0:7700"]] {
            let parsed = var(unread, "not a code").unwrap().unwrap();
            assert_eq!(parsed.code, None, "{unread:?}");
        }
        let short = "ABCD-EFGH-JKMN-PQRS-TVW";
        let error = var(&join, short).expect_err("a code too short").to_string();
        assert!(
            error.contains("`GG_CODE`") && !error.contains(short),
            "{error}"
        );
        // Either peer predicts, over a link.
        let args = [
            "--join",
            "127.0.0.1:7700",
            "--code",
            "7KQ2-9XMB-4TZD-P0WH-3RNA",
            "--rollback",
            "--link=100,20,2.5",
        ];
        let join = parse_strs(&args).unwrap().unwrap();
        assert!(join.rollback);
        let link = Conditions {
            latency: Duration::from_millis(100),
            jitter: Duration::from_millis(20),
            loss: 0.025,
        };
        assert_eq!(join.link, Some(link));
        let host = parse_strs(&["--host", "0.0.0.0:7700"]).unwrap().unwrap();
        assert_eq!((host.rollback, host.link), (false, None));
        // A server and its client each have a link.
        let serve = parse_strs(&["--serve", "0.0.0.0:7700", "--link", "100,20,5"]);
        let serve = serve.unwrap().unwrap();
        assert_eq!(serve.net, Some(Net::Serve(Listen::at("0.0.0.0:7700"))));
        assert!(serve.link.is_some());
        let connect = parse_strs(&[
            "--connect=127.0.0.1:7700",
            "--code=7KQ2-9XMB-4TZD-P0WH-3RNA",
            "--headless",
            "--link=100,20,5",
        ]);
        let connect = connect.unwrap().unwrap();
        let endpoint = Endpoint::Address("127.0.0.1:7700".to_owned());
        assert_eq!(connect.net, Some(Net::Connect(endpoint)));
        assert!(connect.headless && connect.link.is_some());
        assert!(!parse_strs(&[]).unwrap().unwrap().sync_test);
        for args in [
            &["--sync-test"][..],
            &["--replay", "run.recording", "--sync-test"],
        ] {
            assert!(parse_strs(args).unwrap().unwrap().sync_test, "{args:?}");
        }
        for (dump, at) in [("attach", Dump::Attach), ("300", Dump::Tick(300))] {
            let args = parse_strs(&["--replay", "run.recording", "--dump", dump]);
            let args = args.unwrap().unwrap();
            assert_eq!(args.replay, Some(PathBuf::from("run.recording")));
            assert_eq!(args.dump, Some(at));
        }
    }

    #[test]
    fn a_replay_refuses_the_flags_of_a_run() {
        for flag in NOT_REPLAYED {
            let value = match flag {
                "--size" => "320x180",
                "--relays" => "EU=tls://eu:7800",
                _ => "1",
            };
            let args = ["--replay", "run.recording", flag, value];
            let takes_value = [
                "--frames",
                "--size",
                "--capture",
                "--gpu",
                "--max-fps",
                "--render-scale",
                "--record",
                "--restore",
                "--host",
                "--join",
                "--serve",
                "--connect",
                "--relay",
                "--relays",
                "--relay-host-cert",
                "--relay-host-key",
                "--code",
                "--mods",
            ]
            .contains(&flag);
            let refused = if takes_value { &args[..] } else { &args[..3] };
            let error = parse_strs(refused).unwrap_err();
            assert_eq!(error.code(), "engine.args", "{flag}: {error}");
            assert!(error.to_string().contains(&format!("`{flag}`")), "{error}");
        }
    }

    #[test]
    fn a_regional_guest_uses_the_hosts_tag_and_keeps_the_code_private() {
        let list = "--relays=EU=tls://eu:7800,NA=tls://[::1]:7801";
        let host = parse_strs(&["--host", "--invite", list]).unwrap().unwrap();
        assert!(matches!(host.routing, Some(Routing::Choose(_))));
        let invite = "na:1234-ABCD-EFGH";
        let flags = ["--join", list];
        let guest = parse_with(flags.map(OsString::from), Some(invite.into()), true)
            .unwrap()
            .unwrap();
        assert_eq!(guest.code, Some("1234-ABCD-EFGH".parse().unwrap()));
        assert_eq!(
            guest.net,
            Some(Net::Join(Endpoint::Relay("tls://[::1]:7801".into())))
        );
        assert_eq!(guest.routing, Some(Routing::Follow("NA".into())));
        assert!(!format!("{guest:?}").contains("ABCD"));
        let full = "EU:7KQ2-9XMB-4TZD-P0WH-3RNA";
        let client = parse_strs(&["--code", full, "--connect", list])
            .unwrap()
            .unwrap();
        assert_eq!(
            client.net,
            Some(Net::Connect(Endpoint::Relay("tls://eu:7800".into())))
        );
        assert!(parse_strs(&["--serve", list]).is_ok());
        let restart = again(["--join", "--code", invite, list].map(OsString::from));
        assert_eq!(restart, ["--restarted"]);
        for flags in [
            &["--join", list, "--code", "XX:1234-ABCD-EFGH"][..],
            &["--join", list, "--code", "1234-ABCD-EFGH"],
            &["--join", list, "--code", "EU:1234-ABCD"],
            &["--join", "--relay=tls://other:1", "--code", invite],
            &["--connect", list, "--code", invite],
            &["--host", list, "--key"],
            &[
                "--host",
                list,
                "--relay-host-cert",
                "cert",
                "--relay-host-key",
                "key",
            ],
            &["--host", list, "--relay=tls://other:1"],
            &["--host", "0.0.0.0:7700", list],
            &["--host", list, list],
            &[list],
        ] {
            let error = parse_strs(flags).unwrap_err();
            assert!(!error.to_string().contains("ABCD"));
        }
    }

    #[test]
    fn regional_lists_are_bounded_and_require_distinct_tls_relays() {
        for list in [
            "",
            "a=tls://a:1,",
            "a=tls://a:1,b=b:2",
            "a=tls://a:1,A=tls://b:2",
            "a=tls://a:1,b=tls://A:01",
            "a=tls://[::1]:1,b=tls://[0:0:0:0:0:0:0:1]:1",
            "west=tls://w:1",
            "a=tls://a:0",
            "a=tls://a:1,b=tls://b:1,c=tls://c:1,d=tls://d:1,e=tls://e:1,f=tls://f:1,g=tls://g:1,h=tls://h:1,i=tls://i:1",
        ] {
            assert!(parse_strs(&["--host", "--relays", list]).is_err(), "{list}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_local_relay_never_logs_its_pin_or_falls_back_when_it_is_invalid() {
        let address = "tls://127.0.0.1:7800";
        let relay = RelayAddress::local(address.into(), "invalid leaf".into());
        let listen = Listen::through(relay.clone());
        assert!(!format!("{listen:?}").contains("invalid leaf"));
        assert_eq!(relay.to_string(), address);
        assert!(listen.relay.unwrap().endpoint().is_err());
        assert!(relay.endpoint().is_err());
        let malformed = RelayAddress::from("tls://user:secret@127.0.0.1:7800");
        assert!(!format!("{malformed} {malformed:?}").contains("secret"));
    }

    /// `--relay` with each session flag.
    ///
    /// A host or server meets at the relay only, or with an address too. The address is left out
    /// before another flag. A joiner or client meets only through the relay.
    #[test]
    fn a_session_meets_through_a_relay() {
        let relay = Some(RelayAddress::from("relay.example.com:7800"));
        let tls = "tls://relay.example.com:7800";
        let ui = parse_strs(&["--relay", tls]).unwrap().unwrap();
        assert_eq!(ui.relay.as_deref(), Some(tls));
        let key = ["--key", "game.key"];
        for (args, net) in [
            (
                &["--host", "--relay", "relay.example.com:7800"][..],
                Net::Host(Listen {
                    address: None,
                    relay: relay.clone(),
                    identity: None,
                }),
            ),
            (
                &["--relay=relay.example.com:7800", "--serve", "0.0.0.0:7700"],
                Net::Serve(Listen {
                    address: Some("0.0.0.0:7700".to_owned()),
                    relay: relay.clone(),
                    identity: None,
                }),
            ),
            (
                &["--join", "--relay", "relay.example.com:7800", "--rollback"],
                Net::Join(Endpoint::Relay("relay.example.com:7800".into())),
            ),
            (
                &["--host", "--relay", tls],
                Net::Host(Listen {
                    address: None,
                    relay: Some(tls.into()),
                    identity: None,
                }),
            ),
            (
                &["--join", "--relay", tls],
                Net::Join(Endpoint::Relay(tls.into())),
            ),
            (
                &[
                    "--connect",
                    "--relay",
                    "relay.example.com:7800",
                    "--headless",
                ],
                Net::Connect(Endpoint::Relay("relay.example.com:7800".into())),
            ),
        ] {
            let parsed = parse_strs(&[args, &key[..]].concat()).unwrap().unwrap();
            assert_eq!(parsed.net, Some(net), "{args:?}");
        }
        for args in [
            &["--relay", "relay.example.com:7800"][..],
            &["--host", "--relay"],
            &["--host", "--headless"],
            &[
                "--join",
                "127.0.0.1:7700",
                "--relay",
                "relay.example.com:7800",
            ],
            &[
                "--connect",
                "127.0.0.1:7700",
                "--relay",
                "relay.example.com:7800",
            ],
            &["--join", "--code", "7KQ2-9XMB-4TZD-P0WH-3RNA"],
            &["--serve", "--headless"],
        ] {
            let error = parse_strs(&[args, &key[..]].concat()).unwrap_err();
            assert_eq!(error.code(), "engine.args", "{args:?}: {error}");
        }
    }

    #[test]
    fn only_an_explicit_host_or_server_can_use_credentials_at_one_tls_relay() {
        let files = ["--relay-host-key=host.key", "--relay-host-cert", "host.pem"];
        let tls = "--relay=tls://relay.example.com:7800";
        for end in ["--host", "--serve"] {
            let args = [&files[..], &[end, "0.0.0.0:7700", tls, "--key"]].concat();
            let parsed = parse_strs(&args).unwrap().unwrap();
            assert_eq!(parsed.key, Some(KeyFile::BesideSettings));
            let Some(Net::Host(at) | Net::Serve(at)) = parsed.net else {
                panic!("a host or server");
            };
            let identity = at.identity.unwrap();
            assert_eq!(identity.cert, PathBuf::from("host.pem"));
            assert_eq!(identity.key, PathBuf::from("host.key"));
        }
        for flags in [
            &[tls][..],
            &["--host", "127.0.0.1:0"],
            &["--host", "--relay=relay.example.com:7800"],
            &["--host", "--relay=tls://relay.example.com:0"],
            &["--join", tls, "--key"],
            &["--connect", tls, "--key"],
            &["--serve", "--relay=tls://other:1", tls],
            &["--host", tls, "--relay-host-key=other.key"],
            &["--host", tls, "--relay-host-cert=other.pem"],
        ] {
            let args = [flags, &files].concat();
            assert!(parse_strs(&args).is_err(), "{args:?}");
        }
        for flags in [
            &files[..1],
            &files[1..],
            &["--relay-host-cert=", "--relay-host-key=host.key"],
            &["--relay-host-key=", "--relay-host-cert=host.pem"],
            &["--relay-host-key", "--relay-host-cert", "host.pem"],
        ] {
            let args = [flags, &["--serve", tls]].concat();
            assert!(parse_strs(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn help_stops_parsing() {
        assert_eq!(parse_strs(&["--help", "--bogus"]).unwrap(), None);
    }

    /// A build without `dev` ignores what it doesn't know, as launchers pass, keeping the names
    /// alone. It still refuses a known flag's bad value.
    #[test]
    fn a_lenient_parse_ignores_unknown_arguments_keeping_no_values() {
        let lenient = |args: &[&str]| parse_with(args.iter().map(OsString::from), None, false);
        let args = [
            "-AUTH_LOGIN=unused",
            "-AUTH_PASSWORD",
            "secret",
            "--frames",
            "60",
            "-epicapp=Shards",
            "-psn_0_12345",
            "C:\\Games\\save.dat",
            "--bogus=1",
        ];
        let parsed = lenient(&args).unwrap().unwrap();
        assert_eq!(parsed.frames, Some(60));
        let names = [
            "-AUTH_LOGIN",
            "-AUTH_PASSWORD",
            "-epicapp",
            "-psn_0_12345",
            "--bogus",
        ];
        assert_eq!(parsed.ignored, (names.map(str::to_owned).to_vec(), 2));
        assert_eq!(parse_strs(&[]).unwrap().unwrap().ignored, (Vec::new(), 0));
        let error = lenient(&["-epicapp=Shards", "--frames", "sixty"]).unwrap_err();
        assert_eq!(error.code(), "engine.args");
        assert_eq!(
            parse_strs(&["-epicapp=Shards"]).unwrap_err().code(),
            "engine.args",
            "strict"
        );
    }

    #[test]
    fn rejects_bad_arguments_with_a_code() {
        for args in [
            &["--bogus"][..],
            &["--frames"],
            &["--frames", "sixty"],
            &["--capture"],
            &["--capture", "0"],
            &["--capture", "x"],
            &["--frames", "2", "--capture", "3"],
            &["--threads", "0"],
            &["--threads", "x"],
            &["--max-fps"],
            &["--max-fps", "0"],
            &["--max-fps", "-60"],
            &["--max-fps", "sixty"],
            &["--max-fps", "59.94"],
            &["--headless", "--max-fps", "60"],
            &["--embedded", "--max-fps", "60"],
            &["--render-scale"],
            &["--render-scale", "0.2"],
            &["--render-scale", "1.5"],
            &["--render-scale", "NaN"],
            &["--render-scale", "half"],
            &["--size", "320x180"],
            &["--embedded", "--size", "320x180"],
            &["--headless", "--size"],
            &["--headless", "--size", "320"],
            &["--headless", "--size", "0x180"],
            &["--headless", "--size", "320x8193"],
            &["--headless", "--size", "320x180x1"],
            &["--headless", "--size", "-320x180"],
            &["--headless=yes"],
            &["--supervised=yes"],
            &["--dump", "attach"],
            &["--replay", "run.recording", "--dump", "-1"],
            &["--replay", "run.recording", "--dump", "first"],
            &["--restore", "run.snapshot", "--record", "run.recording"],
            &["--host", "0.0.0.0:7700", "--join", "127.0.0.1:7700"],
            &["--join", "127.0.0.1:7700", "--record", "run.recording"],
            &["--host"],
            &["--embedded", "--headless"],
            &["--real-time"],
            &["--embedded", "--real-time"],
            &["--real-time=yes", "--headless"],
            &["--embedded", "--no-api"],
            &["--stopped", "--no-api"],
            &["--stopped", "--record", "run.recording"],
            &["--stopped", "--host", "0.0.0.0:7700"],
            &["--stopped", "--join", "127.0.0.1:7700"],
            &["--paused", "--no-api"],
            &["--paused", "--serve", "0.0.0.0:7700"],
            &["--rollback"],
            &["--link", "100,20,5"],
            &[
                "--host",
                "0.0.0.0:7700",
                "--rollback",
                "--record",
                "run.recording",
            ],
            &["--host", "0.0.0.0:7700", "--link", "100"],
            &["--host", "0.0.0.0:7700", "--link", "100,20"],
            &["--host", "0.0.0.0:7700", "--link", "100,20,5,1"],
            &["--host", "0.0.0.0:7700", "--link", "100,20,100"],
            &["--host", "0.0.0.0:7700", "--link", "100,20,-1"],
            &["--host", "0.0.0.0:7700", "--link", "100,-20,5"],
            &["--host", "0.0.0.0:7700", "--serve", "0.0.0.0:7701"],
            &["--serve", "0.0.0.0:7700", "--connect", "127.0.0.1:7700"],
            &["--serve"],
            &["--connect"],
            &["--serve", "0.0.0.0:7700", "--rollback"],
            &["--connect", "127.0.0.1:7700", "--rollback"],
            &["--serve", "0.0.0.0:7700", "--record", "run.recording"],
            &["--connect", "127.0.0.1:7700", "--record", "run.recording"],
            &["--serve", "0.0.0.0:7700", "--embedded"],
            &["--serve", "0.0.0.0:7700", "--capture", "3"],
            &["--serve", "0.0.0.0:7700", "--gpu", "amd"],
            &["--serve", "0.0.0.0:7700", "--vsync"],
            &["--serve", "0.0.0.0:7700", "--max-fps", "60"],
            &["--serve", "0.0.0.0:7700", "--render-scale", "0.5"],
            &["--serve", "0.0.0.0:7700", "--headless", "--size", "320x180"],
            &["--stopped", "--serve", "0.0.0.0:7700"],
            &["--stopped", "--connect", "127.0.0.1:7700"],
            // A joiner or client needs the code or its host's key, one. Only sessions take either.
            // A host's or server's code names its key, so it takes none. A code is 20 symbols.
            &["--join", "127.0.0.1:7700"],
            &["--connect", "127.0.0.1:7700"],
            &["--code", "7KQ2-9XMB-4TZD-P0WH-3RNA"],
            &["--key", "server.key"],
            &["--key"],
            &["--host", "0.0.0.0:7700", "--key="],
            &[
                "--host",
                "0.0.0.0:7700",
                "--code",
                "7KQ2-9XMB-4TZD-P0WH-3RNA",
            ],
            &[
                "--serve",
                "0.0.0.0:7700",
                "--code",
                "7KQ2-9XMB-4TZD-P0WH-3RNA",
            ],
            &["--join", "127.0.0.1:7700", "--code"],
            &["--join", "127.0.0.1:7700", "--code", "7KQ2-9XMB-4TZD-P0WH"],
            &[
                "--join",
                "127.0.0.1:7700",
                "--code",
                "7KQ2-9XMB-4TZD-P0WH-3RNU",
            ],
            &[
                "--connect",
                "127.0.0.1:7700",
                "--code",
                "7KQ2-9XMB-4TZD-P0WH-3RNA",
                "--key",
                "server.key",
            ],
        ] {
            let error = parse_strs(args).unwrap_err();
            assert_eq!(error.code(), "engine.args", "{args:?}: {error}");
        }
    }
}
