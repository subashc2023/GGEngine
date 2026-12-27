//! A server's states: what each client sees of the world after a tick.
//!
//! The states are what [the server](super::server) sends. A thread of the server's,
//! `gg-net-states`, writes them from a copy of the world taken as the tick ends. So the main
//! thread spends one copy a tick, at any number of clients or size of world. Each state holds what
//! changed since its base (the state the client has said it has) and names the rest as kept.
//! [`rebuild`] puts the base's text in place of what is kept. The client rebuilds each state's
//! text whole, then reads and checks it as a whole state. Like the server, the client keeps it for
//! the next state to be against.
//!
//! The thread writes one view's texts at a time, and drops them before the next. It writes no
//! state whose text passes [`Limits::state`], nor new states past [`Limits::new`] together.
//!
//! A state's text is the world's, as `World::save_seen` writes it, except for these lines:
//!
//! ```text
//! kept tables 3                in place of the next 3 tables, as the base has them
//! kept children                in place of the `children` lines, as the base has them
//! kept resource Physics3D      in place of the resource's line, as the base has it
//! ```
//!
//! A table is kept while all hold:
//!
//! - It's of the world the base is of, and the client's view hides the same entities of it.
//! - It has as many rows as it had. A row taken out marks nothing, because the table's last row
//!   moves into its place, but it leaves one row fewer.
//! - By its marks, no row joined it and no column changed since the tick the base is after. The
//!   server's world's change tick moves on after each tick.
//!
//! The `children` lines are kept while no table is new, none has another number of rows, and no
//! row joined one and no `Parent` changed since. A resource is kept while its text is the base's.
//!
//! A kept row may name an entity taken out since. It names the entity by ID, where the server's
//! text would say `Dead`. It reads like `Dead`, because no entity has the ID. An entity that comes
//! back under its handle, like one an undone delete puts back, marks every table.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::ops::Range;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::Instant;

use gg_core::{Error, Result};

#[cfg(doc)]
use super::MAX_WORLD;
use crate::cells::{Cell, Seen, WorldCellsInternal};
use crate::codes;
use crate::ecs::WorldHash;
use crate::{Parent, World};

/// The level zstd compresses states at: its quick default, because states go out each tick.
const LEVEL: i32 = 3;

/// A state's whole text, which the client and the server keep for the next state to be against.
///
/// The server keeps more beside the text, to tell which of its tables a later state keeps.
pub(super) struct Base {
    pub(super) text: String,
    /// The server's world the state is of, and that world's change tick as the tick ended.
    ///
    /// `rows` holds how many rows each of the world's tables had.
    of: Source,
    rows: Vec<usize>,
    /// The slots of the entities the client's view hid ([`Seen`]).
    hidden: Vec<bool>,
}

impl Base {
    /// The bytes it holds, by its buffers' room: its text, a byte for each slot, and a word for
    /// each table.
    pub(super) fn bytes(&self) -> usize {
        let rows = self.rows.capacity().saturating_mul(size_of::<usize>());
        (self.text.capacity())
            .saturating_add(self.hidden.capacity())
            .saturating_add(rows)
    }
}

/// The server's world a copy is of, as the copy was taken.
///
/// - `serial`: the world's serial. Another world, restored or replaced, has another serial.
/// - `change_tick`: the world's change tick. The tables' copied marks count by it.
///
/// The copy's own change tick never falls. So the copy's change tick is past the world's once a
/// layer puts a world of an earlier change tick in its place.
#[derive(Clone, Copy)]
struct Source {
    serial: u64,
    change_tick: u64,
}

impl Source {
    fn of(world: &World) -> Self {
        Self {
            serial: world.serial(),
            change_tick: world.change_tick(),
        }
    }
}

/// A client whose state the thread writes, as the server knows it as a tick ends.
pub(super) struct Wanted {
    /// The server's number for the client, and its player.
    pub(super) client: u64,
    pub(super) player: u8,
    /// The cells the client saw as its last state was written
    /// ([`World::seen_by`](WorldCellsInternal::seen_by)).
    pub(super) had: BTreeSet<Cell>,
    /// The latest state the client has said it has, by tick, if the server still keeps it.
    pub(super) base: Option<(u64, Arc<Base>)>,
    /// The first tick of the client's inputs not applied, and how many ticks before the server ran
    /// their tick its latest inputs came.
    ///
    /// Both go in the client's state's line.
    pub(super) next: u64,
    pub(super) lead: i64,
}

pub(super) struct Written {
    /// The client, `next` and `lead`, as [`Wanted`] had them.
    ///
    /// `base` is the tick of the base the client's state is against.
    pub(super) client: u64,
    pub(super) base: Option<u64>,
    pub(super) next: u64,
    pub(super) lead: i64,
    /// The hash of what the client sees, and the cells it sees.
    pub(super) hash: WorldHash,
    pub(super) cells: BTreeSet<Cell>,
    /// The state, shared by the clients that saw alike against the same base.
    pub(super) state: Arc<State>,
}

