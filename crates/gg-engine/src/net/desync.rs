//! How a lockstep peer finds a desync: the hashes it compares, and where the worlds parted.

use tracing::{error, warn};

use super::lockstep::Lockstep;
use super::{AHEAD, REFUSED};
use crate::World;
use crate::cells::WorldCellsInternal;
use crate::codes;
use crate::ecs::Budget;

/// The most copies of the world a peer keeps for ticks not yet compared.
///
/// A peer runs at most [`MOST_DELAY`](super::MOST_DELAY) or
/// [`MOST_PREDICTED`](super::MOST_PREDICTED) ticks past the other, so the other's hashes lag less
/// than this. Past it, or past their budget in bytes
/// ([`most_copied`](Lockstep::most_copied)), ticks keep no copy, and a desync among them can't
/// name where the worlds parted. A peer that withholds its hashes would otherwise make this one
/// keep a copy each tick.
pub(super) const MOST_WORLDS: usize = AHEAD as usize;

/// The most of this peer's hashes awaiting the other's: a minute's ticks.
///
/// Past it, the other peer is dropped (`net.flooded`), because it sends inputs but no hashes.
pub(super) const MOST_UNCOMPARED: usize = 60 * 64;

/// Comparisons keep no worlds of their own. The last mismatch survives a new epoch.
#[cfg(feature = "dev")]
#[derive(Default)]
pub(super) struct History {
    epoch: u64,
    matched: Option<gg_api::ComparedTicks>,
    mismatch: Option<gg_api::PeerMismatch>,
}

#[cfg(feature = "dev")]
impl History {
    pub(super) fn reset(&mut self) {
        use std::sync::atomic::{AtomicU64, Ordering};
        // A game can replace its session without restarting the process.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.epoch = NEXT.fetch_add(1, Ordering::Relaxed);
        self.matched = None;
    }

    fn record(&mut self, tick: u64, host: crate::ecs::WorldHash, joiner: crate::ecs::WorldHash) {
        if self
            .matched
            .is_some_and(|range| range.last.checked_add(1) != Some(tick))
        {
            self.reset();
        }
        let first = self.matched.map_or(tick, |range| range.first);
        if host == joiner {
            self.matched = Some(gg_api::ComparedTicks { first, last: tick });
        } else {
            let hash = |value: crate::ecs::WorldHash| gg_api::Hash {
                content: format!("{:016x}", value.content),
                layout: format!("{:016x}", value.layout),
            };
            self.mismatch = Some(gg_api::PeerMismatch {
                epoch: self.epoch,
                first,
                tick,
                host: hash(host),
                joiner: hash(joiner),
            });
        }
    }
}

impl Lockstep {
    #[cfg(feature = "dev")]
    pub(crate) fn comparison(&self) -> gg_api::PeerComparison {
        gg_api::PeerComparison {
            connected: self.link.as_ref().is_some_and(|link| link.joined),
            epoch: self.history.epoch,
            matched: self.history.matched,
            mismatch: self.history.mismatch.clone(),
        }
    }

    /// Ends tick `tick`, run on both peers' inputs, leaving `world`, which measures `bytes`
    /// ([`Lockstep::measure`]).
    ///
    /// With another peer, it sends the hash and compares. It keeps the world until the world is
    /// compared, unless the peers have parted, it keeps [`MOST_WORLDS`] already, or the copy
    /// wouldn't fit [`most_copied`](Lockstep::most_copied). The last warns once a link
    /// (`net.copies_full`).
    pub(super) fn finish(&mut self, tick: u64, world: &World, bytes: u64) {
        if self.from.is_none() {
            return;
        }
        if self.hashes[0].len() >= MOST_UNCOMPARED {
            warn!(
                code = codes::NET_FLOODED.as_str(),
                tick,
                most = MOST_UNCOMPARED,
                "Dropping the lockstep peer: it sent no hash for the last {MOST_UNCOMPARED} \
                 ticks this peer ran"
            );
            self.lose("it sent no hashes");
            return;
        }
        if !self.parted && self.worlds.len() < MOST_WORLDS {
            let left = self.most_copied.saturating_sub(self.compared());
            if bytes <= left {
                let mut kept = self.copy_for(bytes, left);
                kept.world.clone_from(world);
                crate::rewind::release(&mut kept.world);
                self.worlds.insert(tick, kept);
            } else {
                self.full(0);
            }
        }
        let hash = world.hash();
        self.send_with(|out| {
            use std::fmt::Write as _;
            writeln!(out, "h {tick} {hash}").expect("a string takes any text");
        });
        self.hashes[0].insert(tick, hash);
        self.compare();
    }

