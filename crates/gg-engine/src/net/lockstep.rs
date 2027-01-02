//! A peer of a lockstep session, as [`net`](super) describes it.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::hash::{BuildHasher, RandomState};
use std::io::ErrorKind;
use std::mem;
#[cfg(test)]
use std::net::SocketAddr;
#[cfg(feature = "dev")]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use gg_core::{Error, Result};
use tracing::{debug, error, info, trace, warn};

#[cfg(doc)]
use super::handshake::Heard;
use super::handshake::{
    Accepted, Answer, Handshaken, Hangup, Looking, Warnings, connect, engine, hello,
    listen_with_invite, port_of,
};
#[cfg(doc)]
use super::link::Trip;
use super::link::{Link, Reads};
use super::secure::invite::Destination;
use super::{
    AHEAD, Clock, DELAY, FALLS, Given, Inputs, LEAST_DELAY, MAX_HELD, MAX_PACKET_TEXT, MAX_WORLD,
    MOST_DELAY, MOST_PACE, MOST_PREDICTED, Merged, Outside, PACE, PREDICTED, Played, Queued,
    REFUSED, ROLLBACK_DELAY, SessionPhase, Stalls, Ticket, Turn, input_bytes, optional, pack_world,
    read_batches, tick_of, unpack_world, write_inputs,
};
#[cfg(doc)]
use super::{Build, SessionStatus};
use crate::args::{Conditions, Endpoint, Net};
use crate::assets::Counts;
use crate::codes;
use crate::ecs::{Measured, WorldHash};
use crate::edits::{Done, Edit};
use crate::layer::Commands;
#[cfg(feature = "dev")]
use crate::layer::Passed;
use crate::player_input::PlayerInput;
use crate::recording::text::{self, Text};
use crate::reflect::Value;
use crate::{Context, Rewind, Tick, World};

/// The hello's first part: protocol and version, for a lockstep or rollback session.
///
/// Both peers' must match. A change to the lines or packets bumps it.
pub(super) const LOCKSTEP: &str = "gg-lockstep 16";
const ROLLBACK: &str = "gg-rollback 16";

/// Both peers need about half a round trip plus one tick before packets can time the link.
/// The first frame includes the joiner's time to answer. Never treat it as a packet sample.
fn opening_delay(trip: Duration) -> u64 {
    let ticks = trip.as_nanos().div_ceil(2 * Tick::DT.as_nanos());
    (ticks + 1).min(u128::from(MOST_DELAY)) as u64
}

/// Why both peers refuse a joiner's edit of a script or a scene file's text, its renewal, and its
/// scene file's save (`net.bad_command`).
///
/// Only the host watches files and renews, so a joiner sends none of these. A joiner's script
/// would otherwise run as its host's game code, which could write the host's saves file: lasting
/// damage that a friend mustn't do (ARCHITECTURE.md's Trust).
const HOSTS_ALONE: &str = "only the host sends scripts, scene files' texts and saves, and \
                           renewals, because only the host watches files";

/// Sorted tick-keyed map backed by a [`VecDeque`] so monotonic pushes, front pops, and front
/// trims allocate nothing in steady state.
pub(super) struct TickMap<T>(VecDeque<(u64, T)>);

impl<T> Default for TickMap<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<T> TickMap<T> {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self(VecDeque::with_capacity(capacity))
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[cfg(test)]
    pub(super) fn last_key_value(&self) -> Option<(&u64, &T)> {
        self.0.back().map(|(k, v)| (k, v))
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    /// Locates `tick`, checking the back and front first so monotonic access stays O(1).
    fn find(&self, tick: u64) -> std::result::Result<usize, usize> {
        let len = self.0.len();
        if len == 0 {
            return Err(0);
        }
        let back = self.0[len - 1].0;
        if tick > back {
            return Err(len);
        }
        if tick == back {
            return Ok(len - 1);
        }
        let front = self.0[0].0;
        if tick < front {
            return Err(0);
        }
        if tick == front {
            return Ok(0);
        }
        self.0.binary_search_by_key(&tick, |&(k, _)| k)
    }

    pub(super) fn contains_key(&self, tick: &u64) -> bool {
        self.find(*tick).is_ok()
    }

    pub(super) fn get(&self, tick: &u64) -> Option<&T> {
        let at = self.find(*tick).ok()?;
        Some(&self.0[at].1)
    }

    pub(super) fn get_mut(&mut self, tick: &u64) -> Option<&mut T> {
        let at = self.find(*tick).ok()?;
        Some(&mut self.0[at].1)
    }

    pub(super) fn insert(&mut self, tick: u64, value: T) -> Option<T> {
        match self.find(tick) {
            Ok(at) => Some(mem::replace(&mut self.0[at].1, value)),
            Err(at) if at == self.0.len() => {
                self.0.push_back((tick, value));
                None
            }
            Err(0) => {
                self.0.push_front((tick, value));
                None
            }
            Err(at) => {
                self.0.insert(at, (tick, value));
                None
            }
        }
    }

    pub(super) fn entry_or_default(&mut self, tick: u64) -> &mut T
    where
        T: Default,
    {
        match self.find(tick) {
            Ok(at) => &mut self.0[at].1,
            Err(at) if at == self.0.len() => {
                self.0.push_back((tick, T::default()));
                &mut self.0[at].1
            }
            Err(0) => {
                self.0.push_front((tick, T::default()));
                &mut self.0[0].1
            }
            Err(at) => {
                self.0.insert(at, (tick, T::default()));
                &mut self.0[at].1
            }
        }
    }

    pub(super) fn remove(&mut self, tick: &u64) -> Option<T> {
        let at = self.find(*tick).ok()?;
        if at == 0 {
            self.0.pop_front().map(|(_, v)| v)
        } else if at + 1 == self.0.len() {
            self.0.pop_back().map(|(_, v)| v)
        } else {
            self.0.remove(at).map(|(_, v)| v)
        }
    }

    pub(super) fn first_key_value(&self) -> Option<(&u64, &T)> {
        self.0.front().map(|(k, v)| (k, v))
    }

    pub(super) fn pop_first(&mut self) -> Option<(u64, T)> {
        self.0.pop_front()
    }

    /// Drops every entry before `cutoff` in place without allocating.
    pub(super) fn trim_before(&mut self, cutoff: u64) {
        while self.0.front().is_some_and(|&(tick, _)| tick < cutoff) {
            self.0.pop_front();
        }
    }

    pub(super) fn range_from(&self, start: u64) -> impl Iterator<Item = (&u64, &T)> {
        let from = match self.find(start) {
            Ok(at) | Err(at) => at,
        };
        self.0.range(from..).map(|(k, v)| (k, v))
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &T> {
        self.0.iter().map(|(_, v)| v)
    }

    pub(super) fn drain_values(&mut self) -> impl Iterator<Item = T> + '_ {
        self.0.drain(..).map(|(_, v)| v)
    }

    #[cfg(test)]
    pub(super) fn keys(&self) -> impl Iterator<Item = &u64> {
        self.0.iter().map(|(k, _)| k)
    }
}

impl<T> std::ops::Index<&u64> for TickMap<T> {
    type Output = T;

    fn index(&self, tick: &u64) -> &Self::Output {
        self.get(tick).expect("tick not present in TickMap")
    }
}

/// A copy of the world a peer keeps, and its room: the most that the worlds copied into its memory
/// measured ([`Lockstep::measure`]).
///
/// A copy keeps the memory of the largest world copied into it, so its room counts against the
/// copies' budgets ([`Lockstep::most_copied`]) whatever it holds now.
pub(super) struct Copied {
    pub(super) world: World,
    pub(super) room: u64,
}

/// A tick run on predicted inputs: the world as it started, and what its runs played.
///
/// Rollback reruns the tick if the real inputs hold something. A rerun doesn't play that again.
/// `bytes` is what the start measured, and `ring` whether it kept a `Rewind`'s ring then.
pub(super) struct Predicted {
    pub(super) start: Copied,
    bytes: u64,
    ring: bool,
    played: Played,
}

impl Predicted {
    /// What it counts against [`Lockstep::most_predicted`]: its room, and what it measured once
    /// more while it shares a `Rewind`'s ring.
    ///
    /// The ring's copies it shares stay alive while it does, though the world's ring replaces one
    /// each tick ([`step_rewind`](crate::step_rewind)). So each start keeps about one more world.
    fn counted(&self) -> u64 {
        let pinned = if self.ring { self.bytes } else { 0 };
        self.start.room.saturating_add(pinned)
    }

    /// Its start, to reuse as a spare. It lets go of the rewind ring
    /// ([`release`](crate::rewind::release)), so a spare keeps alive none of the ring's copies that
    /// later ticks replace.
    fn spare(mut self) -> Copied {
        crate::rewind::release(&mut self.start.world);
        self.start
    }
}

/// How a peer finds the other.
///
/// - The host: by connections its listener accepts and its relay pairs it with.
/// - The joiner: by connecting to the host's address, or to its room at the relay by the session's
///   code. It connects again each time it loses the host.
pub(super) enum Find {
    Host(Accepted),
    Join {
        endpoint: Endpoint,
        code: Destination,
        connecting: Option<Receiver<Handshaken>>,
        looking: Looking,
    },
}

impl Find {
    pub(super) fn again(&mut self) {
        if let Self::Join {
            endpoint,
            code,
            connecting,
            looking,
        } = self
        {
            let host = "the lockstep host";
            *connecting = Some(connect(
                endpoint.clone(),
                host,
                REFUSED,
                code.clone(),
                looking,
            ));
        }
    }