/// The most bytes a job's states hold: each state's text whole, at most [`MAX_STATE`]
/// (`state`), and the new states together, at most [`MAX_WORLD`] (`new`). Less in tests.
///
/// [`MAX_STATE`]: super::MAX_STATE
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) state: usize,
    pub(super) new: usize,
}

/// The states a job wrote, and how many of its clients it skipped: those whose state would pass
/// [`Limits::state`], and those past [`Limits::new`]. `first` is the player of the first client
/// it skipped.
pub(super) struct Wrote {
    pub(super) written: Vec<Written>,
    pub(super) skipped: [usize; 2],
    pub(super) first: Option<u8>,
}

/// A state, compressed and whole.
///
/// - `bytes`: its text zstd-compressed with its base as the dictionary.
/// - `size`: its uncompressed size.
/// - `whole`: its text whole.
/// - `tables`: how many tables it wrote, and how many it kept.
pub(super) struct State {
    pub(super) bytes: Vec<u8>,
    pub(super) size: usize,
    pub(super) whole: Arc<Base>,
    pub(super) tables: [u64; 2],
}

impl State {
    /// The bytes it holds, by its buffers' room: compressed and whole ([`Base::bytes`]).
    fn held(&self) -> usize {
        self.bytes.capacity().saturating_add(self.whole.bytes())
    }
}

/// The thread that writes the clients' states, `gg-net-states`.
///
/// It holds the copy of the world while the thread is idle. The next tick's world is copied into
/// the copy, reusing its memory. The thread gives the copy back with the states.
pub(super) struct States {
    jobs: Sender<Job>,
    done: Receiver<Done>,
    copy: Option<World>,
}

struct Job {
    copy: World,
    source: Source,
    tick: u64,
    wanted: Vec<Wanted>,
    limits: Limits,
}

struct Done {
    copy: World,
    tick: u64,
    wrote: Result<Wrote>,
}