    /// Compares both peers' hashes after the same tick.
    ///
    /// It drops them and our kept worlds, unless the peers have parted. A pair that
    /// differs logs `net.desync`. Then the host sends its joiner its world after that tick, and the
    /// joiner keeps its own until the host's comes.
    pub(super) fn compare(&mut self) {
        if self.parted {
            self.hashes[0].clear();
            self.hashes[1].clear();
            return;
        }
        let hosts = self.hosts();
        let mut parted = None;
        let [ours, theirs] = &mut self.hashes;
        while let (Some((&a, _)), Some((&b, _))) =
            (ours.first_key_value(), theirs.first_key_value())
        {
            if a != b {
                // One peer's hashes run ahead: drop the older, unmatched.
                #[cfg(feature = "dev")]
                self.history.reset();
                if a < b {
                    ours.pop_first();
                } else {
                    theirs.pop_first();
                }
                continue;
            }
            let (_, mine) = ours.pop_first().expect("it has a first");
            let (_, other) = theirs.pop_first().expect("it has a first");
            #[cfg(feature = "dev")]
            {
                let (host, joiner) = if hosts { (mine, other) } else { (other, mine) };
                self.history.record(a, host, joiner);
            }
            if mine != other {
                error!(
                    code = codes::NET_DESYNC.as_str(),
                    tick = a,
                    "The peers' worlds went apart at tick {a}: this one's hashes {mine}, the \
                     other's {other}; the host sends its world again"
                );
                self.owed = hosts;
                self.parted = true;
                ours.clear();
                theirs.clear();
                parted = Some(a);
                break;
            }
        }
        // Drop worlds whose hashes went, but keep the one after the parting tick.
        let first = self.hashes[0].first_key_value().map(|(&tick, _)| tick);
        let mut kept = None;
        while let Some((&tick, _)) = self.worlds.first_key_value()
            && first.is_none_or(|first| tick < first)
        {
            let (tick, world) = self.worlds.pop_first().expect("it has a first");
            if parted == Some(tick) {
                kept = Some(world);
            } else {
                self.spare(world);
            }
        }
        match (parted, kept) {
            (Some(tick), Some(world)) => {
                if hosts {
                    // `world` is dropped after sending, because sending may lose the joiner and its
                    // spares.
                    self.send_parted(tick, &world.world);
                } else {
                    self.worlds.insert(tick, world);
                }
            }
            // A restart in place drops both peers' copies at the same tick. A peer past its
            // copies' most or budget keeps none of its own.
            (Some(tick), None) => warn!(
                code = codes::NET_DESYNC_UNNAMED.as_str(),
                tick,
                "No copy of the world after tick {tick} is kept: a restart in place dropped the \
                 copies with the code that laid them out, or the copies kept to compare were at \
                 their most, {MOST_WORLDS}, or their budget in bytes (`net.copies_full`). So the \
                 field where the peers parted can't be named; the host sends its world again all \
                 the same"
            ),
            (None, _) => {}
        }
    }

    /// Host: sends the joiner `world`, its own after `tick`, where the hashes parted.
    fn send_parted(&mut self, tick: u64, world: &World) {
        let mut text = format!("parted {tick}\n");
        match world.save_seen(&mut text, None, true) {
            Ok(()) => {
                text.push_str("end\n");
                self.send(text);
            }
            Err(error) => gg_core::log_warn!(
                error,
                "Can't send the joiner the world where theirs parted from it: {error:#}"
            ),
        }
    }

    /// Joiner: names where the worlds parted, once the host's world after `tick` has come as
    /// `text`.
    ///
    /// `tick` is where the hashes parted. The host's world loads within [`Budget::another_run`].
    /// Logs the first entity, component and field where ours differs ([`World::difference`],
    /// `net.desync_field`). If a cell's file differs from the host's
    /// ([`World::cell_file_parted`](WorldCellsInternal::cell_file_parted)), names it
    /// (`net.cell_file`) and leaves the session to try again later, like after a refusal.
    pub(super) fn name_parting(&mut self, tick: u64, text: &str) {
        // None after a tick it kept no world after, such as one it didn't part at.
        let Some(ours) = self.worlds.remove(&tick) else {
            return;
        };
        let _region = crate::hang::world(text.len());
        // Loaded into a copy of ours, with the same types and assets. What's opaque comes back as
        // the host's world names it, as in a world never drawn and compared as the same.
        let mut theirs = ours.world.clone();
        // Numbered like the message's lines, after its `parted`.
        let lines = (2..).zip(text.lines().take_while(|line| *line != "end"));
        match theirs.load_whole_within(lines, true, &Budget::another_run()) {
            Ok(_) => {
                log_parting(tick, &ours.world, &theirs);
                if let Some((file, joiner, host)) = ours.world.cell_file_parted(&theirs) {
                    error!(
                        code = codes::NET_CELL_FILE.as_str(),
                        tick,
                        file = &*file,
                        joiner = %format_args!("{joiner:016x}"),
                        host = %format_args!("{host:016x}"),
                        "The peers' worlds parted after tick {tick} as the cell file {file} came \
                         in, which isn't the host's here: the joiner leaves, and tries again in {} \
                         s; give both peers the same files",
                        REFUSED.as_secs()
                    );
                    self.lose(&format!("its cell file {file} isn't the host's"));
                    self.find.again();
                }
            }
            Err(error) => gg_core::log_warn!(
                error,
                tick,
                "Can't read the host's world after tick {tick}, where the peers parted: {error:#}"
            ),
        }
        self.spare(ours);
    }
}

/// Logs where `ours` (the joiner's world after `tick`) first differs from `theirs` (the host's).
///
/// The log (`net.desync_field`) names the entity, the component's field, and each world's value as
/// recordings write them. A value is `none` where a world lacks the component. An entity only one
/// world has is `alive` or `none`, with its field empty.
fn log_parting(tick: u64, ours: &World, theirs: &World) {
    let Some(difference) = ours.difference(theirs) else {
        error!(
            code = codes::NET_DESYNC_FIELD.as_str(),
            tick,
            "After tick {tick} the peers' worlds hold the same content, so their layouts part, \
             where they hold their entities or their streams of IDs"
        );
        return;
    };
    let written = difference.written(ours, theirs);
    let (at, joiner, host) = (&written.at, &written.ours, &written.theirs);
    error!(
        code = codes::NET_DESYNC_FIELD.as_str(),
        tick,
        entity = %difference.entity,
        field = written.field.as_str(),
        joiner = joiner.as_str(),
        host = host.as_str(),
        "After tick {tick} the peers' worlds first differ at {at}: the joiner's {joiner}, the \
         host's {host}"
    );
}