    fn heard(&self) -> Answer {
        match self {
            Self::Host(accepted) => accepted.heard.get(),
            Self::Join { looking, .. } => looking.heard.get(),
        }
    }
}

pub(crate) struct Lockstep {
    pub(super) find: Find,
    /// Where the host listens, for tests.
    #[cfg(test)]
    pub(super) listening: Option<SocketAddr>,
    /// The session code or invitation shown in [`SessionStatus`].
    ///
    /// It's the session's key, so it's logged nowhere.
    pub(super) code: Arc<str>,
    /// The joiner's: why its host last refused it, until the host's world comes.
    refused: Option<Arc<str>>,
    /// The joiner's: whether its host's world has come. A link lost after that is its host lost.
    played: bool,
    pub(super) app: &'static str,
    /// The run's build ([`Build::name`]). Both peers' must match. A test's stands for another's.
    pub(super) build: String,
    /// The layers' names, from the bottom up. Both peers' must match.
    pub(super) layers: String,
    /// The mods' data as the hello names it ([`Session::name_data`](super::Session::name_data)).
    pub(super) data: String,
    pub(super) link: Option<Link>,
    /// What shuts the link's connection ([`Hangup`]). It drops after `link`, so the link's threads
    /// end whatever the other peer does.
    hangup: Option<Hangup>,
    /// The joiner's world as it comes: its tick, its text's bytes, and its packed lines so far.
    coming: Option<(u64, usize, String)>,
    /// Set while the host owes its joiner its world, as it joins or after a desync.
    pub(super) owed: bool,
    /// Set from a desync until the worlds are made the same again. Meanwhile hashes aren't
    /// compared.
    pub(super) parted: bool,
    /// How many ticks ahead this peer sends its inputs.
    ///
    /// `window` is the most it runs ahead of the other's inputs, on predictions (none for
    /// lockstep). A lockstep peer's delay and a rollback peer's window follow the link
    /// ([`follow_link`](Self::follow_link)).
    pub(super) delay: u64,
    pub(super) window: u64,
    /// The delays or windows needed in the last [`FALLS`], as a sliding-window maximum.
    ///
    /// Each comes with when it was needed. Each is less than those before it, so the first is the
    /// most. There are at most 15, one per value.
    needs: VecDeque<(Instant, u64)>,
    /// The least and most delay or window this peer has had with the other there.
    ///
    /// `waits` counts ticks that waited for the other's inputs, and `waited` is the last such tick.
    /// `stalls` holds the stalls. `net.delay` logs them all at the end.
    ranged: Option<[u64; 2]>,
    /// Input delay summed over ticks started with a peer, independent of the prediction window.
    delay_ticks: u64,
    joined_ticks: u64,
    pub(super) waits: u64,
    waited: Option<u64>,
    pub(super) stalls: Stalls,
    /// What `--link` has the link do, and its random state.
    pub(super) conditions: Option<Conditions>,
    pub(super) random: u64,
    /// What the peer and its link read the time from.
    pub(super) clock: Clock,
    /// The next tick this peer runs, as its packets tell the other.
    next: u64,
    /// The first tick this peer hasn't made its inputs for. Those before have gone out.
    ///
    /// While its delay falls, `held` is a tick's inputs held back to go out with the next tick's.
    pub(super) tagged: u64,
    pub(super) held: Option<Inputs>,
    /// This peer's inputs by tick, kept until the other has them and the tick has run on both
    /// peers'.
    pub(super) ours: TickMap<Inputs>,
    /// The other peer's, by tick, kept until the tick has run on them.
    ///
    /// `theirs_held` is the bytes they hold, at most `most_held`: [`MAX_HELD`], or less in a
    /// test. It counts what has come since they were last trimmed, so edits taken out of them
    /// still count until their tick goes.
    pub(super) theirs: TickMap<Inputs>,
    pub(super) theirs_held: usize,
    pub(super) most_held: usize,
    /// The tick from which the other peer's inputs are needed. Before it, they're empty.
    ///
    /// `None` while there's no other peer, and the host plays on alone.
    pub(super) from: Option<u64>,
    /// The first tick from `from` whose inputs from the other peer haven't come whole.
    ///
    /// `acked` is the first tick of this peer's inputs that the other hasn't said it has.
    pub(super) whole: u64,
    pub(super) acked: u64,
    /// The tick the worlds were last made the same at, as the host's came.
    ///
    /// Packets name it. So packets sent before it, which may come after, are dropped.
    since: u64,
    /// The ticks run on predicted inputs and not since on the real ones, by tick.
    pub(super) predicted: TickMap<Predicted>,
    /// How many times this peer rolled back, how many ticks it reran, and the most at once.
    pub(super) rolled: [u64; 3],
    buffer: Vec<u8>,
    /// What [`send_packets`](Self::send_packets) writes into: a packet's header, the packet, and a
    /// tick's lines.
    ///
    /// They're kept, so ticks allocate nothing for packets once packets as long have gone.
    sending: [String; 3],
    /// Reusable scratch buffers filled by [`Link::take_into`] each turn.
    taken_lines: Vec<String>,
    taken_packets: Vec<Vec<u8>>,
    /// What this peer offered since its last tick, an answered one with its ticket.
    ///
    /// It goes out with the next inputs.
    pub(super) offered: Vec<(Option<Ticket>, Outside)>,
    #[cfg(feature = "dev")]
    tickets: Ticket,
    /// What the edits and patches this peer offered did, by ticket, and the tick applied before.
    done: Vec<(Ticket, u64, Result<Done>)>,
    /// The edits this peer offered that change only a playing copy.
    #[cfg(feature = "dev")]
    copy_only: Vec<Ticket>,
    /// What became of this peer's edits past the playing copy, until [`passed`](Self::passed)
    /// gives it.
    #[cfg(feature = "dev")]
    passed: Vec<(Ticket, Passed)>,
    /// The world's hash after each tick, this peer's and the other's, until compared.
    pub(super) hashes: [TickMap<WorldHash>; 2],
    #[cfg(feature = "dev")]
    pub(super) history: super::desync::History,
    /// A copy of this peer's world after each tick not yet compared.
    ///
    /// With them, a desync names where the worlds parted. The joiner keeps its copy after the
    /// parting tick until its host's comes. `spares` are earlier copies, reused by these and by the
    /// predicted ticks'. They share no rewind ring.
    pub(super) worlds: TickMap<Copied>,
    pub(super) spares: Vec<Copied>,
    /// The budgets of the copies, by their rooms ([`Copied`]): the most bytes `worlds` hold
    /// together, and `predicted` ([`Predicted::counted`]). Each is [`MAX_WORLD`], or less in a
    /// test. Past `most_copied`, a tick keeps no copy to compare. Past `most_predicted`, a rollback
    /// peer predicts no further. The spares are freed past both together.
    ///
    /// `full` is whether each budget has been warned of on this link (`net.copies_full`).
    pub(super) most_copied: u64,
    pub(super) most_predicted: u64,
    full: [bool; 2],
    /// What measures of this peer's world keep between them ([`World::measure`]), and the latest
    /// measure ([`measure`](Self::measure)), with whether the world kept a `Rewind`'s ring then.
    measured: Measured,
    latest: (u64, bool),
    /// What a predicted start taken out of `predicted` for a while counts
    /// ([`Predicted::counted`]), so that [`spare`](Self::spare) counts it too: the next tick's
    /// start, while [`settle`](Self::settle) ends a tick from it.
    aside: u64,
    /// The joiner's: its host's world after the parting tick as it comes, its tick and lines so
    /// far.
    parting: Option<(u64, String)>,
    #[cfg(feature = "dev")]
    pub(super) patches: Patches,
    /// The host's: how many textures, models and fonts there were when it last told its joiner
    /// their names.
    ///
    /// The engine's white texture is among them.
    #[cfg(feature = "dev")]
    named: Counts,
    /// The joiner's: the names its host gave the textures it added, each with its path.
    ///
    /// They're kept until taken.
    #[cfg(feature = "dev")]
    pub(super) names: Vec<(Arc<str>, Arc<str>)>,
    /// Rate limit for `net.bad_command` warnings from refused peer edits and scenes.
    bad_commands: Warnings,
}

/// The patches `gg run` gave a peer since its process started.
///
/// Both peers get them alike and in the same order. Each is built from every edit since the build,
/// so a patch holds the patches before it.
#[cfg(feature = "dev")]
#[derive(Default)]
pub(super) struct Patches {
    /// Each patch, numbered from 1 by its place, until it applies.
    got: Vec<Option<Got>>,
    /// How many patches have applied, from the first. It gives the code the peer runs.
    pub(super) applied: usize,
    /// Each patch that's to apply, by number, with the tick it applies before.
    ///
    /// The host chooses the tick, and its joiner takes it. The tick is [`UNSENT`] until the host's
    /// inputs that carry the patch go out.
    pub(super) due: Vec<(usize, u64)>,
    /// The joiner's: how many patches its host had applied, as the host's world comes.
    hosts: usize,
}

/// A patch `gg run` gave, with its ticket. For a restart in place, also where its snapshot goes.
#[cfg(feature = "dev")]
struct Got {
    table: subsecond::JumpTable,
    ticket: Ticket,
    restart: Option<PathBuf>,
}

/// A restart in place that falls due before a tick ([`Lockstep::take_restart`]).
///
/// It holds the patch it applies, which holds every patch before it. It also holds its ticket, and
/// where its snapshot goes.
#[cfg(feature = "dev")]
pub(crate) struct DueRestart {
    pub(crate) table: subsecond::JumpTable,
    pub(crate) ticket: Ticket,
    pub(crate) snapshot: PathBuf,
}

/// The tick a host's patch applies before, until the inputs that carry it go out. No run reaches
/// it.
#[cfg(feature = "dev")]
pub(super) const UNSENT: u64 = u64::MAX;

impl Lockstep {
    /// Starts the session `net` says, as `given` names it.
    ///
    /// The session is for `app` of `build` ([`Build::name`]) with `layers` from the bottom up. The
    /// host listens with its key. The joiner tries to connect in the background until it does,
    /// refusing a host that doesn't hold the key the code names.
    ///
    /// Fails with `net.start` if the host can't listen at its address, or is given only a code.
    pub(crate) fn start(
        net: &Net,
        given: impl Into<Given>,
        app: &'static str,
        build: &str,
        layers: &[&str],
    ) -> Result<Self> {
        #[cfg(test)]
        let mut listening = None;
        let given = given.into();
        let code = given.code();
        let find = match net {
            Net::Host(at) => {
                let (key, invite) = match given {
                    Given::Key(key) => (key, None),
                    Given::Offer(key, invite) => (key, Some(invite)),
                    _ => return Err(Error::new(codes::NET_START, super::KEYLESS)),
                };
                let (find, at) = listen_with_invite(at, "a lockstep peer", key, invite)?;
                #[cfg(test)]
                {
                    listening = at;
                }
                match at {
                    Some(at) => info!(address = %at, "Hosting a lockstep session"),
                    None => info!("Hosting a lockstep session at its relay alone"),
                }
                Find::Host(find)
            }
            Net::Join(endpoint) => Find::Join {
                endpoint: endpoint.clone(),
                code: code.into(),
                connecting: None,
                looking: Looking::default(),
            },
            Net::Serve(_) | Net::Connect(_) => {
                unreachable!(
                    "a server's session and a client's start as `Session::start` starts them"
                )
            }
        };
        let host = matches!(find, Find::Host(_));
        Ok(Self {
            find,
            #[cfg(test)]
            listening,
            code: code.to_string().into(),
            refused: None,
            played: false,
            app,
            build: build.to_owned(),
            layers: layers.join(" "),
            data: "-".to_owned(),
            link: None,
            hangup: None,
            coming: None,
            owed: false,
            parted: false,
            delay: DELAY,
            window: 0,
            needs: VecDeque::with_capacity((MOST_DELAY - LEAST_DELAY + 1) as usize),
            ranged: None,
            delay_ticks: 0,
            joined_ticks: 0,
            waits: 0,
            waited: None,
            stalls: Stalls::default(),
            conditions: None,
            random: 0,
            clock: Clock::default(),
            next: 0,
            tagged: 0,
            held: None,
            ours: TickMap::with_capacity(AHEAD as usize),
            theirs: TickMap::with_capacity(AHEAD as usize),
            theirs_held: 0,
            most_held: MAX_HELD,
            from: (!host).then_some(0),
            whole: 0,
            acked: 0,
            since: 0,
            predicted: TickMap::with_capacity(MOST_PREDICTED as usize + 1),
            rolled: [0; 3],
            buffer: vec![0; 1 << 16],
            sending: [
                String::with_capacity(64),
                String::with_capacity(MAX_PACKET_TEXT),
                String::with_capacity(128),
            ],
            taken_lines: Vec::with_capacity(16),
            taken_packets: Vec::with_capacity(16),
            offered: Vec::new(),
            #[cfg(feature = "dev")]
            copy_only: Vec::new(),
            #[cfg(feature = "dev")]
            passed: Vec::new(),
            #[cfg(feature = "dev")]
            tickets: 0,
            done: Vec::new(),
            hashes: [
                TickMap::with_capacity(AHEAD as usize),
                TickMap::with_capacity(AHEAD as usize),
            ],
            #[cfg(feature = "dev")]
            history: super::desync::History::default(),
            worlds: TickMap::with_capacity(super::desync::MOST_WORLDS),
            spares: Vec::with_capacity(super::desync::MOST_WORLDS + MOST_PREDICTED as usize),
            most_copied: MAX_WORLD as u64,
            most_predicted: MAX_WORLD as u64,
            full: [false; 2],
            measured: Measured::default(),
            latest: (0, false),
            aside: 0,
            parting: None,
            #[cfg(feature = "dev")]
            patches: Patches::default(),
            #[cfg(feature = "dev")]
            named: (0, 0, 0, 0),
            #[cfg(feature = "dev")]
            names: Vec::new(),
            bad_commands: Warnings::default(),
        })
    }

    /// Has the peer predict the other's inputs, like a rollback session's peers do (`--rollback`).
    ///
    /// Call it before the peer's first turn.
    pub(crate) fn predict(&mut self) {
        self.delay = ROLLBACK_DELAY;
        self.window = PREDICTED;
    }

    /// Whether the peer predicts the other's inputs, like a rollback session's peer.
    #[cfg(feature = "dev")]
    pub(crate) fn predicts(&self) -> bool {
        self.window > 0
    }

    /// Has the link treat what comes like `conditions` say (`--link`).
    pub(crate) fn condition(&mut self, conditions: Conditions) {
        self.conditions = Some(conditions);
        self.random = RandomState::new().hash_one(0);
    }