impl States {
    /// Starts the thread. It ends once the `States` is dropped and it has finished its work.
    ///
    /// Fails with `net.start` if the thread can't start.
    pub(super) fn start() -> Result<Self> {
        let (jobs, taken) = mpsc::channel::<Job>();
        let (gave, done) = mpsc::channel();
        thread::Builder::new()
            .name("gg-net-states".to_owned())
            .spawn(move || {
                for Job {
                    copy,
                    source,
                    tick,
                    wanted,
                    limits,
                } in taken
                {
                    let wrote = write(&copy, source, &wanted, limits);
                    // The bases go first, so only the server's clients hold those it keeps.
                    drop(wanted);
                    let done = Done { copy, tick, wrote };
                    if gave.send(done).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| {
                let message = "can't start the thread that writes the clients' states";
                Error::new(codes::NET_START, message).with_source(error)
            })?;
        Ok(Self {
            jobs,
            done,
            copy: Some(World::default()),
        })
    }

    /// Whether the thread is idle, meaning [`take`](Self::take) has taken the states it was last
    /// given.
    pub(super) fn idle(&self) -> bool {
        self.copy.is_some()
    }

    /// Has the thread write the states of `wanted` after tick `tick` from a copy of `world`, within
    /// `limits` ([`write()`]).
    ///
    /// # Panics
    ///
    /// If the thread isn't [`idle`](Self::idle), or has panicked.
    pub(super) fn give(&mut self, world: &World, tick: u64, wanted: Vec<Wanted>, limits: Limits) {
        let mut copy = self.copy.take().expect("the states thread is idle");
        copy.clone_from(world);
        crate::rewind::release(&mut copy);
        let job = Job {
            copy,
            source: Source::of(world),
            tick,
            wanted,
            limits,
        };
        (self.jobs.send(job)).expect("the states thread runs while it's given states to write");
    }

    /// Returns the states the thread was last given, with their tick, once written.
    ///
    /// It waits for them until `until`, or doesn't wait if `until` is `None`. Returns `None` if
    /// they aren't written by then, or if the thread is idle.
    ///
    /// # Panics
    ///
    /// If the thread has panicked, like writing a state would have panicked on the main thread.
    pub(super) fn take(&mut self, until: Option<Instant>) -> Option<(u64, Result<Wrote>)> {
        if self.idle() {
            return None;
        }
        let panicked = "the thread that writes the clients' states panicked";
        let done = match until {
            Some(until) => match self.done.recv_timeout(until - Instant::now().min(until)) {
                Ok(done) => done,
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => panic!("{panicked}"),
            },
            None => match self.done.try_recv() {
                Ok(done) => done,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => panic!("{panicked}"),
            },
        };
        self.copy = Some(done.copy);
        Some((done.tick, done.wrote))
    }
}

/// Writes the state of each of `wanted` from `world`, a copy of the server's world `source` says,
/// within `limits`.
///
/// - Each view of the world ([`World::seen_by`](WorldCellsInternal::seen_by)) is hashed once.
/// - A view's head, its resources, and the tables and children its clients' states need are
///   written once. The views are written one at a time, each dropped before the next, in the order
///   `wanted` first sees them.
/// - Each state is written once for the clients that see alike against the same base.
/// - A client whose state's text would pass [`Limits::state`] gets none, nor does one whose state
///   would be written once the new states hold [`Limits::new`] together. Each is counted in
///   [`Wrote::skipped`].
///
/// Fails like [`World::save_seen`], and with `net.link` for a state that zstd can't compress.
fn write(world: &World, source: Source, wanted: &[Wanted], limits: Limits) -> Result<Wrote> {
    let _zone = gg_core::zone!();
    // Each want's view, by its place among the views found. Only the views' `Seen`s are kept
    // meanwhile, not their texts.
    let mut seens: Vec<Seen> = Vec::new();
    let mut viewed = Vec::with_capacity(wanted.len());
    for want in wanted {
        let seen = world.seen_by(want.player, &want.had);
        let at = match seens.iter().position(|found| *found == seen) {
            Some(at) => at,
            None => {
                seens.push(seen);
                seens.len() - 1
            }
        };
        viewed.push(at);
    }
    let mut wrote = Wrote {
        written: Vec::with_capacity(wanted.len()),
        skipped: [0; 2],
        first: None,
    };
    let mut new = 0usize;
    for (at, seen) in seens.into_iter().enumerate() {
        let mut view = View::of(world, seen)?;
        let wants = (wanted.iter().zip(&viewed)).filter(|&(_, &of)| of == at);
        for (want, _) in wants {
            let base = want.base.as_ref().map(|(_, base)| base);
            let same = |against: &Option<Arc<Base>>| match (against, base) {
                (Some(against), Some(base)) => Arc::ptr_eq(against, base),
                (against, base) => against.is_none() && base.is_none(),
            };
            let state = match view.states.iter().find(|(against, _)| same(against)) {
                Some((_, state)) => state.clone(),
                None if new >= limits.new => {
                    wrote.skipped[1] += 1;
                    wrote.first.get_or_insert(want.player);
                    continue;
                }
                None => {
                    let state =
                        view.state(world, source, base.map(|base| &**base), limits.state)?;
                    let state = state.map(Arc::new);
                    new = new.saturating_add(state.as_ref().map_or(0, |state| state.held()));
                    view.states.push((base.cloned(), state.clone()));
                    state
                }
            };
            let Some(state) = state else {
                wrote.skipped[0] += 1;
                wrote.first.get_or_insert(want.player);
                continue;
            };
            wrote.written.push(Written {
                client: want.client,
                base: want.base.as_ref().map(|&(tick, _)| tick),
                next: want.next,
                lead: want.lead,
                hash: view.hash,
                cells: view.seen.cells.cells_in.clone(),
                state,
            });
        }
    }
    Ok(wrote)
}

/// A view of the world, shared by clients that see alike.
///
/// Its hash, head and resources' texts are written as the view is found. Each table's text and the
/// view's `children` lines are written once a state needs them. Each state is kept by its base.
struct View {
    seen: Seen,
    hash: WorldHash,
    head: String,
    tables: Vec<Option<String>>,
    children: Option<String>,
    resources: Vec<(&'static str, String)>,
    states: Vec<Against>,
}

/// A view's state against a base, `None` for none, and the state: `None` for one past
/// [`Limits::state`].
type Against = (Option<Arc<Base>>, Option<Arc<State>>);

impl View {
    /// What `seen` sees of `world`.
    ///
    /// Fails like [`World::save_resources`].
    fn of(world: &World, seen: Seen) -> Result<Self> {
        let mut head = String::new();
        world.save_head(&mut head, &seen.hidden);
        Ok(Self {
            hash: world.hash_seen(Some(&seen)),
            head,
            tables: vec![None; world.tables().len()],
            children: None,
            resources: world.save_resources(Some(&seen), true)?,
            states: Vec::new(),
            seen,
        })
    }

    /// The text of table `at` of `world`, as the view sees it.
    ///
    /// Fails like [`World::save_table`].
    fn table(&mut self, world: &World, at: usize) -> Result<&str> {
        let text = &mut self.tables[at];
        if text.is_none() {
            let mut table = String::new();
            world.save_table(&mut table, at, &self.seen.hidden)?;
            *text = Some(table);
        }
        Ok(text.as_deref().expect("written"))
    }

    /// The view's state of `world`, a copy of the world `source` says.
    ///
    /// The state is against `base`, the latest state its client has, if the server keeps it.
    /// Otherwise the state is whole. `None` for a state whose text, or text whole, would pass
    /// `most` bytes. It stops writing that text once it does, a table at a time. So the tables'
    /// texts one state has the view write hold at most `most` and a table. The view keeps each
    /// table's text for its later states, so states against several bases keep the texts of every
    /// table any of them wrote, up to the view's whole text.
    ///
    /// Fails like [`table`](Self::table), and with `net.link` for a state that zstd can't
    /// compress.
    fn state(
        &mut self,
        world: &World,
        source: Source,
        base: Option<&Base>,
        most: usize,
    ) -> Result<Option<State>> {
        let line = "a string takes any text";
        let mut text = self.head.clone();
        let tables = world.tables();
        // A base whose tables, rows and slots are this world's, seen alike.
        let like =
            base.filter(|base| base.of.serial == source.serial && base.hidden == self.seen.hidden);
        let mut counts = [0, 0];
        let mut kept = 0;
        for (at, table) in tables.iter().enumerate() {
            let rows = table.entities().len();
            let keeps = like.is_some_and(|base| {
                base.rows.get(at) == Some(&rows) && !table.changed_since(base.of.change_tick)
            });
            if keeps {
                kept += 1;
                continue;
            }
            if kept > 0 {
                writeln!(text, "kept tables {kept}").expect(line);
                counts[1] += kept;
                kept = 0;
            }
            text.push_str(self.table(world, at)?);
            counts[0] += 1;
            if text.len() > most {
                return Ok(None);
            }
        }
        if kept > 0 {
            writeln!(text, "kept tables {kept}").expect(line);
            counts[1] += kept;
        }
        let parent = world.component::<Parent>();
        let children_kept = like.is_some_and(|base| {
            base.rows.len() == tables.len()
                && tables.iter().zip(&base.rows).all(|(table, &rows)| {
                    let reparented = parent.and_then(|parent| table.changed(parent));
                    table.entities().len() == rows
                        && !table.joined().since(base.of.change_tick)
                        && !reparented.is_some_and(|changed| changed.since(base.of.change_tick))
                })
        });
        if children_kept {
            text.push_str("kept children\n");
        } else {
            if self.children.is_none() {
                let mut children = String::new();
                world.save_children(&mut children, &self.seen.hidden);
                self.children = Some(children);
            }
            text.push_str(self.children.as_deref().expect("written"));
        }
        for (name, now) in &self.resources {
            if base.and_then(|base| resource(&base.text, name)) == Some(now.as_str()) {
                writeln!(text, "kept resource {name}").expect(line);
            } else {
                writeln!(text, "resource {name} {now}").expect(line);
            }
        }
        // The state's own base holds what each `kept` line names. So only a text past `most`
        // fails, and no client would take such a text.
        let Ok(mut whole) = rebuild(base.map_or("", |base| &base.text), &text, most) else {
            return Ok(None);
        };
        let compressed = match base {
            Some(base) => zstd::bulk::Compressor::with_dictionary(LEVEL, base.text.as_bytes())
                .and_then(|mut compressor| compressor.compress(text.as_bytes())),
            None => zstd::bulk::compress(text.as_bytes(), LEVEL),
        };
        let mut bytes = compressed.map_err(|error| {
            Error::new(codes::NET_LINK, "can't compress a client's state").with_source(error)
        })?;
        // zstd gives a buffer of room for a text that doesn't compress, and a rebuild's text grows
        // by doubling. So both are cut to their lengths before they're kept.
        bytes.shrink_to_fit();
        whole.shrink_to_fit();
        Ok(Some(State {
            bytes,
            size: text.len(),
            whole: Arc::new(Base {
                text: whole,
                of: source,
                rows: tables.iter().map(|table| table.entities().len()).collect(),
                hidden: self.seen.hidden.clone(),
            }),
            tables: counts,
        }))
    }
}

/// The text of the resource `name` in `text`, a world's whole text.
fn resource<'t>(text: &'t str, name: &str) -> Option<&'t str> {
    // Resource lines come last, after the tables' and the children's.
    let mut lines = text.lines().rev();
    let mut resources = lines
        .by_ref()
        .map_while(|line| line.strip_prefix("resource "));
    resources.find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
}

/// The whole text of the state `state` against `base`, its base's whole text (`""` for none).
///
/// The whole text is the state's lines, except each `kept` line is replaced by what it names of
/// `base`.
///
/// Fails, saying why, for:
///
/// - a `kept tables` that names more tables than `base` holds after those before;
/// - a `kept resource` that names a resource `base` hasn't;
/// - a text past `most` bytes: [`MAX_STATE`](super::MAX_STATE), or less in tests.
pub(super) fn rebuild(base: &str, state: &str, most: usize) -> std::result::Result<String, String> {
    let sections = Sections::of(base);
    let mut out = String::with_capacity(base.len().max(state.len()));
    let mut table = 0usize;
    for line in state.split_inclusive('\n') {
        let bare = line.strip_suffix('\n').unwrap_or(line);
        if let Some(count) = bare.strip_prefix("kept tables ") {
            let count: usize = count
                .parse()
                .map_err(|_| format!("`{bare}` names no count"))?;
            let tables = (table.checked_add(count))
                .and_then(|end| sections.tables.get(table..end))
                .ok_or_else(|| {
                    format!(
                        "`{bare}` names more tables than its base's {}, after the {table} before",
                        sections.tables.len()
                    )
                })?;
            if let (Some(first), Some(last)) = (tables.first(), tables.last()) {
                out.push_str(&base[first.start..last.end]);
            }
            table += count;
        } else if bare == "kept children" {
            out.push_str(&base[sections.children.clone()]);
        } else if let Some(name) = bare.strip_prefix("kept resource ") {
            let mut resources = sections.resources.iter();
            let (_, line) = (resources.find(|&&(of, _)| of == name))
                .ok_or_else(|| format!("`{bare}` names a resource its base hasn't"))?;
            out.push_str(&base[line.clone()]);
        } else {
            if bare == "table" || bare.starts_with("table ") {
                table += 1;
            }
            out.push_str(line);
        }
        if out.len() > most {
            return Err(format!("its text whole is past {most} bytes"));
        }
    }
    Ok(out)
}

/// Where the parts of a world's whole text are, by byte.
///
/// - Each table's part: its `table` line, rows and their `opaque` lines.
/// - The `children` lines.
/// - Each resource's line, by name.
struct Sections<'t> {
    tables: Vec<Range<usize>>,
    children: Range<usize>,
    resources: Vec<(&'t str, Range<usize>)>,
}

impl<'t> Sections<'t> {
    fn of(text: &'t str) -> Self {
        let mut sections = Self {
            tables: Vec::new(),
            children: 0..0,
            resources: Vec::new(),
        };
        let mut children = None::<Range<usize>>;
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            let range = at..at + line.len();
            at = range.end;
            let mut words = line.trim_end_matches('\n').split(' ');
            match words.next() {
                Some("table") => sections.tables.push(range),
                Some("row" | "opaque") => {
                    if let Some(table) = sections.tables.last_mut() {
                        table.end = range.end;
                    }
                }
                Some("children") => match &mut children {
                    Some(children) => children.end = range.end,
                    None => children = Some(range),
                },
                Some("resource") => {
                    if let Some(name) = words.next() {
                        sections.resources.push((name, range));
                    }
                }
                _ => {}
            }
        }
        sections.children = children.unwrap_or(0..0);
        sections
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::DVec3;
    use gg_world::WorldInternal;

    use super::super::MAX_WORLD;
    use super::*;
    use crate::cells::CellState;
    use crate::ecs::{Log, Operation, Saved};
    use crate::reflect::fixtures::everything;
    use crate::{Owner, Transform};

    // A game's own code, as `Count` stands in for a game's resource.
    gg_diag::codes! {
        /// A saved count that doesn't read.
        TEST_COUNT = "test.count";
    }

    /// A resource that saves itself.
    #[derive(Clone)]
    struct Count(u32);

    impl Saved for Count {
        const NAME: &'static str = "Count";

        fn save(&self, _: &World) -> Result<String> {
            Ok(self.0.to_string())
        }

        fn load(text: &str, _: &World) -> Result<Self> {
            text.parse()
                .map(Self)
                .map_err(|_| Error::new(TEST_COUNT, "not a count"))
        }
    }

    /// No limit a test's states reach.
    const LIMITS: Limits = Limits {
        state: MAX_WORLD,
        new: MAX_WORLD,
    };

    fn at(x: f64) -> Transform {
        Transform {
            translation: DVec3::new(x, 0.0, 0.0),
            ..Transform::IDENTITY
        }
    }

    /// The text of what nothing hides of `world`, whole.
    fn whole(world: &World) -> String {
        let mut text = String::new();
        (world.save_seen(&mut text, Some(&Seen::default()), true)).expect("saved");
        text
    }