    pub(super) fn protocol(&self) -> &'static str {
        if self.window > 0 { ROLLBACK } else { LOCKSTEP }
    }

    pub(crate) fn app(&self) -> &'static str {
        self.app
    }

    /// 0 for the host, 1 for the joiner.
    pub(crate) fn player(&self) -> u8 {
        match self.find {
            Find::Host(_) => 0,
            Find::Join { .. } => 1,
        }
    }

    pub(crate) fn hosts(&self) -> bool {
        self.player() == 0
    }

    /// Whether the other peer has this one's world, or was sent it.
    #[cfg(feature = "dev")]
    pub(crate) fn shares_world(&self) -> bool {
        !self.hosts() || self.from.is_some()
    }

    /// The peer's numbers for the Network overlay.
    #[cfg(feature = "dev")]
    pub(super) fn stats(&self) -> super::NetStats {
        use super::{NetRole, NetStats};
        let trip = self.link.as_ref().and_then(Link::trip);
        NetStats {
            role: if self.hosts() {
                NetRole::Host
            } else {
                NetRole::Joiner
            },
            trip: trip.map(|(mean, _)| mean),
            deviation: trip.map(|(_, deviation)| deviation),
            delay: Some(self.delay),
            window: self.window,
            waits: self.waits,
            rolled: self.rolled,
            bytes: self.link.as_ref().map_or([0; 2], Link::bytes),
            links: usize::from(self.link.is_some()),
        }
    }

    pub(super) fn inviting(&self) -> bool {
        matches!(&self.find, Find::Host(host)
            if host.offer.as_ref().is_some_and(|offer| offer.available())
                && matches!(host.heard.get(), Answer::Hosted))
    }

    /// Where the session stands for this peer ([`SessionPhase`]).
    pub(super) fn phase(&self) -> SessionPhase {
        let heard = self.find.heard();
        if self.hosts() {
            return match (&self.link, heard) {
                (Some(_), _) => SessionPhase::Playing,
                (None, Answer::Expired(why)) => SessionPhase::Refused { why },
                (None, Answer::Unreachable(why)) => SessionPhase::Unreachable { why },
                (None, _) => SessionPhase::Waiting,
            };
        }
        if self.link.is_some() && !self.waiting() {
            return SessionPhase::Playing;
        }
        if let Some(why) = &self.refused {
            return SessionPhase::Refused { why: why.clone() };
        }
        if self.link.is_some() {
            return SessionPhase::Joining;
        }
        if self.played {
            return SessionPhase::Lost;
        }
        match heard {
            Answer::Unhosted => SessionPhase::Unhosted,
            Answer::Expired(why) => SessionPhase::Refused { why },
            Answer::Unreachable(why) => SessionPhase::Unreachable { why },
            Answer::Nothing | Answer::Hosted => SessionPhase::Joining,
        }
    }

    /// Whether the peer has no world to run.
    ///
    /// That's a joiner without the host's world yet, or whose host is sending it again.
    pub(crate) fn waiting(&self) -> bool {
        !self.hosts()
            && (self.coming.is_some() || !self.link.as_ref().is_some_and(|link| link.joined))
    }

    /// Runs the peer's turn between ticks, as a frame starts. `next` is the next tick to run.
    ///
    /// Takes the lines, packets and connections that came (`--link` holds them until due). Returns
    /// what the peer must do: send its world, if the host owes one, or restore the host's, if the
    /// joiner has one whole. Retries pending inputs a tick after the last packet, even while
    /// waiting for the other peer. Logs a connection lost, a peer refused and a desync.
    pub(crate) fn turn(&mut self, next: u64) -> Turn {
        let now = self.clock.now();
        self.next = next;
        let mut taken_lines = mem::take(&mut self.taken_lines);
        let mut taken_packets = mem::take(&mut self.taken_packets);
        taken_lines.clear();
        taken_packets.clear();
        let lost = match &mut self.link {
            Some(link) => link.take_into(
                &mut self.buffer,
                self.conditions,
                &mut self.random,
                now,
                &mut taken_lines,
                &mut taken_packets,
            ),
            None => None,
        };
        let mut turn = Turn::None;
        for line in &taken_lines {
            if let Some(world) = self.read(line) {
                turn = Turn::Restore(world);
            }
            if self.link.is_none() {
                break;
            }
        }
        for packet in &taken_packets {
            if self.link.is_none() {
                break;
            }
            self.read_packet(packet, now);
        }
        if let Some(link) = &mut self.link {
            link.recycle_packets(&mut taken_packets);
            link.took(self.window == 0);
        } else {
            taken_packets.clear();
        }
        taken_lines.clear();
        self.taken_lines = taken_lines;
        self.taken_packets = taken_packets;
        if let Some(why) = lost
            && self.link.is_some()
        {
            self.lose(&why);
        }
        // After the link's lines, so the host has seen the close. Then a reconnecting joiner finds
        // the host's place free.
        self.find_peer();
        let sent = self.link.as_ref().and_then(|link| link.sent);
        if sent.is_some_and(|sent| now.saturating_duration_since(sent) >= Tick::DT) {
            self.send_packets();
        }
        if matches!(turn, Turn::None) && self.owed && self.link.is_some() && !self.patch_in_flight()
        {
            turn = Turn::Send;
        }
        turn
    }

    /// Whether the host has announced a patch to the connected joiner that hasn't applied here yet.
    ///
    /// Deferring a resync until the host applies that patch keeps the resync world from rolling
    /// the joiner back onto an earlier code version.
    pub(super) fn patch_in_flight(&self) -> bool {
        #[cfg(feature = "dev")]
        {
            self.from.is_some()
                && self
                    .patches
                    .due
                    .iter()
                    .any(|&(number, at)| at != UNSENT && number > self.patches.applied)
        }
        #[cfg(not(feature = "dev"))]
        {
            false
        }
    }

    /// Takes a connection whose handshake held, and logs one whose handshake didn't.
    ///
    /// A refused joiner tries again after [`REFUSED`] ([`Find::again`]). Each link is made with its
    /// [`Hangup`]. Where it can't be, such as with no descriptors left, the connection is dropped
    /// with `net.link`, and a joiner connects again.
    fn find_peer(&mut self) {
        let made = match &mut self.find {
            Find::Host(accepted) => {
                while let Some(handshaken) = accepted.handshaken() {
                    let shaken = match handshaken {
                        Ok(shaken) => shaken,
                        Err(why) => {
                            if let Some(unlogged) = accepted.refused() {
                                warn!(
                                    code = codes::NET_REFUSED.as_str(),
                                    unlogged, "Refused a lockstep peer: {why}"
                                );
                            }
                            continue;
                        }
                    };
                    let linked = Hangup::of(&shaken.stream).and_then(|hangup| {
                        let link = Link::new(
                            shaken.stream,
                            shaken.first,
                            shaken.keys,
                            true,
                            shaken.relayed,
                            self.clock.clone(),
                            Reads::PEER,
                            Some(accepted.bucket()),
                        )?;
                        Ok((link, hangup))
                    });
                    match linked {
                        Ok((link, hangup)) if self.link.is_none() => {
                            (self.link, self.hangup) = (Some(link), Some(hangup));
                        }
                        // A second joiner, refused before its hello. Its writing thread flushes
                        // the refusal, drains trailing bytes within a short cap, and shuts both
                        // sides so no threads outlast the link.
                        Ok((mut link, mut hangup)) => {
                            link.refuse("the session has its two players", &mut hangup);
                            drop(link);
                        }
                        Err(error) => warn!(
                            code = codes::NET_LINK.as_str(),
                            "Can't take a peer: {error}"
                        ),
                    }
                }
                return;
            }
            Find::Join { .. } if self.link.is_some() => return,
            Find::Join {
                endpoint,
                code,
                connecting,
                looking,
            } => {
                if connecting.is_none() && self.refused.is_some() && code.exhausted() {
                    return;
                }
                let made = connecting.get_or_insert_with(|| {
                    let host = "the lockstep host";
                    connect(
                        endpoint.clone(),
                        host,
                        Duration::ZERO,
                        code.clone(),
                        looking,
                    )
                });
                let Ok(handshaken) = made.try_recv() else {
                    return;
                };
                *connecting = None;
                match handshaken {
                    Ok(shaken) => (shaken, endpoint.clone()),
                    Err(why) => {
                        if code.exhausted() {
                            let why =
                                "Invitation expired or refused. Ask the host for a new invitation.";
                            error!(code = codes::NET_REFUSED.as_str(), "{why}");
                            self.refused = Some(why.into());
                            return;
                        }
                        let again = REFUSED.as_secs();
                        if why.kind() == ErrorKind::PermissionDenied {
                            error!(
                                code = codes::NET_NOT_HOST.as_str(),
                                "This peer refused the run that answered for the lockstep host: \
                                 {why}; it tries again in {again} s"
                            );
                        } else {
                            error!(
                                code = codes::NET_REFUSED.as_str(),
                                "The lockstep host refused this peer in the handshake: {why}; it \
                                 tries again in {again} s"
                            );
                        }
                        self.refused = Some(why.to_string().into());
                        self.find.again();
                        return;
                    }
                }
            }
        };
        let (shaken, endpoint) = made;
        let protocol = self.protocol();
        let (build, layers, data) = (&self.build, &self.layers, &self.data);
        let hello = |link: &Link| hello(protocol, self.app, build, layers, data, link.port());
        let linked = Hangup::of(&shaken.stream).and_then(|hangup| {
            let mut link = Link::new(
                shaken.stream,
                shaken.first,
                shaken.keys,
                false,
                shaken.relayed,
                self.clock.clone(),
                Reads::PEER,
                None,
            )?;
            link.send(hello(&link))?;
            Ok((link, hangup))
        });
        match linked {
            Ok((link, hangup)) => {
                match endpoint {
                    Endpoint::Address(address) => {
                        info!(address = %address, "Connected to the lockstep host");
                    }
                    Endpoint::Relay(relay) => {
                        info!(relay = %relay, "Connected to the lockstep host through its relay");
                    }
                }
                (self.link, self.hangup) = (Some(link), Some(hangup));
            }
            Err(error) => warn!(
                code = codes::NET_LINK.as_str(),
                "Can't reach the host: {error}"
            ),
        }
    }

    /// Takes `line` from the other peer. Returns the host's world's tick and text once its last
    /// line has come and it has unpacked.
    pub(super) fn read(&mut self, line: &str) -> Option<(u64, Vec<u8>)> {
        if line == "end"
            && let Some((tick, size, packed)) = self.coming.take()
        {
            return match unpack_world(&packed, size) {
                Ok(text) => {
                    self.came(tick);
                    Some((tick, text))
                }
                Err(error) => {
                    self.lose(&format!("the host's world doesn't unpack: {error}"));
                    None
                }
            };
        }
        let gathering = match (&mut self.coming, &mut self.parting) {
            (Some((_, _, text)), _) | (None, Some((_, text))) => Some(text),
            (None, None) => None,
        };
        if let Some(text) = gathering {
            if text.len() + line.len() >= MAX_WORLD {
                self.lose(&format!("the host's world is more than {MAX_WORLD} bytes"));
                return None;
            }
            text.push_str(line);
            text.push('\n');
            if line != "end" {
                return None;
            }
            let (tick, text) = self.parting.take()?;
            self.name_parting(tick, &text);
            return None;
        }
        // The hello's parts are tab-split, the rest's space-split.
        let (kind, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
        let joined = self.link.as_ref().is_some_and(|link| link.joined);
        match kind {
            // The other end's keepalive.
            "k" => {}
            "at" => {
                let at = self.link.as_mut().map(|link| link.at(rest));
                if let Some(Err(why)) = at {
                    self.lose(&why);
                }
            }
            "heard" => {
                let echoed = self.link.as_mut().map(|link| link.echoed(rest));
                if let Some(Err(why)) = echoed {
                    self.lose(&why);
                }
            }
            "hello" if self.hosts() => self.hello(line),
            "refused" if !self.hosts() => {
                let why = super::wire_preview(rest);
                error!(
                    code = codes::NET_REFUSED.as_str(),
                    "The lockstep host refused this peer: {why}; it tries again in {} s",
                    REFUSED.as_secs()
                );
                self.refused = Some(why.as_ref().into());
                self.drop_link();
                self.find.again();
            }
            "world" if !self.hosts() => {
                let mut words = rest.split(' ');
                let mut number = || words.next().and_then(tick_of);
                let world = (number(), number(), number(), number());
                let size = words.next().and_then(|size| size.parse::<usize>().ok());
                let Some(size) = size.filter(|&size| size < MAX_WORLD) else {
                    let preview = super::wire_preview(line);
                    self.lose(&format!(
                        "the host's world names no size of its text below {MAX_WORLD} bytes: \
                         {preview}"
                    ));
                    return None;
                };
                // A rollback session's peers share a delay; a lockstep session's differ.
                let most = if self.window > 0 {
                    ROLLBACK_DELAY
                } else {
                    MOST_DELAY
                };
                match world {
                    (Some(tick), Some(from), Some(patches), Some(port))
                        if from >= tick && from - tick <= most =>
                    {
                        let (Ok(patches), Ok(port)) =
                            (usize::try_from(patches), u16::try_from(port))
                        else {
                            self.lose("the host's world names no patches or port");
                            return None;
                        };
                        #[cfg(feature = "dev")]
                        {
                            self.patches.hosts = patches;
                        }
                        // Builds without patches are refused by hosts with them.
                        #[cfg(not(feature = "dev"))]
                        let _ = patches;
                        if let Some(link) = &mut self.link {
                            link.packets_from(port);
                        }
                        // Inputs go out from the tick the host needs them from. The delay
                        // reaches that tick from the host's world's tick.
                        self.tagged = from;
                        self.delay = self.delay.max(from - tick);
                        self.coming = Some((tick, size, String::new()));
                    }
                    _ => {
                        let preview = super::wire_preview(line);
                        self.lose(&format!(
                            "the host's world names no tick, the joiner's first, patches or port: \
                             {preview}"
                        ));
                    }
                }
            }
            "joined" if self.hosts() => {
                let ready = |link: &Link| link.unhello.is_none() && !link.joined;
                let linked = self.link.as_ref().is_some_and(ready);
                let waiting = linked && !self.owed && self.from.is_some();
                match tick_of(rest) {
                    Some(tick) if waiting => {
                        if let Some(link) = &mut self.link {
                            link.joined = true;
                        }
                        info!(tick, "The joiner joined the lockstep session");
                    }
                    _ if self.link.is_some() => {
                        self.lose("the peer sent a `joined` that isn't one");
                    }
                    _ => {}
                }
            }
            // Gathered whatever the joiner's world, so its lines aren't read as others.
            "parted" if !self.hosts() => match tick_of(rest) {
                Some(tick) => self.parting = Some((tick, String::new())),
                None => self.bad_line(line),
            },
            // Sent against a world the joiner no longer has.
            _ if !joined => {}
            // Only development builds offer edits and scene saves (`offer`). A build without `dev`
            // refuses them: both peers would apply a forged one alike, unseen by the hashes, and
            // it could rewrite any component, swap the next scene or load a script.
            "e" | "s" if !cfg!(feature = "dev") => self.bad_line(line),
            "c" | "e" | "s" => {
                let mut parts = rest.splitn(if kind == "c" { 3 } else { 2 }, ' ');
                let tick = parts.next().and_then(tick_of);
                let layer = if kind == "c" {
                    parts.next().and_then(|layer| layer.parse::<usize>().ok())
                } else {
                    Some(0)
                };
                let value = parts.next().map(str::to_owned);
                match (tick, layer, value) {
                    (Some(tick), Some(layer), Some(value)) if self.near(tick) => {
                        let bytes = input_bytes(&value);
                        if !self.hold(bytes) {
                            return None;
                        }
                        let inputs = self.theirs.entry_or_default(tick);
                        // Already whole if the world carried them.
                        if !inputs.whole {
                            inputs.bytes += bytes;
                            match kind {
                                "c" => inputs.commands.push((layer, value)),
                                "e" => inputs.edits.push((None, value)),
                                _ => inputs.scenes.push((None, value)),
                            }
                        }
                    }
                    _ => self.bad_line(line),
                }
            }
            "t" => match tick_of(rest).filter(|&tick| self.near(tick)) {
                Some(tick) => {
                    self.theirs.entry_or_default(tick).whole = true;
                    self.came_whole();
                }
                None => self.bad_line(line),
            },
            "h" => {
                let hash = rest.split_once(' ').and_then(|(tick, hash)| {
                    let (content, layout) = hash.split_once(' ')?;
                    let hex = |text: &str| u64::from_str_radix(text, 16).ok();
                    let hash = WorldHash {
                        content: hex(content)?,
                        layout: hex(layout)?,
                    };
                    Some((tick_of(tick)?, hash))
                });
                // A hash for a tick far ahead would pop all of this peer's hashes as unmatched,
                // and none would be compared after.
                match hash.filter(|&(tick, _)| self.near(tick)) {
                    Some((tick, hash)) => {
                        self.hashes[1].insert(tick, hash);
                        self.compare();
                    }
                    None => self.bad_line(line),
                }
            }
            #[cfg(feature = "dev")]
            "p" if !self.hosts() => {
                let due = rest.split_once(' ').and_then(|(number, tick)| {
                    Some((number.parse::<usize>().ok()?, tick_of(tick)?))
                });
                match due {
                    Some((number, tick)) if number > 0 && self.near(tick) => {
                        let bytes = input_bytes("");
                        if !self.hold(bytes) {
                            return None;
                        }
                        let inputs = self.theirs.entry_or_default(tick);
                        if !inputs.whole {
                            inputs.bytes += bytes;
                            inputs.patches.push(number);
                            self.patches.due.push((number, tick));
                        }
                    }
                    _ => self.bad_line(line),
                }
            }
            #[cfg(feature = "dev")]
            "n" if !self.hosts() => match text::read_named(rest) {
                Some(named) => self.names.push(named),
                None => self.bad_line(line),
            },
            _ => self.bad_line(line),
        }
        None
    }

    fn bad_line(&mut self, line: &str) {
        let preview = super::wire_preview(line);
        self.lose(&format!("the peer sent a line that isn't one: {preview}"));
    }

    /// Counts `bytes` more of the other peer's inputs held, if they keep within the most
    /// ([`MAX_HELD`]).
    ///
    /// Otherwise warns `net.flooded`, drops the other peer and returns false. A peer with the
    /// session's code could otherwise make this one hold what it likes, for ticks up to [`AHEAD`]
    /// on.
    fn hold(&mut self, bytes: usize) -> bool {
        let (holds, most) = (self.theirs_held + bytes, self.most_held);
        if holds <= most {
            self.theirs_held = holds;
            return true;
        }
        warn!(
            code = codes::NET_FLOODED.as_str(),
            held = holds,
            most,
            "Dropping the lockstep peer: it sent {holds} bytes of inputs for ticks this peer \
             hasn't run, past the most it holds, {most}"
        );
        self.drop_link();
        false
    }

    /// Lets go of the other peer's inputs before tick `tick`, counting the bytes the rest hold.
    fn trim_theirs(&mut self, tick: u64) {
        self.theirs.trim_before(tick);
        self.theirs_held = self.theirs.values().map(|inputs| inputs.bytes).sum();
    }

    /// Takes the joiner's hello, `line`.
    ///
    /// The hello is refused unless it names this protocol, app, engine, build and layers. Once it's
    /// taken, the host owes the joiner its world.
    ///
    /// A joiner says hello once a link, as a server's client does, so a second is a line that isn't
    /// one. Otherwise a refusal could follow the world queued for the joiner, and the link's
    /// writing thread would write it all for as long as the joiner reads ([`Hangup`]). A hello of
    /// this build would queue the world again.
    fn hello(&mut self, line: &str) {
        if self
            .link
            .as_ref()
            .is_some_and(|link| link.unhello.is_none())
        {
            self.bad_line(line);
            return;
        }
        let engine = engine();
        let ours = [
            self.protocol(),
            self.app,
            &engine,
            &self.build,
            self.layers.as_str(),
            &self.data,
        ];
        match port_of(line, ours, "the host") {
            Ok(port) => {
                self.owed = true;
                if let Some(link) = &mut self.link {
                    link.hello_came();
                    link.packets_from(port);
                    if self.window == 0
                        && let Some(relay) = link.relayed
                    {
                        self.delay = self.delay.max(opening_delay(relay.first_trip));
                    }
                }
            }
            Err(why) => {
                let log = match &self.find {
                    Find::Host(accepted) => accepted.refused().map(Some),
                    Find::Join { .. } => Some(None),
                };
                if let Some(unlogged) = log {
                    warn!(
                        code = codes::NET_REFUSED.as_str(),
                        unlogged, "Refused a lockstep peer: {why}"
                    );
                }
                // The writing thread flushes the refusal, calls `Shutdown::Write`, drains within
                // a short cap, and finishes with `Shutdown::Both`.
                if let Some(link) = &mut self.link {
                    if let Some(hangup) = &mut self.hangup {
                        link.refuse(&why, hangup);
                    } else {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "the peer is refused and its link closes, whether or not the line went"
                        )]
                        let _ = link.send(format!("refused {why}\n"));
                    }
                }
                self.drop_link();
            }
        }
    }

    /// The host, between ticks: sends the joiner `world`. `next` is the next tick to run.
    ///
    /// `world` is a snapshot file's text, naming its `assets` like the host does. It goes packed
    /// ([`pack_world`]), with the tick the joiner's inputs are needed from, the patches the host's
    /// code is on, where its packets come from, and its text's bytes. Then come the host's inputs,
    /// whole, for each tick from `next` to that one. Patches that are to apply are among them.
    ///
    /// The joiner's inputs are needed from `next` plus the host's delay, which the joiner's delay
    /// reaches. Those before are none, because the world replaces them, predicted ones included.
    ///
    /// Loses the joiner if the world can't be packed.
    pub(crate) fn send_world(&mut self, world: &[u8], assets: Counts, next: u64) {
        let packed = match pack_world(world) {
            Ok(packed) => packed,
            Err(error) => {
                self.lose(&format!("can't pack the world for the joiner: {error}"));
                return;
            }
        };
        self.owed = false;
        #[cfg(feature = "dev")]
        {
            self.named = assets;
        }
        #[cfg(not(feature = "dev"))]
        let _ = assets;
        #[cfg(feature = "dev")]
        let patches = self.patches.applied;
        #[cfg(not(feature = "dev"))]
        let patches = 0;
        let port = self.link.as_ref().map_or(0, Link::port);
        // As far as the host's inputs reach between ticks, or will reach once ticks go on after a
        // restore.
        let from = next + self.delay;
        self.tagged = from;
        let size = world.len();
        let mut text = format!("world {next} {from} {patches} {port} {size}\n{packed}end\n");
        let none = Inputs::default();
        for tick in next..from {
            write_inputs(&mut text, tick, self.ours.get(&tick).unwrap_or(&none));
        }
        self.ours.trim_before(next);
        self.theirs.clear();
        self.theirs_held = 0;
        self.hashes[0].clear();
        self.hashes[1].clear();
        #[cfg(feature = "dev")]
        self.history.reset();
        self.release();
        self.parted = false;
        (self.from, self.whole, self.acked, self.since) = (Some(from), from, from, next);
        if let Some(link) = &mut self.link {
            link.joined = false;
            if let Err(error) = link.send(text) {
                self.lose(&format!("can't send the joiner the world: {error}"));
            } else {
                info!(tick = next, delay = self.delay, "Sent the joiner the world");
            }
        }
    }

    /// The joiner, as its host's world at `tick` has come and replaces its own.
    ///
    /// Refuses the edits it offered whose ticks it hasn't run, though its host may have run some
    /// (see DEFECTS.md). Drops the host's inputs and hashes, because they're sent again from
    /// `tick`. Patches the host had applied apply before `tick`, if they haven't here.
    fn came(&mut self, tick: u64) {
        let ours = self.ours.drain_values().chain(self.held.take());
        let sent = ours.flat_map(|inputs| inputs.edits.into_iter().chain(inputs.scenes));
        let sent = sent.map(|(ticket, _)| ticket);
        let offered = self.offered.drain(..).map(|(ticket, _)| ticket);
        let tickets: Vec<Ticket> = sent.chain(offered).flatten().collect();
        for ticket in tickets {
            let error = Error::new(
                codes::NET_RESYNCED,
                "the host's world took this peer's place before the edit applied",
            );
            self.done.push((ticket, tick, Err(error)));
        }
        self.theirs.clear();
        self.theirs_held = 0;
        self.hashes[0].clear();
        self.hashes[1].clear();
        #[cfg(feature = "dev")]
        self.history.reset();
        self.release();
        self.parted = false;
        (self.from, self.whole, self.acked, self.since) = (Some(tick), tick, tick, tick);
        if let Some(link) = &mut self.link {
            link.joined = true;
        }
        (self.played, self.refused) = (true, None);
        // The host defers resyncs while an announced patch is in flight (`patch_in_flight`), so
        // `patches.hosts` is at least any patch the joiner already applied; catch up if ahead.
        #[cfg(feature = "dev")]
        {
            let patches = &mut self.patches;
            patches.due.clear();
            if patches.hosts > patches.applied {
                patches.due.push((patches.hosts, tick));
            }
        }
    }

    /// The joiner's: the names its host gave textures it added, with paths.
    #[cfg(feature = "dev")]
    pub(crate) fn take_names(&mut self) -> Vec<(Arc<str>, Arc<str>)> {
        mem::take(&mut self.names)
    }

    pub(crate) fn restored(&mut self, tick: u64) {
        let Some(link) = &mut self.link else { return };
        if let Err(error) = link.send(format!("joined {tick}\n")) {
            self.lose(&format!("can't tell the host it joined: {error}"));
        }
    }

    /// Offers `edit`, which goes out with this peer's next inputs.
    ///
    /// Its ticket gets the result from [`done`](Self::done).
    #[cfg(feature = "dev")]
    pub(crate) fn offer(&mut self, edit: Edit) -> Ticket {
        self.tickets += 1;
        self.offered.push((Some(self.tickets), Outside::Edit(edit)));
        self.tickets
    }

    /// Has the edit just offered with `ticket` change only this peer's playing copy, if one plays.
    ///
    /// A host's gesture of the copy alone goes out under another number than its gesture of both
    /// worlds. So where one turns into the other, both peers' logs start an entry, as a recording's
    /// replay does. A joiner's gesture of the host's number doesn't join it either.
    #[cfg(feature = "dev")]
    pub(crate) fn keep_to_copy(&mut self, ticket: Ticket) {
        const COPYS: u64 = 1 << 63;
        self.copy_only.push(ticket);
        if self.hosts()
            && let Some((_, Outside::Edit(Edit::Amend { gesture, .. }))) = self.offered.last_mut()
        {
            *gesture ^= COPYS;
        }
    }

    /// Whether the edit offered with `ticket` changes only this peer's playing copy.
    #[cfg(feature = "dev")]
    pub(crate) fn keeps_to_copy(&self, ticket: Ticket) -> bool {
        self.copy_only.contains(&ticket)
    }

    /// Keeps what became of the edit offered with `ticket` past the playing copy.
    #[cfg(feature = "dev")]
    pub(crate) fn did_pass(&mut self, ticket: Ticket, passed: Passed) {
        self.passed.push((ticket, passed));
    }

    /// Takes what became of the edit offered with `ticket` past the playing copy, if one played.
    #[cfg(feature = "dev")]
    pub(crate) fn passed(&mut self, ticket: Ticket) -> Passed {
        self.copy_only.retain(|&of| of != ticket);
        let at = self.passed.iter().position(|(of, _)| *of == ticket);
        at.map_or_else(Passed::default, |at| self.passed.swap_remove(at).1)
    }

    /// Offers `edit` like [`offer`](Self::offer), but unanswered. The edit logs what it did.
    #[cfg(feature = "dev")]
    pub(crate) fn offer_unanswered(&mut self, edit: Edit) {
        self.offered.push((None, Outside::Edit(edit)));
    }

    /// Offers `author`'s scene file save, its text now `text`, unanswered. `wrote` is for this
    /// host's own save ([`Outside::Scene`]).
    #[cfg(feature = "dev")]
    pub(crate) fn offer_save(&mut self, author: String, text: String, wrote: Option<u64>) {
        let save = Outside::Scene {
            author,
            text,
            wrote,
        };
        self.offered.push((None, save));
    }

    /// What the edit offered with `ticket` did and the tick it applied before, once it has.
    #[cfg(feature = "dev")]
    pub(crate) fn done(&mut self, ticket: Ticket) -> Option<(u64, Result<Done>)> {
        let at = self.done.iter().position(|(of, ..)| *of == ticket)?;
        let (_, tick, done) = self.done.swap_remove(at);
        Some((tick, done))
    }

    #[cfg(feature = "dev")]
    pub(crate) fn is_done(&self, ticket: Ticket) -> bool {
        self.done.iter().any(|(of, ..)| *of == ticket)
    }

    /// Keeps the result of the edit offered with `ticket`, applied before `tick`.
    pub(crate) fn did(&mut self, ticket: Ticket, tick: u64, done: Result<Done>) {
        self.done.push((ticket, tick, done));
    }

    /// Whether tick `tick` can run.
    ///
    /// It can if it has the patches due before it, and the other peer's inputs or needs none. In a
    /// rollback session, it may instead be within its window of the first tick lacking those
    /// inputs, if it applies no edit or patch of this peer's, and its start fits the predicted
    /// starts' budget ([`room_to_predict`](Self::room_to_predict)).
    pub(crate) fn ready(&self, tick: u64) -> bool {
        if self.waiting() {
            return false;
        }
        #[cfg(feature = "dev")]
        {
            let patches = &self.patches;
            let mut due = patches.due.iter();
            if due.any(|&(number, at)| at <= tick && number > patches.got.len()) {
                return false;
            }
        }
        if self.settled(tick) {
            return true;
        }
        self.may_predict(tick) && self.room_to_predict()
    }

    /// Whether tick `tick`, not settled, is within the window and applies no edit or patch of
    /// this peer's.
    fn may_predict(&self, tick: u64) -> bool {
        let authored = self.ours.get(&tick).is_some_and(|inputs| inputs.authored);
        tick < self.whole + self.window && !authored
    }

    /// Whether the start of another tick run on predicted inputs fits [`most_predicted`], as the
    /// world last measured: once more while it keeps a `Rewind`'s ring ([`Predicted::counted`]).
    ///
    /// [`most_predicted`]: Self::most_predicted
    fn room_to_predict(&self) -> bool {
        let (bytes, ring) = self.latest;
        let next = if ring { bytes.saturating_mul(2) } else { bytes };
        self.predicting().saturating_add(next) <= self.most_predicted
    }

    /// What the copies kept to compare hold, by their rooms.
    pub(super) fn compared(&self) -> u64 {
        (self.worlds.values()).fold(0, |sum, copy| sum.saturating_add(copy.room))
    }

    /// What the predicted ticks' starts count ([`Predicted::counted`]).
    fn predicting(&self) -> u64 {
        (self.predicted.values()).fold(0, |sum, predicted| sum.saturating_add(predicted.counted()))
    }

    /// Measures `world`, this peer's own, for its copies: its measure ([`World::measure`]), the
    /// room of its slots and IDs ([`World::index_bytes`]), its tables' room past what the measure
    /// counts ([`World::tables_unmeasured`]), dynamic physics state
    /// ([`Physics2D::state_bytes`](crate::Physics2D::state_bytes),
    /// [`Physics3D::state_bytes`](crate::Physics3D::state_bytes)), and what Luau scripts keep
    /// beside it ([`luau::beside`](crate::luau::beside)). Keeps that as the latest, and returns
    /// it.
    ///
    /// A copy holds a slot for each entity the world held at its most, which the measure leaves
    /// out, and each table, empty or not, which the measure counts only in part. The slots' room is
    /// this run's own, which is fine: what a peer keeps or predicts changes no hash. The measure
    /// walks only the rows changed since the last, as long as the world is the same, and moves only
    /// the change tick on, which nothing hashes.
    pub(super) fn measure(&mut self, world: &World) -> u64 {
        let [slots, ids] = world.index_bytes();
        let physics2d = world
            .resource::<crate::Physics2D>()
            .map_or(0, crate::Physics2D::state_bytes);
        let physics3d = world
            .resource::<crate::Physics3D>()
            .map_or(0, crate::Physics3D::state_bytes);
        let room = (slots as u64)
            .saturating_add(ids as u64)
            .saturating_add(world.tables_unmeasured())
            .saturating_add(physics2d)
            .saturating_add(physics3d)
            .saturating_add(crate::luau::beside(world));
        let bytes = world.measure(&mut self.measured).saturating_add(room);
        let ring =
            world.component::<Rewind>().is_some() && world.query::<&Rewind>().next().is_some();
        self.latest = (bytes, ring);
        bytes
    }

    /// A copy to hold a world that measures `bytes`, within `left` bytes of its budget.
    ///
    /// It's the newest spare whose room is within `left`, else a new copy. The spares past `left`
    /// it finds first are freed.
    pub(super) fn copy_for(&mut self, bytes: u64, left: u64) -> Copied {
        while let Some(spare) = self.spares.pop() {
            if spare.room <= left {
                return Copied {
                    room: spare.room.max(bytes),
                    world: spare.world,
                };
            }
        }
        Copied {
            world: World::default(),
            room: bytes,
        }
    }

    /// Puts `copy` among the spares, for its memory.
    ///
    /// The largest spares are freed while the copies kept, predicted and spare together pass both
    /// budgets together: 2 GiB.
    pub(super) fn spare(&mut self, copy: Copied) {
        self.spares.push(copy);
        let most = self.most_copied.saturating_add(self.most_predicted);
        let predicting = self.predicting().saturating_add(self.aside);
        let mut held = self.compared().saturating_add(predicting);
        held = (self.spares.iter()).fold(held, |sum, spare| sum.saturating_add(spare.room));
        while held > most {
            let largest = (self.spares.iter().enumerate()).max_by_key(|(_, spare)| spare.room);
            let Some((at, _)) = largest else { break };
            held = held.saturating_sub(self.spares.swap_remove(at).room);
        }
    }

    /// Warns once a link that budget `which` of the copies binds: 0 for those kept to compare, 1
    /// for the predicted starts (`net.copies_full`).
    pub(super) fn full(&mut self, which: usize) {
        if mem::replace(&mut self.full[which], true) {
            return;
        }
        let (bytes, _) = self.latest;
        let (most, what) = match which {
            0 => (
                self.most_copied,
                "ticks keep no copy to compare, so a desync among them can't name its field",
            ),
            _ => (
                self.most_predicted,
                "rollback predicts no further, and waits for the other peer's inputs",
            ),
        };
        warn!(
            code = codes::NET_COPIES_FULL.as_str(),
            bytes,
            most,
            "The world's copies this peer keeps reach their budget, {most} bytes, as the world \
             measures {bytes}: {what}, until they fit again"
        );
    }

    /// Whether tick `tick` runs on both peers' inputs: the other's came, or none are needed.
    pub(crate) fn settled(&self, tick: u64) -> bool {
        self.from.is_none_or(|_| tick < self.whole)
    }

    /// Has a lockstep peer's delay, or a rollback peer's window, follow the link.
    ///
    /// It runs as a tick starts. A host playing alone sheds any extra input delay a tick at
    /// a time, so it still applies the inputs it queued before losing the joiner.
    ///
    /// - The delay is the ticks one way takes ([`Trip::ticks`]) plus one, because a tick's inputs
    ///   go out as it starts: [`LEAST_DELAY`] to [`MOST_DELAY`].
    /// - The window is those ticks plus two: [`PREDICTED`] to [`MOST_PREDICTED`].
    ///
    /// Each rises at once. Each falls to the most needed in the last [`FALLS`], once that's less,
    /// so jitter doesn't make it fall at each lull and rise again. The value held as the trip was
    /// first timed counts as needed then. A window falls at once, because it bounds only this
    /// peer's predictions. A delay falls a tick at a time, never two ticks running, because the
    /// tick it falls at holds its inputs back for the next tick's.
    pub(super) fn follow_link(&mut self, now: Instant) {
        let Some(link) = &self.link else {
            if self.delay > DELAY && self.held.is_none() {
                self.delay -= 1;
            }
            return;
        };
        if !link.joined {
            return;
        }
        let rollback = self.window > 0;
        let had = if rollback { self.window } else { self.delay };
        let mut has = had;
        if let Some(ticks) = link.trip.ticks() {
            let wanted = if rollback {
                (ticks + 2).clamp(PREDICTED, MOST_PREDICTED)
            } else {
                (ticks + 1).clamp(LEAST_DELAY, MOST_DELAY)
            };
            if self.needs.is_empty() {
                self.needs.push_back((now, had));
            }
            // A need no more than this one can't be the most while this one counts.
            while self.needs.back().is_some_and(|&(_, need)| need <= wanted) {
                self.needs.pop_back();
            }
            self.needs.push_back((now, wanted));
            while self
                .needs
                .front()
                .is_some_and(|&(when, _)| now.saturating_duration_since(when) > FALLS)
            {
                self.needs.pop_front();
            }
            // The latest, just pushed, still counts.
            let needed = self.needs[0].1;
            has = match (rollback, &self.held) {
                _ if needed >= had => needed,
                (true, _) => needed,
                (false, None) => had - 1,
                (false, Some(_)) => had,
            };
        }
        let what = if rollback { "window" } else { "delay" };
        if has != had {
            debug!(
                ticks = has,
                "The {what} went from {had} to {has} ticks, as the link's way there and back has it"
            );
        }
        if rollback {
            self.window = has;
        } else {
            self.delay = has;
        }
        let [least, most] = self.ranged.get_or_insert([has, has]);
        (*least, *most) = ((*least).min(has), (*most).max(has));
        self.delay_ticks += self.delay;
        self.joined_ticks += 1;
    }

    /// The time a frame `dt` after the last owes the peer's ticks.
    ///
    /// A relay host in lockstep can run until the first tick that needs the joiner's inputs.
    /// If it kept counting time while waiting for the join, it would owe ticks the joiner
    /// hadn't sent inputs for yet.
    ///
    /// After the join, a peer ahead slows by [`PACE`] per tick past the first (`Link::ahead`),
    /// up to [`MOST_PACE`]. A leading lockstep peer waiting on the relay uses that maximum.
    /// Otherwise jitter makes it wait repeatedly and then run several ticks at once.
    pub(crate) fn pace(&self, dt: Duration) -> Duration {
        let Some(link) = &self.link else {
            return dt;
        };
        let relay_lockstep = self.window == 0 && link.via_relay();
        if !link.joined {
            if relay_lockstep && self.hosts() && !self.settled(self.next) {
                return Duration::ZERO;
            }
            return dt;
        }
        // A wait can leave several ticks owed. Running them all immediately puts the
        // leading peer back at the same limit every frame. Let the other peer catch up.
        let slower = if relay_lockstep && link.ahead > 0.0 && self.stalls.since.is_some() {
            MOST_PACE
        } else {
            ((link.ahead - 1.0) * PACE).clamp(0.0, MOST_PACE)
        };
        dt.mul_f64(1.0 - slower)
    }

    /// Counts tick `tick`, once, as waiting for the other's inputs because it isn't
    /// [`ready`](Self::ready), if the other has joined.
    ///
    /// The first such count starts a stall. The next tick to run ends it. A tick that waits only
    /// for the predicted starts' budget warns of it once a link ([`full`](Self::full)).
    pub(crate) fn waited(&mut self, tick: u64) {
        if self.link.as_ref().is_some_and(|link| link.joined) && self.waited != Some(tick) {
            self.waits += 1;
            self.waited = Some(tick);
            self.stalls.waited(self.clock.now());
            if !self.settled(tick) && self.may_predict(tick) && !self.room_to_predict() {
                self.full(1);
            }
        }
    }

    /// Starts tick `tick`, once [`ready`](Self::ready).
    ///
    /// - Follows the link ([`follow_link`](Self::follow_link)).
    /// - Sends this peer's inputs for the tick its delay on, emptying them: `queues`' commands
    ///   (each layer's by index, written against `world`), and what it offered since its last
    ///   tick. The host's inputs also carry the patches offered since it last sent inputs, which
    ///   apply before that tick.
    /// - Lets go of inputs no longer needed.
    ///
    /// As the delay rises, the ticks it passes over go out with none of this peer's inputs. As it
    /// falls, that tick's inputs have gone. So this tick's inputs are held back, and go out with
    /// the next tick's.
    pub(crate) fn start_tick<'q>(
        &mut self,
        tick: u64,
        queues: impl Iterator<Item = (usize, &'q mut dyn Commands)>,
        world: &World,
    ) {
        self.next = tick;
        let now = self.clock.now();
        self.stalls.end(now);
        self.follow_link(now);
        let ahead = tick + self.delay;
        // At the run's start or after a restore's jump, no inputs went out for the ticks before.
        if !(tick..=ahead + 1).contains(&self.tagged) {
            self.tagged = ahead;
        }
        let holds = self.tagged > ahead;
        let mut inputs = self.held.take().unwrap_or_default();
        for (layer, queue) in queues {
            inputs.authored |= queue.edits() && !queue.is_empty();
            for i in 0..queue.len() {
                let mut value = String::new();
                text::write(&mut value, &queue.value(i), world);
                inputs.commands.push((layer, value));
            }
            queue.clear();
        }
        for (ticket, input) in mem::take(&mut self.offered) {
            inputs.authored = true;
            let mut value = String::new();
            match input {
                Outside::Edit(edit) => {
                    text::write(&mut value, &edit.to_value(), world);
                    inputs.edits.push((ticket, value));
                }
                Outside::Scene {
                    author,
                    text: scene,
                    wrote,
                } => {
                    let save = vec![
                        Value::String(author),
                        Value::String(scene),
                        Value::Option(wrote.map(|changes| Box::new(Value::UInt(changes)))),
                    ];
                    text::write(&mut value, &Value::List(save), world);
                    inputs.scenes.push((ticket, value));
                }
            }
        }
        #[cfg(feature = "dev")]
        if self.hosts() && !holds {
            for (number, at) in &mut self.patches.due {
                if *at == UNSENT {
                    *at = ahead;
                    inputs.patches.push(*number);
                }
            }
            inputs.authored |= !inputs.patches.is_empty();
        }
        // Ours are kept until the other has them and the tick has run on both. Theirs are kept
        // until the tick ran.
        let settled = self
            .predicted
            .first_key_value()
            .map_or(tick, |(&first, _)| first);
        let had = if self.from.is_some() {
            self.acked
        } else {
            tick
        };
        self.ours.trim_before(settled.min(had));
        self.trim_theirs(settled);
        if holds {
            self.held = Some(inputs);
            self.send_packets();
            return;
        }
        for skipped in self.tagged..ahead {
            self.ours.insert(skipped, Inputs::default());
        }
        self.tagged = ahead + 1;
        if self.from.is_some() {
            let mut text = String::new();
            // Names of assets the host added, before the inputs that may name them.
            #[cfg(feature = "dev")]
            self.write_names(&mut text, world);
            // At most: per line, its tick and layer, plus the packet's first and last lines.
            let lines = inputs
                .commands
                .iter()
                .map(|(_, command)| command.len() + 32);
            let size = 64 + lines.sum::<usize>();
            inputs.streamed = inputs.authored || !text.is_empty() || size > MAX_PACKET_TEXT;
            if inputs.streamed {
                write_inputs(&mut text, ahead, &inputs);
                self.send(text);
            }
        }
        self.ours.insert(ahead, inputs);
        self.send_packets();
    }

    /// Carries delayed actions into the first tick played alone, before any newer local input.
    /// A release the peer has already sent won't come from the keyboard again.
    pub(crate) fn carry_actions(&self, cx: &mut Context, layer: usize) {
        let pending = self
            .ours
            .range_from(self.next)
            .map(|(_, inputs)| inputs)
            .chain(&self.held);
        let commands = pending
            .flat_map(|inputs| &inputs.commands)
            .filter(|(at, _)| *at == layer)
            .cloned();
        let mut merged = Merged::default();
        merged
            .commands
            .extend(Queued::of(commands, Some(self.player()), false));
        let mut delayed = Vec::<PlayerInput>::new();
        merged.fill(layer, crate::layer::PLAYER_INPUT, &mut delayed, cx);
        delayed.retain(|input| matches!(input, PlayerInput::Action { .. }));
        if !delayed.is_empty() {
            delayed.append(&mut cx.player.queued);
            cx.player.queued = delayed;
        }
    }

    /// Takes what this peer offered unanswered that no tick has applied, in their ticks' order: the
    /// scripts and scene files saved. The rest is answered `net.ended`.
    #[cfg(feature = "dev")]
    pub(crate) fn unapplied(&mut self, world: &World) -> Vec<Outside> {
        let edit = |line: &str| {
            let read =
                Text::parse(line, 1).and_then(|text| Edit::from_value(&text.edit_value(world)));
            read.ok().map(Outside::Edit)
        };
        let mut left = Vec::new();
        for inputs in self.ours.drain_values().chain(self.held.take()) {
            let edits = inputs.edits.iter().filter(|(ticket, _)| ticket.is_none());
            left.extend(edits.filter_map(|(_, line)| edit(line)));
            let scenes = inputs.scenes.iter();
            left.extend(scenes.filter_map(|(_, line)| scene_saved(line, world)));
        }
        let offered = self.offered.drain(..);
        left.extend(offered.filter_map(|(ticket, input)| ticket.is_none().then_some(input)));
        left
    }

    /// What tick `tick` runs on: both peers' inputs, the host's first.
    ///
    /// The other's inputs are predicted to hold nothing until they've come. Once they have, it
    /// also gives what applies before the tick, once. That is the edits and the patches due before
    /// the tick. The edits are read once the textures they name are loaded, like a run that
    /// follows another loads them.
    pub(crate) fn inputs(&mut self, tick: u64, cx: &mut Context) -> Merged {
        self.next = tick + 1;
        let (settled, hosts) = (self.settled(tick), self.hosts());
        let ours = self.ours.get_mut(&tick);
        let theirs = self.theirs.get_mut(&tick).filter(|_| settled);
        let peers = if hosts {
            [ours, theirs]
        } else {
            [theirs, ours]
        };
        let mut merged = Merged::default();
        for (player, peer) in (0..).zip(peers) {
            let Some(peer) = peer else {
                continue;
            };
            merged.commands.extend(Queued::of(
                peer.commands.iter().cloned(),
                Some(player),
                false,
            ));
            if !settled {
                continue;
            }
            for (ticket, edit) in mem::take(&mut peer.edits) {
                let read = Text::parse(&edit, 1).and_then(|text| {
                    // Refused before the textures it names load.
                    if player == 1
                        && let Text::Variant(name, _) = &text
                        && matches!(name.as_str(), "Script" | "Scene" | "Renew")
                    {
                        return Err(Error::new(codes::NET_BAD_COMMAND, HOSTS_ALONE));
                    }
                    cx.load_followed(&text);
                    Edit::from_value(&text.edit_value(cx.world()))
                });
                match read {
                    Ok(edit) => merged.inputs.push((ticket, Outside::Edit(edit))),
                    Err(error) => {
                        if let Some(unlogged) = self.bad_commands.log(self.clock.now()) {
                            warn!(
                                code = codes::NET_BAD_COMMAND.as_str(),
                                unlogged, "A peer's edit is refused: {error:#}"
                            );
                        }
                        if let Some(ticket) = ticket {
                            self.done.push((ticket, tick, Err(error)));
                        }
                    }
                }
            }
            for (ticket, scene) in mem::take(&mut peer.scenes) {
                if player == 1 {
                    if let Some(unlogged) = self.bad_commands.log(self.clock.now()) {
                        warn!(
                            code = codes::NET_BAD_COMMAND.as_str(),
                            unlogged, "A peer's scene file is refused: {HOSTS_ALONE}"
                        );
                    }
                    continue;
                }
                match scene_saved(&scene, cx.world()) {
                    Some(save) => merged.inputs.push((ticket, save)),
                    None => {
                        if let Some(unlogged) = self.bad_commands.log(self.clock.now()) {
                            let preview = super::wire_preview(&scene);
                            warn!(
                                code = codes::NET_BAD_COMMAND.as_str(),
                                bytes = scene.len(),
                                unlogged,
                                "A peer's scene file isn't one: {preview}"
                            );
                        }
                    }
                }
            }
        }
        #[cfg(feature = "dev")]
        if settled {
            self.due_patches(tick, &mut merged);
        }
        merged
    }

    /// Keeps a copy of `world` as tick `tick` starts on predicted inputs, for rollback to rerun
    /// from.
    ///
    /// Reuses a spare's memory, if its room fits what's left of [`most_predicted`] beside what the
    /// start counts again for a `Rewind`'s ring ([`copy_for`](Self::copy_for)).
    /// [`ready`](Self::ready) let the tick run only if the world, as last measured, fits.
    ///
    /// [`most_predicted`]: Self::most_predicted
    pub(crate) fn keep(&mut self, tick: u64, world: &World) {
        let bytes = self.measure(world);
        let ring = self.latest.1;
        if !self.predicted.contains_key(&tick) {
            let pinned = if ring { bytes } else { 0 };
            let counted = self.predicting().saturating_add(pinned);
            let left = self.most_predicted.saturating_sub(counted);
            let start = self.copy_for(bytes, left.max(bytes));
            let predicted = Predicted {
                start,
                bytes,
                ring,
                played: Played::default(),
            };
            self.predicted.insert(tick, predicted);
        }
        let predicted = self.predicted.get_mut(&tick).expect("inserted");
        predicted.start.world.clone_from(world);
        predicted.start.room = predicted.start.room.max(bytes);
        (predicted.bytes, predicted.ring) = (bytes, ring);
    }

    /// What tick `tick`'s runs on predicted inputs have played.
    pub(crate) fn played(&mut self, tick: u64) -> Option<&mut Played> {
        let predicted = self.predicted.get_mut(&tick)?;
        Some(&mut predicted.played)
    }

    /// Takes, in turn, the ticks run on predicted inputs whose real inputs have come.
    ///
    /// It runs between ticks. `next` is the next tick to run, and `world` is as the last tick left
    /// it. A tick whose real inputs held nothing ran like it would have on them, and ends like
    /// [`end_tick`](Self::end_tick). The first tick whose real inputs held something, or that a
    /// patch falls due by, is returned. The world goes back to that tick's start
    /// ([`start_of`](Self::start_of)), and it and the ticks after run again. This happens only once
    /// the patches due before `next` have come from `gg run`.
    pub(crate) fn settle(&mut self, next: u64, world: &World) -> Option<u64> {
        #[cfg(feature = "dev")]
        {
            let patches = &self.patches;
            let mut due = patches.due.iter();
            if due.any(|&(number, at)| at < next && number > patches.got.len()) {
                return None;
            }
        }
        #[cfg(not(feature = "dev"))]
        let _ = next;
        while let Some((&tick, _)) = self.predicted.first_key_value()
            && tick < self.whole
        {
            if self.theirs.get(&tick).is_some_and(Inputs::any) || self.patch_due(tick) {
                return Some(tick);
            }
            let (_, predicted) = self.predicted.pop_first().expect("it's the first");
            self.spare(predicted.spare());
            // The world after the tick: as the next tick started, or as it is if that's yet to run.
            // A copy's measure is kept, because measuring another world walks all its rows.
            let after = self.predicted.remove(&(tick + 1));
            let bytes = match &after {
                Some(after) => after.bytes,
                None => self.measure(world),
            };
            self.aside = after.as_ref().map_or(0, Predicted::counted);
            self.finish(
                tick,
                after.as_ref().map_or(world, |after| &after.start.world),
                bytes,
            );
            self.aside = 0;
            match after {
                Some(after) if self.link.is_some() => {
                    self.predicted.insert(tick + 1, after);
                }
                _ => {}
            }
            if self.link.is_none() {
                break;
            }
        }
        None
    }

    /// Whether a patch falls due by tick `tick`, which a run of the tick on predicted inputs left
    /// out.
    ///
    /// Only ticks run on both peers' inputs apply patches. The host's patches come with its inputs.
    /// A joiner's catch-up to its host's patches falls due only at the host's world's tick.
    fn patch_due(&self, tick: u64) -> bool {
        #[cfg(feature = "dev")]
        return self.patches.due.iter().any(|&(_, at)| at <= tick);
        #[cfg(not(feature = "dev"))]
        {
            let _ = tick;
            false
        }
    }

    /// The world as the first tick run on predicted inputs started.
    ///
    /// That is the world after the last final tick, which no rollback takes back. `None` while no
    /// tick runs on predictions, because then the world as it stands is final.
    pub(crate) fn final_world(&self) -> Option<&World> {
        let (_, first) = self.predicted.first_key_value()?;
        Some(&first.start.world)
    }

    /// The first tick still running on predicted inputs, if any.
    ///
    /// Every tick before this one is settled and will not roll back.
    pub(crate) fn first_predicted_tick(&self) -> Option<u64> {
        self.predicted.first_key_value().map(|(&tick, _)| tick)
    }

    #[cfg(test)]
    pub(crate) fn listening_addr(&self) -> Option<std::net::SocketAddr> {
        self.listening
    }

    #[cfg(test)]
    pub(crate) fn is_joined(&self) -> bool {
        self.from.is_some()
    }

    #[cfg(test)]
    pub(crate) fn rollback_count(&self) -> u64 {
        self.rolled[0]
    }

    /// The world as tick `tick`, run on predicted inputs, started.
    ///
    /// # Panics
    ///
    /// If it hasn't run on them, or has run on theirs since.
    pub(crate) fn start_of(&self, tick: u64) -> &World {
        &self.predicted[&tick].start.world
    }

    /// Counts a rollback from tick `from` to `next`. The ticks between rerun.
    pub(crate) fn rolled_back(&mut self, from: u64, next: u64) {
        let ticks = next - from;
        let [rollbacks, again, most] = &mut self.rolled;
        *rollbacks += 1;
        *again += ticks;
        *most = (*most).max(ticks);
        trace!(tick = from, ticks, "Rolled back");
    }

    /// Logs the session's numbers as the run ends.
    ///
    /// - The link's traffic ([`Link::ended`]).
    /// - If the other peer joined (`net.delay`): mean input delay, the range of delay or window,
    ///   ticks that waited for the other's inputs, and stalls ([`Stalls`]).
    /// - In a rollback session (`net.rollback`): rollbacks, ticks run again and the most at once.
    pub(crate) fn ended(&self) {
        if let Some(link) = &self.link {
            let log = match &self.find {
                Find::Host(accepted) if link.unhello.is_some() => accepted.refused().map(Some),
                _ => Some(None),
            };
            if let Some(unlogged) = log {
                link.ended("the other peer", unlogged);
            }
        }
        if let Some([least, most]) = self.ranged {
            let (what, waits) = (if self.window > 0 { "window" } else { "delay" }, self.waits);
            let mean = self.delay_ticks as f64 / self.joined_ticks as f64;
            let mean_delay_ms = (mean * Tick::DT.as_secs_f64() * 10_000.0).round() / 10.0;
            let (stalls, stalled_ms, longest_stall_ms) = self.stalls.logged();
            info!(
                code = codes::NET_DELAY.as_str(),
                least,
                most,
                mean_delay_ms,
                joined_ticks = self.joined_ticks,
                waits,
                stalls,
                stalled_ms,
                longest_stall_ms,
                "The {what} ranged from {least} to {most} ticks as the link needed, and {waits} \
                 ticks waited for the other peer's inputs, in {stalls} stalls of {stalled_ms} ms \
                 together, the longest {longest_stall_ms} ms"
            );
        }
        if self.window == 0 {
            return;
        }
        let [rollbacks, ticks, most] = self.rolled;
        info!(
            code = codes::NET_ROLLBACK.as_str(),
            rollbacks,
            ticks,
            most,
            "Rolled back {rollbacks} times, as the other peer's inputs held what was predicted they \
             wouldn't, running {ticks} ticks again, at most {most} at once"
        );
    }

    /// Ends tick `tick` once it has run on both peers' inputs, leaving `world`.
    ///
    /// Lets go of its predicted runs and ends it ([`finish`](Self::finish)), with another peer
    /// measuring the world first.
    pub(crate) fn end_tick(&mut self, tick: u64, world: &World) {
        if let Some(predicted) = self.predicted.remove(&tick) {
            self.spare(predicted.spare());
        }
        if self.from.is_some() {
            let bytes = self.measure(world);
            self.finish(tick, world, bytes);
        }
    }

    /// Notes `world` as a tick run on predicted inputs left it: measures it, so
    /// [`ready`](Self::ready) knows whether the next tick's start fits.
    pub(crate) fn ran_predicted(&mut self, world: &World) {
        self.measure(world);
    }

    /// Puts the kept and predicted worlds among the spares.
    ///
    /// The world the peers go on from replaces them.
    fn release(&mut self) {
        while let Some((_, copy)) = self.worlds.pop_first() {
            self.spare(copy);
        }
        while let Some((_, predicted)) = self.predicted.pop_first() {
            self.spare(predicted.spare());
        }
    }

    fn near(&self, tick: u64) -> bool {
        tick < self.whole + AHEAD
    }

    pub(super) fn came_whole(&mut self) {
        while self
            .theirs
            .get(&self.whole)
            .is_some_and(|inputs| inputs.whole)
        {
            self.whole += 1;
        }
    }

    /// Takes `packet` from the other peer, come at `now`, once the link counts.
    ///
    /// The packet gives its times, its distance in ticks, how far it has this peer's inputs, and
    /// its own inputs for each tick not yet whole. Loses the peer for an invalid packet.
    fn read_packet(&mut self, packet: &[u8], now: Instant) {
        if !self.link.as_ref().is_some_and(|link| link.joined) {
            return;
        }
        if self.read_ticks(packet, now).is_none() {
            self.lose("the peer sent a packet that isn't one");
        }
        self.came_whole();
    }

    /// Reads `packet`'s lines.
    ///
    /// Fails at an invalid line, or at inputs past [`AHEAD`]. The lines before are taken.
    pub(super) fn read_ticks(&mut self, packet: &[u8], now: Instant) -> Option<()> {
        let mut lines = std::str::from_utf8(packet).ok()?.lines();
        let mut words = lines.next()?.strip_prefix("a ")?.split(' ');
        let (since, acked, next) = (
            tick_of(words.next()?)?,
            tick_of(words.next()?)?,
            tick_of(words.next()?)?,
        );
        let past = optional::<i64>(words.next()?)?;
        let clock = words.next()?.parse::<u64>().ok()?;
        let (echo, held) = (optional(words.next()?)?, optional(words.next()?)?);
        if words.next().is_some() {
            return None;
        }
        if let Some(link) = &mut self.link {
            link.timed(clock, echo.zip(held), now);
            // Each count is the ticks ahead plus the way's ticks. So the difference is twice the
            // ticks ahead.
            let ours = self.next as i64 - next as i64;
            link.past = Some(ours);
            if let Some(theirs) = past {
                let ahead = ours.saturating_sub(theirs) as f64 / 2.0;
                link.ahead += (ahead - link.ahead) / 16.0;
            }
        }
        // Sent before the peers' worlds were last made the same.
        if since != self.since {
            return Some(());
        }
        self.acked = self.acked.max(acked);
        let (whole, theirs) = (self.whole, &mut self.theirs);
        let (mut near, mut bytes) = (true, 0);
        let read = read_batches(lines, |tick, commands| {
            near &= tick < whole + AHEAD;
            // Inputs that came before, or whole on the stream, are the same either way.
            if tick >= whole && near {
                let inputs = theirs.entry_or_default(tick);
                if !inputs.whole {
                    let held = commands
                        .iter()
                        .map(|(_, command)| input_bytes(command))
                        .sum();
                    bytes += held;
                    *inputs = Inputs {
                        commands,
                        whole: true,
                        bytes: held,
                        ..Inputs::default()
                    };
                }
            }
        });
        // A packet's inputs are few, so they're counted once it's read. Those taken stay counted
        // whether or not the rest are valid.
        if !self.hold(bytes) {
            return Some(());
        }
        read?;
        near.then_some(())
    }

    /// Sends the other peer this peer's packets, once there is one and it has said where its
    /// packets come from.
    ///
    /// Each packet starts with a header: how far this peer has the other's inputs, its next tick,
    /// how far past the other's it was as the other's latest packet came, and the times
    /// ([`Link::write_times`]). Then come this peer's inputs not sent on the stream, oldest first,
    /// from the first tick the other hasn't said it has. As many go to a packet as fit
    /// [`MAX_PACKET_TEXT`], and a tick's inputs go in one packet.
    fn send_packets(&mut self) {
        if self.from.is_none() {
            return;
        }
        let Some(link) = &mut self.link else { return };
        let now = self.clock.now();
        let [header, packet, lines] = &mut self.sending;
        let written = "a string takes any text";
        header.clear();
        write!(header, "a {} {} {} ", self.since, self.whole, self.next).expect(written);
        match link.past {
            Some(past) => write!(header, "{past} ").expect(written),
            None => header.push_str("- "),
        }
        link.write_times(header, now);
        header.push('\n');
        let pending = self.ours.range_from(self.acked);
        if let Some(through) = link.send_inputs(header, packet, lines, pending) {
            for (tick, inputs) in &mut self.ours.0 {
                if *tick > through {
                    break;
                }
                inputs.streamed = true;
            }
        }
    }

    pub(super) fn send(&mut self, text: String) {
        let Some(link) = &mut self.link else { return };
        if let Err(error) = link.send(text) {
            self.lose(&format!("can't send to the peer: {error}"));
        }
    }

    /// Formats whole lines into a recycled outbox buffer and sends them to the peer.
    pub(super) fn send_with(&mut self, write: impl FnOnce(&mut String)) {
        let Some(link) = &mut self.link else { return };
        if let Err(error) = link.send_with(write) {
            self.lose(&format!("can't send to the peer: {error}"));
        }
    }

    /// Loses the other peer for `why`.
    ///
    /// The host plays on alone. The joiner waits for its host's world again.
    pub(crate) fn lose(&mut self, why: &str) {
        if let Some(link) = &self.link {
            let log = match &self.find {
                Find::Host(accepted) if link.unhello.is_some() => accepted.refused().map(Some),
                _ => Some(None),
            };
            if let Some(unlogged) = log {
                warn!(
                    code = codes::NET_LOST.as_str(),
                    unlogged, "Lost the lockstep peer: {why}"
                );
            }
        }
        self.drop_link();
    }

    /// The joiner leaves its host for `why`, as its host would refuse it.
    ///
    /// Its phase says why ([`SessionPhase::Refused`]), and it tries again after [`REFUSED`], as a
    /// host may have been rebuilt.
    pub(crate) fn refuse(&mut self, why: &str) {
        self.lose(why);
        if !self.hosts() {
            self.refused = Some(why.into());
            self.find.again();
        }
    }

    /// Lets go of the link, logging its traffic ([`Link::ended`]), and of what came by it.
    ///
    /// It shuts the connection once the link has dropped ([`Hangup`]), so the link's threads end
    /// whatever the other peer does.
    fn drop_link(&mut self) {
        if let Some(link) = self.link.take() {
            let log = match &self.find {
                Find::Host(accepted) if link.unhello.is_some() => accepted.refused().map(Some),
                _ => Some(None),
            };
            if let Some(unlogged) = log {
                link.ended("the other peer", unlogged);
            }
        }
        self.hangup = None;
        self.needs.clear();
        self.stalls.end(self.clock.now());
        self.coming = None;
        self.parting = None;
        self.owed = false;
        self.parted = false;
        self.theirs.clear();
        self.theirs_held = 0;
        self.hashes[0].clear();
        self.hashes[1].clear();
        #[cfg(feature = "dev")]
        self.history.reset();
        // Their memory too. A host may play on alone, with its predicted ticks standing as run.
        self.worlds.clear();
        self.spares.clear();
        self.predicted.clear();
        self.full = [false; 2];
        if self.hosts() {
            self.from = None;
        }
    }
}