    /// Writes the state of player 0's client against `base`, like the thread writes it.
    ///
    /// The client sees all of `world`, a server's world after a tick. Then the world's change tick
    /// moves on, like a server's does. The state is checked like a client reads it: rebuilt, it's
    /// the world's text whole, and loaded, it hashes like the state says. Returns the state's text,
    /// and the tables it wrote and kept. `base` becomes the state.
    fn next(world: &mut World, base: &mut Option<(u64, Arc<Base>)>) -> (String, [u64; 2]) {
        let wanted = [Wanted {
            client: 0,
            player: 0,
            had: BTreeSet::new(),
            base: base.clone(),
            next: 0,
            lead: 0,
        }];
        let mut written = write(world, Source::of(world), &wanted, LIMITS)
            .expect("written")
            .written;
        let written = written.pop().expect("a client's");
        let state = &written.state;
        let text = read(state, base.as_ref().map(|(_, base)| &**base));
        let against = base.as_ref().map_or("", |(_, base)| &base.text);
        let rebuilt = rebuild(against, &text, MAX_WORLD).expect("rebuilt");
        assert_eq!(rebuilt, whole(world));
        assert_eq!(rebuilt, state.whole.text);
        let mut loaded = world.clone();
        (loaded.load_whole((1..).zip(rebuilt.lines()), true)).expect("loaded");
        assert_eq!(loaded.hash(), written.hash);
        let tick = base.as_ref().map_or(0, |&(tick, _)| tick + 1);
        *base = Some((tick, Arc::clone(&state.whole)));
        world.advance();
        (text, state.tables)
    }