#[cfg(feature = "dev")]
impl Lockstep {
    /// Offers `gg run`'s next patch, `table`. Its ticket gets the result from
    /// [`done`](Self::done).
    ///
    /// The host applies it before the tick its next inputs go out for, which neither peer has run.
    /// It tells its joiner among those inputs. A joiner applies it when its host says, or before
    /// the first tick of its host's world if the host had applied it.
    pub(crate) fn offer_patch(&mut self, table: subsecond::JumpTable) -> Ticket {
        self.offer_got(table, None)
    }

    /// Offers `gg run`'s next patch, `table`, to restart in place with, like
    /// [`offer_patch`](Self::offer_patch).
    ///
    /// Its snapshot is written at `snapshot`. It's numbered alike, and falls due before the tick
    /// the host picks, on both peers ([`take_restart`](Self::take_restart)). Only a lockstep peer
    /// offers one, because a rollback peer may have run past that tick on predictions.
    pub(crate) fn offer_restart(
        &mut self,
        table: subsecond::JumpTable,
        snapshot: PathBuf,
    ) -> Ticket {
        debug_assert_eq!(self.window, 0, "a rollback peer doesn't restart in place");
        self.offer_got(table, Some(snapshot))
    }

    fn offer_got(&mut self, table: subsecond::JumpTable, restart: Option<PathBuf>) -> Ticket {
        self.tickets += 1;
        let ticket = self.tickets;
        self.patches.got.push(Some(Got {
            table,
            ticket,
            restart,
        }));
        if self.hosts() {
            self.patches.due.push((self.patches.got.len(), UNSENT));
        }
        ticket
    }

    /// The restart in place due before tick `tick`, if one is, once [`ready`](Self::ready) for it.
    ///
    /// It's due if at least one of the patches due before the tick restarts. It applies the last of
    /// them, which holds every one before it. So a later patch after a restart restarts too,
    /// because its layouts are the restart's. The others are answered as applied, like
    /// [`due_patches`](Self::due_patches) answers held ones. The restart answers its own ticket,
    /// once done.
    pub(crate) fn take_restart(&mut self, tick: u64) -> Option<DueRestart> {
        let patches = &mut self.patches;
        let due = patches.due.iter();
        let due = due.take_while(|&&(number, at)| at <= tick && number <= patches.got.len());
        let (count, last) = due.fold((0, 0), |(count, last), &(number, _)| {
            (count + 1, last.max(number))
        });
        if last <= patches.applied {
            return None;
        }
        let range = patches.applied..last;
        let snapshot = (patches.got[range.clone()].iter().rev().flatten())
            .find_map(|got| got.restart.clone())?;
        patches.due.drain(..count);
        for held in &mut patches.got[patches.applied..last - 1] {
            if let Some(got) = held.take() {
                self.done
                    .push((got.ticket, tick, Ok(Done::Applied(Vec::new()))));
            }
        }
        patches.applied = last;
        let got = patches.got[last - 1].take()?;
        Some(DueRestart {
            table: got.table,
            ticket: got.ticket,
            snapshot,
        })
    }