    fn read(state: &State, base: Option<&Base>) -> String {
        let text = match base {
            Some(base) => zstd::bulk::Decompressor::with_dictionary(base.text.as_bytes())
                .and_then(|mut decompressor| decompressor.decompress(&state.bytes, state.size)),
            None => zstd::bulk::decompress(&state.bytes, state.size),
        };
        String::from_utf8(text.expect("decompressed")).expect("text")
    }

    fn tables(text: &str) -> usize {
        let tables = text
            .lines()
            .filter(|line| line.split(' ').next() == Some("table"));
        tables.count()
    }

    /// A state holds what changed since its base, and keeps the rest.
    ///
    /// - The tables that changed since its base (by their marks), or whose rows are fewer (the
    ///   last taken out).
    /// - The children, as a row joins or leaves or a parent changes.
    /// - A resource whose text changed.
    ///
    /// Rebuilt, the state is the world's text whole.
    #[test]
    fn a_state_holds_what_changed_since_its_base() {
        let mut world = World::seeded(1);
        world.register_saved::<Count>().expect("registered");
        world.insert_resource(Count(1));
        let parent = world.spawn(at(0.0));
        let child = world.spawn(at(1.0));
        let other = world.spawn(at(2.0));
        world.set_parent(child, Some(parent)).expect("parented");
        let [mover, last] = [3.0, 4.0].map(|x| world.spawn((at(x), Owner { player: 0 })));
        let count = world.tables().len() as u64;
        world.advance();
        let mut base = None;
        let (text, written) = next(&mut world, &mut base);
        assert!(!text.contains("kept"), "{text}");
        assert_eq!(written, [count, 0]);

        // A transform moved, and the count changed: only their table and resource are written.
        world
            .get_mut::<Transform>(mover)
            .expect("alive")
            .translation
            .x = 5.0;
        let predicted = world.prediction_resources().expect("saved");
        world.resource_mut::<Count>().expect("inserted").0 = 2;
        assert_ne!(world.prediction_resources().expect("saved"), predicted);
        let (text, written) = next(&mut world, &mut base);
        assert_eq!((tables(&text), written), (1, [1, count - 1]), "{text}");
        assert!(text.contains("kept children\n") && text.contains("resource Count 2\n"));

        // The last row is taken out, which marks nothing: its table and the children are written.
        world.despawn(last).expect("alive");
        let (text, written) = next(&mut world, &mut base);
        assert_eq!((tables(&text), written), (1, [1, count - 1]), "{text}");
        assert!(!text.contains("kept children") && text.contains("kept resource Count\n"));

        // A child is given another parent: its table and the children are written.
        world.set_parent(child, Some(other)).expect("parented");
        let (text, _) = next(&mut world, &mut base);
        assert_eq!(tables(&text), 1, "{text}");
        assert!(!text.contains("kept children"), "{text}");

        // Nothing changed: all is kept.
        let (text, written) = next(&mut world, &mut base);
        assert_eq!((tables(&text), written), (0, [0, count]), "{text}");
        assert!(text.contains("kept children\n") && text.contains("kept resource Count\n"));
    }

    /// An entity a delete took and an undo puts back has the rows naming it written.
    ///
    /// The rows that named the entity name it again (`Dead` meanwhile), though nothing reached
    /// their columns. Their tables are written, and the client's world names the entity like the
    /// server's does.
    #[test]
    fn an_entity_put_back_has_the_rows_naming_it_written() {
        use crate::reflect::fixtures::Everything;

        let mut world = World::seeded(1);
        let target = world.spawn(at(0.0));
        let mut naming = everything();
        naming.target = Some(target);
        let naming = world.spawn(naming);
        world.advance();
        let mut base = None;
        next(&mut world, &mut base);
        let mut log = Log::default();
        let id = world.id(target).expect("alive");
        (log.apply(&mut world, Operation::Delete { entity: id })).expect("deleted");
        // The naming row is written while the target is out, because its count changes too.
        world.get_mut::<Everything>(naming).expect("alive").count += 1;
        let (text, _) = next(&mut world, &mut base);
        assert!(text.contains("Some(Dead)"), "{text}");
        assert!(log.undo(&mut world).expect("undone"));
        let (text, _) = next(&mut world, &mut base);
        assert!(text.contains(&format!("Some(Entity(\"{id}\"))")), "{text}");
    }