    /// Drops the world copies as a restart in place tears the layers down, before its patch
    /// applies.
    ///
    /// It drops the copies, kept and predicted, and the spares they reuse, because the old code
    /// laid them out. No value the old code laid out may reach the patch's code (subsecond's rule).
    /// A desync on a tick whose copy went can't name its field (`net.desync_unnamed`).
    ///
    /// The rest stays, because no game type lays it out:
    ///
    /// - Inputs, held and offered, are text, or edits and scene saves, the engine's types.
    /// - Hashes are numbers, and results are the engine's.
    /// - The link, the patches' tables and the asset names are the engine's too.
    ///
    /// Layers' queued commands went with the layers, unsent. They're a few frames of this peer's
    /// own input, lost alike for no tick.
    pub(crate) fn tear_down(&mut self) {
        self.worlds.clear();
        self.spares = Vec::new();
        self.predicted.clear();
    }

    /// The host's: writes into `text` an `n` line for each asset `world` added since it last told
    /// its joiner.
    ///
    /// Each line gives the asset's name. Then it notes them told.
    fn write_names(&mut self, text: &mut String, world: &World) {
        if !self.hosts() {
            return;
        }
        for (name, path) in world.assets().named_from(self.named) {
            text.push_str("n ");
            text::write_named(text, name, path);
            text.push('\n');
        }
        self.named = world.assets().counts();
    }

    /// Carries asset names across a restart in place that is about to tear `world` down.
    ///
    /// `world` is as the tick before left it. The host sends its joiner the names of the assets it
    /// added since its last inputs went out. It must, because an edit offered meanwhile that names
    /// one goes out after the restart, and the restored counts can't tell which those were. A
    /// joiner keeps the names its host gave it (`given`, by path) for the restored context to take
    /// again. It must, because a name given for an asset not yet loaded isn't in its snapshot.
    pub(crate) fn tearing_down(&mut self, world: &World, given: Vec<(Arc<str>, Arc<str>)>) {
        if self.hosts() {
            if self.from.is_none() {
                return;
            }
            let mut text = String::new();
            self.write_names(&mut text, world);
            if !text.is_empty() {
                self.send(text);
            }
        } else {
            let names = mem::take(&mut self.names);
            self.names = given.into_iter().chain(names).collect();
        }
    }

    /// Takes the layers and asset counts a restart in place restored to.
    ///
    /// `layers` is its layers' names now, from the bottom up. `assets` is the counts the world's
    /// assets restored to. A joiner that loses its host rejoins as the layers are now. The host
    /// tells its joiner the names of assets added from then on. It told those before as the
    /// restart began ([`tearing_down`](Self::tearing_down)). The joiner took them again from its
    /// snapshot and what it kept.
    pub(crate) fn restarted(&mut self, layers: &[&str], assets: Counts) {
        self.layers = layers.join(" ");
        if self.hosts() {
            self.named = assets;
        }
    }