    /// A world put in the server's world's place has what changes in it written, not kept.
    ///
    /// A layer puts the world in place, with an earlier change tick. The thread's copy is past that
    /// change tick, because the copy's change tick never falls.
    #[test]
    fn a_world_put_in_place_has_what_changes_written() {
        let mut states = States::start().expect("started");
        // Writes the state against `base` the way a server's tick ends, rebuilt whole.
        let mut state = |world: &mut World, base: Option<(u64, Arc<Base>)>| {
            let wanted = vec![Wanted {
                client: 0,
                player: 0,
                had: BTreeSet::new(),
                base,
                next: 0,
                lead: 0,
            }];
            states.give(world, 0, wanted, LIMITS);
            let until = Instant::now() + std::time::Duration::from_secs(5);
            let (_, written) = states.take(Some(until)).expect("written in 5 s");
            let mut written = written.expect("written").written;
            world.advance();
            Arc::clone(&written.pop().expect("a client's").state.whole)
        };
        let mut world = World::seeded(1);
        world.spawn(at(0.0));
        for _ in 0..8 {
            world.advance();
        }
        state(&mut world, None);
        let mut world = World::seeded(1);
        let moved = world.spawn(at(0.0));
        let base = state(&mut world, None);
        world
            .get_mut::<Transform>(moved)
            .expect("alive")
            .translation
            .x = 1.0;
        let next = state(&mut world, Some((0, base)));
        assert_eq!(next.text, whole(&world));
    }

    /// A state keeps no table, nor the children, against certain bases.
    ///
    /// Those are a base of another world (by serial), or a base whose view hid other entities.
    #[test]
    fn a_state_against_another_world_or_view_keeps_nothing() {
        let mut world = World::seeded(1);
        for x in [0.0, 1.0] {
            world.spawn(at(x));
        }
        world.spawn((at(2.0), Owner { player: 0 }));
        world.advance();
        let mut all = View::of(&world, Seen::default()).expect("a view");
        let base = all
            .state(&world, Source::of(&world), None, MAX_WORLD)
            .expect("a state")
            .expect("it fits");
        let base = base.whole;
        world.advance();
        let source = Source::of(&world);
        let kept = all.state(&world, source, Some(&base), MAX_WORLD);
        let kept = kept.expect("a state").expect("it fits");
        assert_eq!(kept.tables, [0, world.tables().len() as u64]);
        let hiding = Seen {
            hidden: vec![true],
            cells: CellState::default(),
        };
        let mut hiding = View::of(&world, hiding).expect("a view");
        let another = Source {
            serial: source.serial + 1,
            ..source
        };
        for (state, what) in [
            (
                hiding.state(&world, source, Some(&base), MAX_WORLD),
                "another view",
            ),
            (
                all.state(&world, another, Some(&base), MAX_WORLD),
                "another world",
            ),
        ] {
            let state = state.expect("a state").expect("it fits");
            assert_eq!(state.tables, [world.tables().len() as u64, 0], "{what}");
            let text = read(&state, Some(&base));
            assert!(!text.contains("kept tables"), "{what}: {text}");
            assert!(!text.contains("kept children"), "{what}: {text}");
        }
    }

    /// A job writes no state whose text passes [`Limits::state`], nor new states past
    /// [`Limits::new`] together, and counts each client it skips, naming the first's player.
    ///
    /// Clients that see alike against the same base share their state, whatever the limits. Here
    /// each client's player is its number, and every player sees alike.
    #[test]
    fn states_past_their_limits_are_skipped() {
        let mut world = World::seeded(1);
        world.spawn(crate::Name("x".repeat(1 << 12)));
        world.advance();
        let want = |client: u64, base| Wanted {
            client,
            player: client as u8,
            had: BTreeSet::new(),
            base,
            next: 0,
            lead: 0,
        };
        let source = Source::of(&world);
        let small = Limits {
            state: 1 << 10,
            new: MAX_WORLD,
        };
        let wrote = write(&world, source, &[want(0, None)], small).expect("written");
        assert!(wrote.written.is_empty());
        assert_eq!((wrote.skipped, wrote.first), ([1, 0], Some(0)));

        let mut first = write(&world, source, &[want(0, None)], LIMITS).expect("written");
        let first = Arc::clone(&first.written.pop().expect("a client's").state.whole);
        world.advance();
        let source = Source::of(&world);
        let tight = Limits {
            state: MAX_WORLD,
            new: 1,
        };
        let two = [want(0, None), want(1, Some((0, first)))];
        let wrote = write(&world, source, &two, tight).expect("written");
        assert_eq!(wrote.written.len(), 1);
        assert_eq!((wrote.skipped, wrote.first), ([0, 1], Some(1)));
        let alike = [want(0, None), want(1, None)];
        let wrote = write(&world, source, &alike, tight).expect("written");
        assert_eq!(wrote.written.len(), 2);
        assert_eq!((wrote.skipped, wrote.first), ([0, 0], None));
    }

    /// A state counts the room its buffers hold, and holds about what its texts take: its bytes
    /// and its text whole are cut to their lengths before they're kept.
    ///
    /// zstd gives its bytes in a buffer of room for a text that doesn't compress, and a rebuild's
    /// text grows by doubling. Here a long name compresses to a few hundred bytes, and a state
    /// against the first rebuilds a text longer than its base.
    #[test]
    fn a_state_counts_its_room_and_holds_about_its_texts() {
        let mut world = World::seeded(1);
        world.spawn(crate::Name("x".repeat(1 << 16)));
        let grows = world.spawn((at(0.0), crate::Name("y".to_owned())));
        world.advance();
        let mut view = View::of(&world, Seen::default()).expect("a view");
        let first = view.state(&world, Source::of(&world), None, MAX_WORLD);
        let first = first.expect("a state").expect("it fits");
        world.get_mut::<crate::Name>(grows).expect("named").0 = "y".repeat(1 << 12);
        world.advance();
        let mut view = View::of(&world, Seen::default()).expect("a view");
        let next = view.state(&world, Source::of(&world), Some(&first.whole), MAX_WORLD);
        let next = next.expect("a state").expect("it fits");
        assert!(next.tables[1] > 0, "against its base");
        for (state, what) in [(&first, "whole"), (&next, "against a base")] {
            let whole = &state.whole;
            let words = size_of::<usize>();
            let room = state.bytes.capacity()
                + whole.text.capacity()
                + whole.hidden.capacity()
                + whole.rows.capacity() * words;
            let texts = state.bytes.len()
                + whole.text.len()
                + whole.hidden.len()
                + whole.rows.len() * words;
            assert!(state.held() >= room, "{what}: {} of {room}", state.held());
            assert!(room <= texts + texts / 16, "{what}: {room} for {texts}");
        }
    }

    /// A world's whole text: a head, three tables, children and two resources.
    const BASE: &str = "\
stream 0000000000000001
slots 3
free
vacant
table A
row 0 1 [Int(1)]
table A B
row 1 2 [Int(2), Int(3)]
opaque 1 x
table
row 2 3 []
children 1 2
children 2 3
resource Physics2D bodies
resource Cells in
";

    /// A state rebuilds against its base.
    ///
    /// Each `kept` line is replaced by what it names, and the rest stays as it is. A `kept tables`
    /// past the base's tables, or a `kept resource` the base hasn't, fails.
    #[test]
    fn a_state_rebuilds_against_its_base() {
        let state = "\
stream 0000000000000002
slots 3
free
vacant
kept tables 1
table A B
row 1 2 [Int(5), Int(3)]
kept tables 1
kept children
resource Physics2D moved
kept resource Cells
";
        let whole = rebuild(BASE, state, MAX_WORLD).expect("it rebuilds");
        let expected = BASE
            .replace("0001", "0002")
            .replace("Int(2), Int(3)]\nopaque 1 x", "Int(5), Int(3)]")
            .replace("bodies", "moved");
        assert_eq!(whole, expected);
        // A whole text rebuilds to itself.
        assert_eq!(rebuild("", BASE, MAX_WORLD).as_deref(), Ok(BASE));
        assert_eq!(rebuild(BASE, BASE, MAX_WORLD).as_deref(), Ok(BASE));
        for bad in [
            "kept tables 4\n",
            "table A\nkept tables 3\n",
            "kept tables 18446744073709551615\n",
            "kept tables x\n",
            "kept resource Audio\n",
        ] {
            assert!(rebuild(BASE, bad, MAX_WORLD).is_err(), "{bad}");
        }
        assert!(rebuild("", "kept tables 1\n", MAX_WORLD).is_err());
        assert_eq!(rebuild("", "kept children\n", MAX_WORLD).as_deref(), Ok(""));
    }

    #[test]
    fn a_resource_is_found_by_its_name() {
        assert_eq!(resource(BASE, "Physics2D"), Some("bodies"));
        assert_eq!(resource(BASE, "Cells"), Some("in"));
        assert_eq!(resource(BASE, "Physics"), None);
        assert_eq!(resource(BASE, "Audio"), None);
    }
}