    /// Moves the patches due before tick `tick` into `merged`, in turn.
    ///
    /// Earlier patches not yet applied are answered as applied, because the later one holds them.
    fn due_patches(&mut self, tick: u64, merged: &mut Merged) {
        let patches = &mut self.patches;
        while let Some(&(number, at)) = patches.due.first()
            && at <= tick
            && number <= patches.got.len()
        {
            patches.due.remove(0);
            if number <= patches.applied {
                continue;
            }
            for held in &mut patches.got[patches.applied..number - 1] {
                if let Some(got) = held.take() {
                    self.done
                        .push((got.ticket, tick, Ok(Done::Applied(Vec::new()))));
                }
            }
            if let Some(got) = patches.got[number - 1].take() {
                merged.patches.push((got.ticket, got.table));
            }
            patches.applied = number;
        }
    }
}

/// The scene file's save that `line` holds, as [`start_tick`](Lockstep::start_tick) writes it.
fn scene_saved(line: &str, world: &World) -> Option<Outside> {
    let Value::List(save) = Text::parse(line, 1).ok()?.value(world) else {
        return None;
    };
    let [author, text, wrote] = <[Value; 3]>::try_from(save).ok()?;
    let wrote = match wrote {
        Value::Option(None) => None,
        Value::Option(Some(changes)) => match *changes {
            Value::UInt(changes) => Some(changes),
            _ => return None,
        },
        _ => return None,
    };
    match (author, text) {
        (Value::String(author), Value::String(text)) => Some(Outside::Scene {
            author,
            text,
            wrote,
        }),
        _ => None,
    }
}
