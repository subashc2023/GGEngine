//! A game's view as it renders, shared with a client.
//!
//! The client makes and names the memory in a `view` request. The game writes each frame into the
//! memory and the client reads from it. Only the game waits: it publishes a frame once the client
//! has taken the one before ([`Pacer`]), so it renders no frame the client skips.
//!
//! The memory holds a triple buffer of pixels: the slot the game writes, the slot the client reads,
//! and the latest published slot. The game swaps its slot for the latest as it publishes. The
//! client swaps its own slot for the latest as it takes a frame. Each swap is one atomic exchange,
//! so neither end touches a slot the other has. A header before the slots holds what both ends
//! read: the size and the scale the client asks for, the frames published and taken, each slot's
//! frame and how the game ran as it handed the frame off, and how often the game's asset database
//! has changed.
//!
//! On Windows the memory is a named file mapping backed by the paging file. The mapping goes away
//! with its last handle. Elsewhere the memory is a POSIX shared memory object. The client removes
//! the object's name once the game has opened it, so the object goes away when the last of the two
//! processes ends.

use std::io;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{Projection, Viewpoint};

/// The bytes of a pixel: RGBA8.
const PIXEL: usize = 4;

/// What the memory begins with: its layout's name, then its version in the last byte.
const MAGIC: u64 = u64::from_le_bytes(*b"ggview\0\x03");

/// Where the slots begin: one page in, past the header.
const SLOTS_AT: usize = 4096;

/// The triple buffer's slots.
const SLOTS: u64 = 3;

/// Set in [`Header::latest`] from when the game publishes a slot until the client takes it.
const NEW: u64 = 1 << 32;

/// Where [`Header::latest`] carries `front + 1`, so `(latest, front)` moves as one word.
const FRONT_SHIFT: u32 = 33;

/// The longest side a frame may have, the same as the renderer's textures.
pub const MAX_SIDE: u32 = 8192;

/// The words a slot holds its frame's viewpoint in, laid out by [`pack_viewpoint`].
const VIEWPOINT_WORDS: usize = 14;

/// The words a slot holds its frame's [`Times`] in, laid out by [`Times::words`].
const TIMES_WORDS: usize = 14;

/// The words a slot holds its frame's [`Run`] in, laid out by [`Run::words`].
const RUN_WORDS: usize = 2;

/// The memory's header, at its start.
///
/// Each field is atomic, because one process may write it while the other reads it. Each field has
/// one writer: the client, which made the memory, or the game.
#[repr(C)]
struct Header {
    magic: AtomicU64,
    /// The bytes of each slot, a whole number of pages. The client writes it as it makes the
    /// memory.
    capacity: AtomicU64,
    /// The size the client asks frames to be, packed by [`pack`]. The client writes it.
    asked: AtomicU64,
    /// The slot the game published last, with [`NEW`] set until the client takes it. Both swap it.
    latest: AtomicU64,
    /// The slot the client reads. The client writes it, for a game that opens the memory again.
    front: AtomicU64,
    /// How many frames the game has published. The game writes it.
    published: AtomicU64,
    /// The number of the frame the client took last. The client writes it.
    taken: AtomicU64,
    /// Each slot's frame, as [`Frame`] gives it. The game writes it before it publishes the slot.
    slots: [Slot; SLOTS as usize],
    /// 1 while the game's layers want the cursor grabbed, for mouse look, else 0. The game writes
    /// it.
    ///
    /// It comes last so that an older engine's end, which knows no `grab`, lays out the rest the
    /// same way. Zeroed memory reads as 0.
    grab: AtomicU64,
    /// Each slot's frame's [`Times`]. The game writes them before it publishes the slot.
    ///
    /// They come after `grab` for the same reason. Zeroed memory reads as none.
    times: [[AtomicU64; TIMES_WORDS]; SLOTS as usize],
    /// The client's pixels per point, such as 2 on a high-density display, as an `f32`'s bits. The
    /// client writes it.
    ///
    /// It comes after `times` for the same reason. 0, as zeroed memory and an older client give,
    /// says none.
    scale: AtomicU64,
    /// 1 more than how many times the game's asset database has changed in its process: assets
    /// found, gone or renamed, and their ID files' problems found or cleared. The game writes it.
    ///
    /// It comes after `scale` for the same reason. 0, as zeroed memory and an older game give, says
    /// the game doesn't count.
    assets: AtomicU64,
    /// Each slot's frame's [`Run`]. The game writes them before it publishes the slot.
    ///
    /// They come after `assets` for the same reason. Zeroed memory, as an older game leaves it,
    /// reads as none.
    runs: [[AtomicU64; RUN_WORDS]; SLOTS as usize],
}

/// A slot's frame, in the header.
#[repr(C)]
struct Slot {
    size: AtomicU64,
    number: AtomicU64,
    ticks: AtomicU64,
    started: AtomicU64,
    published: AtomicU64,
    viewpoint: [AtomicU32; VIEWPOINT_WORDS],
    viewport_revision: AtomicU64,
}

const _: () = assert!(size_of::<Header>() <= SLOTS_AT);
const _: () = assert!(SLOTS_AT.is_multiple_of(align_of::<AtomicU64>()));
const _: () = assert!(PIXEL.is_multiple_of(align_of::<AtomicU32>()));

/// A frame of the view in the memory: what the game published about it beside its pixels.
///
/// The pixels are rows of RGBA8, sRGB-encoded and tightly packed, top row first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// Its width and height in pixels.
    pub size: [u32; 2],
    /// Its number among the frames published, from 1.
    pub number: u64,
    /// The ticks run in the frame that rendered it.
    pub ticks: u64,
    /// When the frame that rendered it started, and when the game published it.
    ///
    /// Both are in nanoseconds since the Unix epoch, by the machine's clock. Both processes read
    /// that clock the same way.
    pub started: u64,
    pub published: u64,
    /// What the rendering frame drew from: the viewport's viewpoint or the game's own.
    pub viewpoint: Viewpoint,
    /// The revision of the viewport it drew with, counted like
    /// [`ViewportState::revision`](crate::ViewportState::revision).
    pub viewport_revision: u64,
    /// The game's frame measured last before this one, as [`Writer::time`] said. `None` from a
    /// game that says none.
    pub times: Option<Times>,
    /// How the game ran as it handed the frame off, as [`Writer::set_run`] said. `None` from a
    /// game that says none, such as one of an older engine.
    pub run: Option<Run>,
}

impl Frame {
    /// The bytes of its pixels.
    pub fn bytes(&self) -> usize {
        bytes(self.size)
    }
}

/// A frame of the game's, as its Performance panel measures it.
///
/// Times are in nanoseconds. Draws, instances and triangles are counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Times {
    /// Its number among the frames the game measured, from 1.
    pub number: u64,
    /// The time from its start to the next frame's start, then its parts on the main thread.
    pub frame: u64,
    pub ticks: u64,
    pub update: u64,
    pub ui: u64,
    /// Waiting for the render thread to finish the frame before.
    pub handoff: u64,
    /// Waiting for the frame to be due: under the frame rate limit, and for the client to take the
    /// frame before.
    pub limit: u64,
    /// The render thread rendering the frame before, except its waits for the GPU. `wait` holds
    /// those waits.
    pub render: u64,
    pub wait: u64,
    /// The part of `render` spent copying the view into the memory.
    pub publish: u64,
    /// The GPU's time on the frame two before. 0 where no time came back.
    pub gpu: u64,
    pub draws: u64,
    pub instances: u64,
    pub triangles: u64,
}

impl Times {
    /// The times in the order the header holds them.
    fn words(&self) -> [u64; TIMES_WORDS] {
        [
            self.number,
            self.frame,
            self.ticks,
            self.update,
            self.ui,
            self.handoff,
            self.limit,
            self.render,
            self.wait,
            self.publish,
            self.gpu,
            self.draws,
            self.instances,
            self.triangles,
        ]
    }

    /// The times read from `words`. `None` for a `number` of 0, which zeroed memory holds.
    fn from_words(words: [u64; TIMES_WORDS]) -> Option<Self> {
        let [
            number,
            frame,
            ticks,
            update,
            ui,
            handoff,
            limit,
            render,
            wait,
            publish,
            gpu,
            draws,
            instances,
            triangles,
        ] = words;
        (number != 0).then_some(Self {
            number,
            frame,
            ticks,
            update,
            ui,
            handoff,
            limit,
            render,
            wait,
            publish,
            gpu,
            draws,
            instances,
            triangles,
        })
    }
}

/// How the game ran as it handed a frame off: playing, paused or stopped.
///
/// A client takes it from each frame, so it learns of another client's `play`, `stop` or `pause`
/// within a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Run {
    /// The game's frame that handed it off, counted like [`Status::frames`](crate::Status::frames),
    /// from 1.
    ///
    /// The answers a game gives with `frames` of this number came before the frame's run. So of an
    /// answer and a frame of the same number, the frame is the later.
    pub frame: u64,
    /// As [`Status::paused`](crate::Status::paused) and
    /// [`Status::stopped`](crate::Status::stopped) say.
    pub paused: bool,
    pub stopped: bool,
}

impl Run {
    /// The run in the order the header holds it: the frame, then 1 for paused plus 2 for stopped.
    fn words(&self) -> [u64; RUN_WORDS] {
        let flags = u64::from(self.paused) | u64::from(self.stopped) << 1;
        [self.frame, flags]
    }

    /// The run read from `words`. `None` for a `frame` of 0, which zeroed memory holds.
    fn from_words([frame, flags]: [u64; RUN_WORDS]) -> Option<Self> {
        (frame != 0).then_some(Self {
            frame,
            paused: flags & 1 != 0,
            stopped: flags & 2 != 0,
        })
    }
}

/// The client's end, which makes the memory and takes frames from it.
pub struct Reader {
    memory: Memory,
    /// The slot it reads.
    front: u64,
    /// The frame it took last, in `front`.
    frame: Option<Frame>,
}

impl Reader {
    /// Makes memory for frames of up to `width` by `height` pixels, and asks for that size.
    ///
    /// [`name`](Self::name) gives the memory's name for a `view` request.
    ///
    /// Fails with `InvalidInput` for a side of 0 or past [`MAX_SIDE`]. Fails with the OS's error
    /// if the OS can't make the memory.
    pub fn create(width: u32, height: u32) -> io::Result<Self> {
        let size = [width, height];
        if !fits_sides(size) {
            let message = format!("a {width}x{height} view; each side is 1 to {MAX_SIDE} pixels");
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        let capacity = bytes(size).next_multiple_of(SLOTS_AT);
        let mut memory = Memory::create(SLOTS_AT + SLOTS as usize * capacity)?;
        memory.capacity = capacity;
        let header = memory.header();
        header.capacity.store(capacity as u64, Ordering::Relaxed);
        header.asked.store(pack(size), Ordering::Relaxed);
        header
            .latest
            .store(pack_slots(1, 2, false), Ordering::Relaxed);
        header.front.store(2, Ordering::Relaxed);
        // Stored last, so a game that finds the magic finds the rest.
        header.magic.store(MAGIC, Ordering::Release);
        Ok(Self {
            memory,
            front: 2,
            frame: None,
        })
    }

    /// The memory's name, which a `view` request gives the game.
    pub fn name(&self) -> &str {
        &self.memory.name
    }

    /// Removes the memory's name once the game has opened it.
    ///
    /// The memory then goes away with the last of the two ends, even if this reader never drops.
    /// Without this call, the name is removed as the reader drops. It does nothing on Windows,
    /// where the memory goes away with its last handle.
    pub fn unlink(&mut self) {
        self.memory.unlink();
    }

    /// Asks the game for frames of `size`, from its next frame, if they fit in the memory.
    ///
    /// Returns whether they fit.
    pub fn ask(&self, size: [u32; 2]) -> bool {
        let fits = fits_sides(size) && bytes(size) <= self.memory.capacity;
        if fits {
            let asked = &self.memory.header().asked;
            asked.store(pack(size), Ordering::Relaxed);
        }
        fits
    }

    /// The size it asks frames to be.
    pub fn asked(&self) -> [u32; 2] {
        unpack(self.memory.header().asked.load(Ordering::Relaxed))
    }

    /// Says the client's pixels per point, such as 2 on a high-density display.
    ///
    /// The game sizes what it draws in points by it ([`Writer::scale`]). Until this is called, the
    /// game takes none.
    pub fn set_scale(&self, scale: f32) {
        let word = &self.memory.header().scale;
        word.store(u64::from(scale.to_bits()), Ordering::Relaxed);
    }

    /// How many times the game's asset database has changed, as [`Writer::set_asset_changes`] last
    /// said.
    ///
    /// A client lists the game's assets again only once this moves. `None` from a game that doesn't
    /// count, such as one of an older engine, or before the game says.
    pub fn asset_changes(&self) -> Option<u64> {
        let word = self.memory.header().assets.load(Ordering::Relaxed);
        word.checked_sub(1)
    }

    /// Takes the latest frame published since the last one taken, for [`read`](Self::read).
    ///
    /// The frame replaces the one taken before. Returns `None` if there's no new frame, or if the
    /// frame doesn't hold together, as from a game that wrote over the header:
    ///
    /// - a frame that doesn't fit;
    /// - a viewpoint with an unknown projection;
    /// - a viewpoint with a number that isn't finite, which a camera at no finite place also gives.
    ///
    /// An embedded game may start its next frame as soon as this takes the last one. So a client
    /// sends what that frame draws with, its `viewport` and `input`, before it takes. Otherwise the
    /// frame draws without them.
    pub fn take(&mut self) -> Option<Frame> {
        let header = self.memory.header();
        // The game wrote the slot, and its frame in the header, before it published it.
        let mut current = header.latest.load(Ordering::Acquire);
        let slot = loop {
            let (slot, front, new) = unpack_slots(current, header);
            if !new {
                return None;
            }
            if slot >= SLOTS || front != self.front || slot == self.front {
                return None;
            }
            let next = pack_slots(self.front, slot, false);
            match header.latest.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break slot,
                Err(actual) => current = actual,
            }
        };
        self.front = slot;
        header.front.store(slot, Ordering::Release);
        let published = &header.slots[slot as usize];
        let number = published.number.load(Ordering::Relaxed);
        let words = (published.viewpoint)
            .each_ref()
            .map(|word| word.load(Ordering::Relaxed));
        let times = header.times[slot as usize]
            .each_ref()
            .map(|word| word.load(Ordering::Relaxed));
        let run = header.runs[slot as usize]
            .each_ref()
            .map(|word| word.load(Ordering::Relaxed));
        let frame = unpack_viewpoint(words).map(|viewpoint| Frame {
            size: unpack(published.size.load(Ordering::Relaxed)),
            number,
            ticks: published.ticks.load(Ordering::Relaxed),
            started: published.started.load(Ordering::Relaxed),
            published: published.published.load(Ordering::Relaxed),
            viewpoint,
            viewport_revision: published.viewport_revision.load(Ordering::Relaxed),
            times: Times::from_words(times),
            run: Run::from_words(run),
        });
        header.taken.store(number, Ordering::Release);
        let fits = |frame: &Frame| fits_sides(frame.size) && frame.bytes() <= self.memory.capacity;
        self.frame = frame.filter(fits);
        self.frame
    }

    /// The frame taken last, if it held together. [`read`](Self::read) reads this frame.
    pub fn frame(&self) -> Option<Frame> {
        self.frame
    }

    /// Copies the last taken frame's pixels into `into`, which holds exactly [`Frame::bytes`].
    ///
    /// Copies nothing before a frame is taken.
    ///
    /// # Panics
    ///
    /// - If `into` doesn't hold exactly the frame's bytes.
    pub fn read(&self, into: &mut [u8]) {
        let Some(frame) = self.frame else {
            return;
        };
        assert_eq!(
            into.len(),
            frame.bytes(),
            "a frame's pixels fill what they're read into"
        );
        let from = self.memory.slot(self.front);
        read_shared(from, into);
    }

    /// How many frames the game has published to the memory.
    pub fn published(&self) -> u64 {
        self.memory.header().published.load(Ordering::Acquire)
    }

    /// Whether the game's layers want the cursor grabbed, for mouse look.
    ///
    /// This is what [`Writer::set_cursor_grabbed`] last said. The client grabs its own cursor while
    /// it gives the game its input.
    pub fn cursor_grabbed(&self) -> bool {
        self.memory.header().grab.load(Ordering::Relaxed) != 0
    }
}

/// The game's end, which opens a client's memory by name and publishes frames to it.
pub struct Writer {
    /// Shared with the [`Pacer`]s it gives.
    memory: Arc<Memory>,
    /// The slot it writes. It picks the slot as it first publishes; see [`open`](Self::open).
    back: Option<u64>,
    /// Private buffer `publish` lends to its caller before copying into shared memory.
    scratch: Vec<u8>,
    /// What [`time`](Self::time) and [`set_run`](Self::set_run) said; none at first.
    times: Option<Times>,
    run: Option<Run>,
}

impl Writer {
    /// Opens the memory a client made, named `name` by [`Reader::name`].
    ///
    /// The writer picks the slot it writes, neither the client's nor the latest, as it first
    /// publishes rather than as it opens. So it writes neither of those slots even if another
    /// writer published meanwhile. A game's frame in flight does that after a client asks for the
    /// view again. This holds as long as the other writer has published its last frame by then.
    ///
    /// Fails:
    ///
    /// - with `InvalidInput` for a name that isn't a view's;
    /// - with `InvalidData` for memory not laid out as a view's, or laid out as another version of
    ///   one, as another engine's client lays it out; the error names the version;
    /// - with the OS's error if the OS can't open the memory, as when it isn't there.
    pub fn open(name: &str) -> io::Result<Self> {
        if !is_name(name) {
            let message = format!("{name:?} isn't the name of a view's memory, as gg-view-12-3 is");
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        let mut memory = Memory::open(name)?;
        if memory.len < SLOTS_AT {
            let message = format!("the memory {name:?} isn't laid out as a view's");
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        let header = memory.header();
        let magic = header.magic.load(Ordering::Acquire).to_le_bytes();
        let ours = MAGIC.to_le_bytes();
        if magic[..7] == ours[..7] && magic[7] != ours[7] {
            let message = format!(
                "the memory {name:?} is laid out as version {} of a view's, where this game's \
                 engine reads version {}",
                magic[7], ours[7]
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        let capacity = header.capacity.load(Ordering::Relaxed);
        let laid_out = magic == ours
            && capacity.is_multiple_of(SLOTS_AT as u64)
            && (capacity.checked_mul(SLOTS))
                .and_then(|slots| slots.checked_add(SLOTS_AT as u64))
                .is_some_and(|len| len <= memory.len as u64);
        if !laid_out || spare(header).is_none() {
            let message = format!("the memory {name:?} isn't laid out as a view's");
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        // Checked against the memory's length, and never read from the header again, because the
        // client could write over the header.
        memory.capacity = capacity as usize;
        Ok(Self {
            memory: Arc::new(memory),
            back: None,
            scratch: Vec::new(),
            times: None,
            run: None,
        })
    }

    /// Makes the frames it publishes from now on carry `times`, the game's frame measured last.
    ///
    /// The client's Performance panel shows them.
    pub fn time(&mut self, times: Times) {
        self.times = Some(times);
    }

    /// Makes the frames it publishes from now on carry `run`, how the game runs.
    ///
    /// A client takes the run's state from each frame instead of asking for it.
    pub fn set_run(&mut self, run: Run) {
        self.run = Some(run);
    }

    /// The size the client asks for. `None` for a size that doesn't fit in the memory.
    ///
    /// [`Reader::ask`] never asks for such a size, but a client that wrote over the header could.
    pub fn asked(&self) -> Option<[u32; 2]> {
        let size = unpack(self.memory.header().asked.load(Ordering::Relaxed));
        (fits_sides(size) && bytes(size) <= self.memory.capacity).then_some(size)
    }

    /// The client's pixels per point, as [`Reader::set_scale`] last said.
    ///
    /// `None` before the client says, and for a scale that isn't finite and positive, which only a
    /// client that wrote over the header could give.
    pub fn scale(&self) -> Option<f32> {
        let word = self.memory.header().scale.load(Ordering::Relaxed);
        let scale = f32::from_bits(word as u32);
        (scale.is_finite() && scale > 0.0).then_some(scale)
    }

    /// Says how many times the game's asset database has changed in its process.
    ///
    /// [`Reader::asset_changes`] reads it.
    pub fn set_asset_changes(&self, changes: u64) {
        let word = &self.memory.header().assets;
        word.store(changes.saturating_add(1), Ordering::Relaxed);
    }

    /// Says whether the game's layers want the cursor grabbed, for mouse look.
    ///
    /// [`Reader::cursor_grabbed`] reads it.
    pub fn set_cursor_grabbed(&self, grabbed: bool) {
        let grab = &self.memory.header().grab;
        grab.store(u64::from(grabbed), Ordering::Relaxed);
    }

    /// Gives what another thread reads to pace frames by when the client takes them.
    ///
    /// This writer publishes the frames meanwhile.
    pub fn pacer(&self) -> Pacer {
        Pacer {
            memory: self.memory.clone(),
        }
    }

    /// Publishes and returns a frame of `size`, whose pixels `fill` fills.
    ///
    /// The pixels are rows of RGBA8, sRGB-encoded and tightly packed, top row first. The frame
    /// comes from the game's frame that started at `started`, after `ticks` ticks. It was drawn
    /// from `viewpoint` with the viewport's revision `viewport_revision`.
    ///
    /// Fails with `InvalidInput` if the frame doesn't fit in the memory. Fails with `InvalidData`
    /// if the slots don't hold together, as when a client writes over the header.
    pub fn publish(
        &mut self,
        size: [u32; 2],
        ticks: u64,
        started: SystemTime,
        viewpoint: Viewpoint,
        viewport_revision: u64,
        fill: impl FnOnce(&mut [u8]),
    ) -> io::Result<Frame> {
        let published = self.try_publish(
            size,
            ticks,
            started,
            viewpoint,
            viewport_revision,
            |pixels| {
                fill(pixels);
                Ok::<(), std::convert::Infallible>(())
            },
        )?;
        match published {
            Ok(frame) => Ok(frame),
            Err(never) => match never {},
        }
    }

    /// Publishes and returns a frame of `size`, whose pixels `fill` fills, unless `fill` fails.
    ///
    /// Like [`publish`](Self::publish), except a failing `fill` returns `Ok(Err(error))` without
    /// writing shared memory or advancing the published frame, leaving the last published frame
    /// intact.
    ///
    /// # Errors
    ///
    /// - `InvalidInput` if the frame doesn't fit in the memory.
    /// - `InvalidData` if the slots don't hold together, as when a client writes over the header.
    pub fn try_publish<E>(
        &mut self,
        size: [u32; 2],
        ticks: u64,
        started: SystemTime,
        viewpoint: Viewpoint,
        viewport_revision: u64,
        fill: impl FnOnce(&mut [u8]) -> Result<(), E>,
    ) -> io::Result<Result<Frame, E>> {
        let header = self.memory.header();
        let capacity = self.memory.capacity;
        if !fits_sides(size) || bytes(size) > capacity {
            let [width, height] = size;
            let message = format!("a {width}x{height} frame doesn't fit in {capacity} bytes");
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        let len = bytes(size);
        let mixed = || {
            let message = "the view's slots don't hold together, as a client that wrote over them";
            io::Error::new(io::ErrorKind::InvalidData, message)
        };
        let back = match self.back {
            Some(back) => back,
            None => spare(header).ok_or_else(mixed)?,
        };
        if self.scratch.len() < len {
            self.scratch.resize(len, 0);
        }
        if let Err(error) = fill(&mut self.scratch[..len]) {
            return Ok(Err(error));
        }
        let slot = self.memory.slot(back);
        write_shared(slot, &self.scratch[..len]);
        // Wrapping, because a client that wrote over the header could have set it to the most.
        let number = header.published.load(Ordering::Relaxed).wrapping_add(1);
        let frame = Frame {
            size,
            number,
            ticks,
            started: nanos(started),
            published: nanos(SystemTime::now()),
            viewpoint,
            viewport_revision,
            times: self.times.filter(|times| times.number != 0),
            run: self.run.filter(|run| run.frame != 0),
        };
        let times = frame.times.unwrap_or_default().words();
        for (word, time) in header.times[back as usize].iter().zip(times) {
            word.store(time, Ordering::Relaxed);
        }
        let run = frame.run.unwrap_or_default().words();
        for (word, run) in header.runs[back as usize].iter().zip(run) {
            word.store(run, Ordering::Relaxed);
        }
        let written = &header.slots[back as usize];
        written.size.store(pack(size), Ordering::Relaxed);
        written.number.store(number, Ordering::Relaxed);
        written.ticks.store(ticks, Ordering::Relaxed);
        written.started.store(frame.started, Ordering::Relaxed);
        written.published.store(frame.published, Ordering::Relaxed);
        for (word, packed) in written.viewpoint.iter().zip(pack_viewpoint(&viewpoint)) {
            word.store(packed, Ordering::Relaxed);
        }
        written
            .viewport_revision
            .store(viewport_revision, Ordering::Relaxed);
        let mut current = header.latest.load(Ordering::Acquire);
        let latest = loop {
            let (latest, front, _) = unpack_slots(current, header);
            if latest >= SLOTS
                || front >= SLOTS
                || latest == front
                || latest == back
                || front == back
            {
                return Err(mixed());
            }
            let next = pack_slots(back, front, true);
            match header.latest.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break latest,
                Err(actual) => current = actual,
            }
        };
        header.published.store(number, Ordering::Release);
        self.back = Some(latest);
        Ok(Ok(frame))
    }
}

/// Packs `latest`, `front` and whether `latest` is `new` into [`Header::latest`].
fn pack_slots(latest: u64, front: u64, new: bool) -> u64 {
    latest | if new { NEW } else { 0 } | (front.saturating_add(1) << FRONT_SHIFT)
}

/// Unpacks `(latest, front, new)` from [`Header::latest`], falling back to `header.front` if an
/// older process wrote `latest` without `front`.
fn unpack_slots(word: u64, header: &Header) -> (u64, u64, bool) {
    let latest = u64::from(word as u32);
    let new = word & NEW != 0;
    let front = match word >> FRONT_SHIFT {
        0 => header.front.load(Ordering::Acquire),
        packed => packed - 1,
    };
    (latest, front, new)
}

/// Copies `from` into `to` through aligned relaxed atomic stores, never forming a `&mut [u8]` over
/// shared memory.
fn write_shared(to: NonNull<u8>, from: &[u8]) {
    debug_assert!(from.len().is_multiple_of(PIXEL));
    let (words, rest) = from.as_chunks::<8>();
    let mut offset = 0usize;
    for &chunk in words {
        let word = u64::from_ne_bytes(chunk);
        // SAFETY: `to` is page-aligned (`SLOTS_AT`) and holds at least `from.len()` bytes, as
        // `publish` checked against `capacity`. `offset` advances in 8-byte steps, so each pointer
        // is aligned for `AtomicU64` and within the slot.
        let dst = unsafe { &*to.as_ptr().add(offset).cast::<AtomicU64>() };
        dst.store(word, Ordering::Relaxed);
        offset += 8;
    }
    for &chunk in rest.as_chunks::<4>().0 {
        let word = u32::from_ne_bytes(chunk);
        // SAFETY: `offset` is 8-byte aligned and 4 bytes remain within the slot, as RGBA8 frames
        // are multiples of 4 bytes.
        let dst = unsafe { &*to.as_ptr().add(offset).cast::<AtomicU32>() };
        dst.store(word, Ordering::Relaxed);
        offset += 4;
    }
}

/// Copies `into.len()` bytes from `from` into `into` through aligned relaxed atomic loads, never
/// forming a `&[u8]` over shared memory.
fn read_shared(from: NonNull<u8>, into: &mut [u8]) {
    debug_assert!(into.len().is_multiple_of(PIXEL));
    let (words, rest) = into.as_chunks_mut::<8>();
    let mut offset = 0usize;
    for chunk in words {
        // SAFETY: `from` is page-aligned (`SLOTS_AT`) and holds at least `into.len()` bytes, as
        // `take` checked against `capacity`. `offset` advances in 8-byte steps, so each pointer is
        // aligned for `AtomicU64` and within the slot.
        let src = unsafe { &*from.as_ptr().add(offset).cast::<AtomicU64>() };
        *chunk = src.load(Ordering::Relaxed).to_ne_bytes();
        offset += 8;
    }
    for chunk in rest.as_chunks_mut::<4>().0 {
        // SAFETY: `offset` is 8-byte aligned and 4 bytes remain within the slot, as RGBA8 frames
        // are multiples of 4 bytes.
        let src = unsafe { &*from.as_ptr().add(offset).cast::<AtomicU32>() };
        *chunk = src.load(Ordering::Relaxed).to_ne_bytes();
        offset += 4;
    }
}

/// The slot that's neither the latest frame's nor the client's.
///
/// `None` if those two don't hold together, as when a client wrote over them.
fn spare(header: &Header) -> Option<u64> {
    if header.front.load(Ordering::Acquire) >= SLOTS {
        return None;
    }
    let (latest, front, _) = unpack_slots(header.latest.load(Ordering::Acquire), header);
    // The slots are 0, 1 and 2.
    (latest < SLOTS && front < SLOTS && latest != front).then(|| SLOTS - latest - front)
}

/// What a game reads to pace its frames by when the client takes them.
///
/// The game runs one frame ahead of the client. It makes a frame while the client holds the one
/// before, then publishes it once the client has taken that one ([`wait_taken`](Self::wait_taken)).
/// So a frame's time needn't fit between two of the client's, and the game makes no frame the
/// client skips.
#[derive(Clone)]
pub struct Pacer {
    memory: Arc<Memory>,
}

impl Pacer {
    /// Waits at most `timeout` for the client to take frame `number` or a later one. Returns how
    /// long it waited.
    ///
    /// It polls, because the client is another process. A poll every 100 µs costs little next to
    /// a frame's time and keeps the wait's overshoot well under a 120 Hz display's 8.3 ms.
    pub fn wait_taken(&self, number: u64, timeout: Duration) -> Duration {
        let start = Instant::now();
        while self.taken() < number && start.elapsed() < timeout {
            std::thread::sleep(Duration::from_micros(100));
        }
        start.elapsed()
    }

    /// How many frames the game has published. This is also the last frame's number.
    pub fn published(&self) -> u64 {
        self.memory.header().published.load(Ordering::Acquire)
    }

    /// The number of the frame the client took last. 0 before it has taken one.
    pub fn taken(&self) -> u64 {
        self.memory.header().taken.load(Ordering::Acquire)
    }
}

/// The bytes of the pixels of a frame of `size`.
fn bytes([width, height]: [u32; 2]) -> usize {
    (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(PIXEL)
}

/// Whether each side of `size` is 1 to [`MAX_SIDE`] pixels.
fn fits_sides(size: [u32; 2]) -> bool {
    size.iter().all(|&side| (1..=MAX_SIDE).contains(&side))
}

/// `size` in a word, width high.
fn pack([width, height]: [u32; 2]) -> u64 {
    u64::from(width) << 32 | u64::from(height)
}

fn unpack(packed: u64) -> [u32; 2] {
    [(packed >> 32) as u32, packed as u32]
}

/// `viewpoint` in words.
///
/// - Its projection's kind: 0 orthographic or 1 perspective.
/// - Its projection's three numbers, then its rotation, each as an `f32`'s bits. A perspective
///   projection's third number is 0.
/// - Its position, each coordinate as an `f64`'s bits, low word first.
fn pack_viewpoint(viewpoint: &Viewpoint) -> [u32; VIEWPOINT_WORDS] {
    let (kind, projection) = match viewpoint.projection {
        Projection::Orthographic { height, near, far } => (0, [height, near, far]),
        Projection::Perspective { fov, near } => (1, [fov, near, 0.0]),
    };
    let numbers = projection.iter().chain(&viewpoint.rotation);
    let position =
        (viewpoint.position.iter()).flat_map(|x| [x.to_bits() as u32, (x.to_bits() >> 32) as u32]);
    let mut words = [kind; VIEWPOINT_WORDS];
    let bits = numbers.map(|number| number.to_bits()).chain(position);
    for (word, bits) in words[1..].iter_mut().zip(bits) {
        *word = bits;
    }
    words
}

/// The viewpoint [`pack_viewpoint`] packed into `words`.
///
/// `None` for an unknown projection or a number that isn't finite.
fn unpack_viewpoint(words: [u32; VIEWPOINT_WORDS]) -> Option<Viewpoint> {
    let [kind, a, b, c, i, j, k, w, position @ ..] = words;
    let [a, b, c, i, j, k, w] = [a, b, c, i, j, k, w].map(f32::from_bits);
    let wide = |at: usize| {
        f64::from_bits(u64::from(position[2 * at]) | (u64::from(position[2 * at + 1]) << 32))
    };
    let [x, y, z] = [0, 1, 2].map(wide);
    let projection = match kind {
        0 => Projection::Orthographic {
            height: a,
            near: b,
            far: c,
        },
        1 => Projection::Perspective { fov: a, near: b },
        _ => return None,
    };
    let viewpoint = Viewpoint {
        position: [x, y, z],
        rotation: [i, j, k, w],
        projection,
    };
    viewpoint.is_finite().then_some(viewpoint)
}

/// `time` in nanoseconds since the Unix epoch. 0 for a time before the epoch.
fn nanos(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
}

/// Whether `name` names a view's memory, the way [`Memory::create`] names it.
///
/// Such a name is `gg-view-`, then the process's ID and a number, each in decimal digits.
fn is_name(name: &str) -> bool {
    let digits = |part: &str| {
        !part.is_empty() && part.len() <= 10 && part.bytes().all(|b| b.is_ascii_digit())
    };
    name.strip_prefix("gg-view-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(pid, number)| digits(pid) && digits(number))
}

/// The memories this process has made. The count numbers their names.
static MADE: AtomicU32 = AtomicU32::new(0);

/// Memory shared with another process, mapped into this one, by its name.
///
/// Except on Windows, a process can shrink the POSIX object once it's mapped. Any of the user's own
/// processes can. A read or write past the new end then faults with `SIGBUS`, which ends this
/// process. That is a crash, not a read of anything else, as DEFECTS.md says. On Windows the
/// mapping keeps its size.
struct Memory {
    name: String,
    base: NonNull<u8>,
    len: usize,
    /// The bytes of each slot, as this end checked them. 0 until then.
    capacity: usize,
    /// The mapping, open while it's mapped. `Memory`'s drop unmaps it before its fields drop.
    #[cfg(windows)]
    _handle: windows::Handle,
    /// Whether this process made it and its name hasn't been removed.
    #[cfg(not(windows))]
    named: bool,
}

// SAFETY: the memory is reached only through atomics and copies, from whichever thread has the
// `Memory`. The other process reaches it whichever thread this process uses.
unsafe impl Send for Memory {}

// SAFETY: through a shared `Memory`, threads reach only the header, whose fields are atomic. A
// slot's pixels are written only through a `&mut Writer`. They are read only through the `Reader`,
// which owns its memory.
unsafe impl Sync for Memory {}

impl Memory {
    fn header(&self) -> &Header {
        // SAFETY: `Memory::create` and `Memory::open` guarantee `self.len >= SLOTS_AT`, which is
        // at least `size_of::<Header>()`. The mapping is page-aligned and lives as long as `self`,
        // and each field is atomic so it may change underneath the reference.
        unsafe { self.base.cast::<Header>().as_ref() }
    }

    /// Where slot `slot`'s pixels begin.
    fn slot(&self, slot: u64) -> NonNull<u8> {
        assert!(slot < SLOTS, "a view has {SLOTS} slots");
        // SAFETY: the slot and its capacity's bytes are within the memory. This end checked the
        // capacity against the memory's length.
        unsafe { self.base.add(SLOTS_AT + slot as usize * self.capacity) }
    }
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::ptr::{self, NonNull};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION,
        MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE,
        UnmapViewOfFile, VirtualQuery,
    };

    use super::{MADE, Memory, SLOTS_AT};

    /// A file mapping's handle, closed as it drops.
    pub(super) struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is open, and nothing else closes it.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The mapping's name on Windows for `name`: in the session's namespace, as UTF-16 ending in 0.
    fn wide(name: &str) -> Vec<u16> {
        format!("Local\\{name}").encode_utf16().chain([0]).collect()
    }

    impl Memory {
        /// Makes `len` bytes of memory, zeroed, named for this process.
        pub(super) fn create(len: usize) -> io::Result<Self> {
            assert!(len >= SLOTS_AT, "a view's memory holds at least its header");
            let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("gg-view-{}-{made}", std::process::id());
            let wide = wide(&name);
            let len64 = len as u64;
            // SAFETY: the name is a string ending in 0, which outlives the call. The paging file
            // backs the mapping, because `INVALID_HANDLE_VALUE` asks for that.
            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    ptr::null(),
                    PAGE_READWRITE,
                    (len64 >> 32) as u32,
                    len64 as u32,
                    wide.as_ptr(),
                )
            };
            if handle == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: called right after the call whose error it reads.
            let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            let handle = Handle(handle);
            if existed {
                let message = format!("the memory {name:?} is there already");
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, message));
            }
            let (base, mapped) = map(&handle)?;
            let memory = Self {
                name,
                base,
                len,
                capacity: 0,
                _handle: handle,
            };
            if mapped < len {
                let message = format!(
                    "the mapping for {:?} is shorter than requested",
                    memory.name
                );
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            Ok(memory)
        }

        /// Opens the memory named `name`.
        pub(super) fn open(name: &str) -> io::Result<Self> {
            let wide = wide(name);
            // SAFETY: the name is a string ending in 0, which outlives the call.
            let handle =
                unsafe { OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, wide.as_ptr()) };
            if handle == 0 {
                return Err(io::Error::last_os_error());
            }
            let handle = Handle(handle);
            let (base, len) = map(&handle)?;
            let memory = Self {
                name: name.to_owned(),
                base,
                len,
                capacity: 0,
                _handle: handle,
            };
            if memory.len < SLOTS_AT {
                let message = format!("the memory {name:?} isn't laid out as a view's");
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            Ok(memory)
        }

        /// Nothing: the mapping goes with its last handle.
        pub(super) fn unlink(&mut self) {}
    }

    /// Maps all of `handle`'s mapping, and returns its address and its length in whole pages.
    fn map(handle: &Handle) -> io::Result<(NonNull<u8>, usize)> {
        // SAFETY: the handle is an open file mapping. A length of 0 maps all of it.
        let view = unsafe { MapViewOfFile(handle.0, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0) };
        let Some(base) = NonNull::new(view.Value.cast::<u8>()) else {
            return Err(io::Error::last_os_error());
        };
        // SAFETY: the struct is plain integers and pointers, for which zeros are valid.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = size_of::<MEMORY_BASIC_INFORMATION>();
        // SAFETY: `base` is the start of the view just mapped, and `info` is as large as told.
        let queried = unsafe { VirtualQuery(view.Value, &raw mut info, size) };
        if queried == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: the view was mapped above and is unmapped once.
            unsafe { UnmapViewOfFile(view) };
            return Err(error);
        }
        Ok((base, info.RegionSize))
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            let view = MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.base.as_ptr().cast(),
            };
            // SAFETY: the view was mapped as the memory was made or opened. Nothing refers to it
            // past `self`. It's unmapped once, before its handle closes.
            unsafe { UnmapViewOfFile(view) };
        }
    }

    /// A shared-memory object of arbitrary byte size, kept alive until dropped.
    #[cfg(test)]
    pub(super) struct RawShm {
        pub(super) name: String,
        _handle: Handle,
    }

    #[cfg(test)]
    pub(super) fn create_raw(len: usize) -> io::Result<RawShm> {
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("gg-view-{}-{made}", std::process::id());
        let wide = wide(&name);
        // Windows rejects a 0-byte paging-file mapping with `ERROR_INVALID_PARAMETER`, so map at
        // least 1 byte to exercise undersized mappings.
        let len64 = len.max(1) as u64;
        // SAFETY: the name is a string ending in 0, which outlives the call. The paging file backs
        // the mapping because `INVALID_HANDLE_VALUE` asks for that.
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                (len64 >> 32) as u32,
                len64 as u32,
                wide.as_ptr(),
            )
        };
        if handle == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: called right after the call whose error it reads.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let handle = Handle(handle);
        if existed {
            let message = format!("the memory {name:?} is there already");
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, message));
        }
        Ok(RawShm {
            name,
            _handle: handle,
        })
    }
}

#[cfg(not(windows))]
mod posix {
    use std::io;
    use std::ptr::{self, NonNull};

    use rustix::fd::AsFd;
    use rustix::fs::{Mode, fstat, ftruncate};
    use rustix::io::Errno;
    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
    use rustix::shm;

    use super::{MADE, Memory, SLOTS_AT};

    /// The object's POSIX name for `name`: `name` after a slash.
    fn path(name: &str) -> String {
        format!("/{name}")
    }

    impl Memory {
        /// Makes `len` bytes of memory, zeroed, named for this process.
        ///
        /// It replaces an object of that name left by another process. That process had this
        /// process's ID and has ended.
        pub(super) fn create(len: usize) -> io::Result<Self> {
            assert!(len >= SLOTS_AT, "a view's memory holds at least its header");
            let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("gg-view-{}-{made}", std::process::id());
            let flags = shm::OFlags::CREATE | shm::OFlags::EXCL | shm::OFlags::RDWR;
            let mode = Mode::RUSR | Mode::WUSR;
            let fd = match shm::open(path(&name), flags, mode) {
                Err(Errno::EXIST) => {
                    shm::unlink(path(&name))?;
                    shm::open(path(&name), flags, mode)?
                }
                opened => opened?,
            };
            let made = ftruncate(&fd, len as u64)
                .and_then(|()| reserve(&fd, len))
                .and_then(|()| map(&fd, len));
            let base = match made {
                Ok(base) => base,
                Err(error) => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the mapping's own error is returned; a name left behind is \
                                  replaced by a later process given this ID"
                    )]
                    let _ = shm::unlink(path(&name));
                    return Err(error.into());
                }
            };
            Ok(Self {
                name,
                base,
                len,
                capacity: 0,
                named: true,
            })
        }

        /// Opens the memory named `name`.
        pub(super) fn open(name: &str) -> io::Result<Self> {
            let fd = shm::open(path(name), shm::OFlags::RDWR, Mode::empty())?;
            let len = usize::try_from(fstat(&fd)?.st_size).unwrap_or(0);
            if len < SLOTS_AT {
                let message = format!("the memory {name:?} isn't laid out as a view's");
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
            let base = map(&fd, len)?;
            Ok(Self {
                name: name.to_owned(),
                base,
                len,
                capacity: 0,
                named: false,
            })
        }

        /// Removes the memory's name, if this process made it and hasn't removed it.
        pub(super) fn unlink(&mut self) {
            if self.named {
                self.named = false;
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a name already gone needs no removing, and a drop can do no more"
                )]
                let _ = shm::unlink(path(&self.name));
            }
        }
    }

    /// Reserves the `len` bytes of the object `fd` opens.
    ///
    /// Otherwise Linux's `/dev/shm` backs the bytes only as they're first written. Once `/dev/shm`
    /// is full, that first write fails with `SIGBUS`.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn reserve(fd: &impl AsFd, len: usize) -> Result<(), Errno> {
        rustix::fs::fallocate(fd, rustix::fs::FallocateFlags::empty(), 0, len as u64)
    }

    /// Does nothing outside Linux. The reservation is for Linux's `/dev/shm`.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn reserve(_: &impl AsFd, _: usize) -> Result<(), Errno> {
        Ok(())
    }

    /// Maps `len` bytes of the object `fd` opens, shared.
    fn map(fd: &impl AsFd, len: usize) -> Result<NonNull<u8>, Errno> {
        if len == 0 {
            return Err(Errno::INVAL);
        }
        let flags = ProtFlags::READ | ProtFlags::WRITE;
        // SAFETY: this is a new mapping, where the OS picks, of an object the descriptor opens.
        // The mapping outlives the descriptor, and is unmapped once, as the memory drops.
        let base = unsafe { mmap(ptr::null_mut(), len, flags, MapFlags::SHARED, fd, 0) }?;
        NonNull::new(base.cast::<u8>()).ok_or(Errno::INVAL)
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            self.unlink();
            // SAFETY: the mapping was made as the memory was made or opened. Nothing refers to it
            // past `self`. It's unmapped once.
            unsafe {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "it fails only for a range never mapped, which the mapping rules out"
                )]
                let _ = munmap(self.base.as_ptr().cast(), self.len);
            }
        }
    }

    /// A shared-memory object of arbitrary byte size, unlinked when dropped.
    #[cfg(test)]
    pub(super) struct RawShm {
        pub(super) name: String,
    }

    #[cfg(test)]
    impl Drop for RawShm {
        fn drop(&mut self) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a test object already gone needs no removing"
            )]
            let _ = shm::unlink(path(&self.name));
        }
    }

    #[cfg(test)]
    pub(super) fn create_raw(len: usize) -> io::Result<RawShm> {
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("gg-view-{}-{made}", std::process::id());
        let flags = shm::OFlags::CREATE | shm::OFlags::EXCL | shm::OFlags::RDWR;
        let mode = Mode::RUSR | Mode::WUSR;
        let fd = match shm::open(path(&name), flags, mode) {
            Err(Errno::EXIST) => {
                shm::unlink(path(&name))?;
                shm::open(path(&name), flags, mode)?
            }
            opened => opened?,
        };
        if len > 0
            && let Err(error) = ftruncate(&fd, len as u64)
        {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the truncation's own error is returned"
            )]
            let _ = shm::unlink(path(&name));
            return Err(error.into());
        }
        Ok(RawShm { name })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray(level: u8) -> impl FnOnce(&mut [u8]) {
        move |pixels| pixels.fill(level)
    }

    /// The engine's default viewpoint.
    const SEEN: Viewpoint = Viewpoint {
        position: [0.0; 3],
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: Projection::Orthographic {
            height: 2.0,
            near: -1.0,
            far: 1.0,
        },
    };

    #[test]
    fn the_client_takes_the_latest_frame_the_game_published() {
        let mut reader = Reader::create(4, 2).expect("memory for a view");
        assert_eq!(reader.asked(), [4, 2]);
        let mut writer = Writer::open(reader.name()).expect("the memory, by its name");
        assert_eq!(writer.asked(), Some([4, 2]));
        let pacer = writer.pacer();
        assert_eq!((pacer.published(), pacer.taken()), (0, 0));
        assert_eq!(reader.take(), None);
        let started = UNIX_EPOCH + std::time::Duration::from_secs(1);
        let first = (writer.publish([4, 2], 7, started, SEEN, 0, gray(10))).expect("a frame");
        assert_eq!(
            (first.number, first.ticks, first.started),
            (1, 7, 1_000_000_000)
        );
        assert_eq!((pacer.published(), pacer.taken()), (1, 0));
        let second = (writer.publish([2, 2], 8, started, SEEN, 0, gray(20))).expect("a smaller");
        assert_eq!(
            reader.take(),
            Some(second),
            "the latest, past the one it skipped"
        );
        assert_eq!((pacer.published(), pacer.taken()), (2, 2));
        let mut pixels = vec![0; second.bytes()];
        reader.read(&mut pixels);
        assert_eq!(pixels, [20; 16]);
        assert_eq!(reader.take(), None, "nothing new");
        // The game writes into neither the slot read nor the latest, however often it publishes.
        for level in 30..40 {
            writer
                .publish([4, 2], 9, started, SEEN, 0, gray(level))
                .expect("a frame");
        }
        reader.read(&mut pixels);
        assert_eq!(pixels, [20; 16], "the frame taken stays as it was");
        let last = reader.take().expect("the latest");
        assert_eq!(last.number, 12);
        let mut pixels = vec![0; last.bytes()];
        reader.read(&mut pixels);
        assert_eq!(pixels, [39; 32]);
        assert_eq!(reader.published(), 12);
    }

    #[test]
    fn a_game_that_opens_the_memory_again_writes_the_slot_neither_end_has() {
        let mut reader = Reader::create(1, 1).expect("memory for a view");
        let mut first = Writer::open(reader.name()).expect("the memory");
        first
            .publish([1, 1], 0, SystemTime::now(), SEEN, 0, gray(1))
            .expect("a frame");
        reader.take().expect("the frame");
        first
            .publish([1, 1], 0, SystemTime::now(), SEEN, 0, gray(2))
            .expect("a frame");
        drop(first);
        let mut again = Writer::open(reader.name()).expect("the memory again");
        again
            .publish([1, 1], 0, SystemTime::now(), SEEN, 0, gray(3))
            .expect("a frame");
        let mut pixel = [0; 4];
        reader.read(&mut pixel);
        assert_eq!(pixel, [1; 4], "the frame taken stays as it was");
        assert_eq!(reader.take().map(|frame| frame.number), Some(3));
        reader.read(&mut pixel);
        assert_eq!(pixel, [3; 4]);
    }

    /// Like a game's frame in flight publishing after a client has asked for the view again. The
    /// new request opened a writer of its own meanwhile.
    #[test]
    fn a_writer_opened_while_another_publishes_writes_the_slot_neither_end_has() {
        let mut reader = Reader::create(1, 1).expect("memory for a view");
        let mut first = Writer::open(reader.name()).expect("the memory");
        first
            .publish([1, 1], 0, SystemTime::now(), SEEN, 0, gray(1))
            .expect("a frame");
        let mut again = Writer::open(reader.name()).expect("the memory again");
        first
            .publish([1, 1], 0, SystemTime::now(), SEEN, 0, gray(2))
            .expect("the frame in flight");
        drop(first);
        assert_eq!(reader.take().map(|frame| frame.number), Some(2));
        again
            .publish([1, 1], 0, SystemTime::now(), SEEN, 0, gray(3))
            .expect("a frame");
        let mut pixel = [0; 4];
        reader.read(&mut pixel);
        assert_eq!(pixel, [2; 4], "the frame taken stays as it was");
        assert_eq!(reader.take().map(|frame| frame.number), Some(3));
        reader.read(&mut pixel);
        assert_eq!(pixel, [3; 4]);
    }

    #[test]
    fn frames_fit_in_the_memory_or_are_refused() {
        assert!(Reader::create(0, 1).is_err());
        assert!(Reader::create(1, MAX_SIDE + 1).is_err());
        let reader = Reader::create(64, 64).expect("memory for a view");
        assert!(reader.ask([32, 128]), "as many pixels fit");
        assert_eq!(reader.asked(), [32, 128]);
        assert!(!reader.ask([65, 64]));
        assert!(!reader.ask([0, 64]));
        assert_eq!(
            reader.asked(),
            [32, 128],
            "a size that doesn't fit isn't asked"
        );
        let mut writer = Writer::open(reader.name()).expect("the memory");
        assert_eq!(writer.asked(), Some([32, 128]));
        let refused = writer.publish([65, 64], 0, SystemTime::now(), SEEN, 0, gray(0));
        assert_eq!(
            refused.map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidInput)
        );
        // Sizes a client that writes over the header could ask for.
        let asked = &reader.memory.header().asked;
        for wrong in [[0, 64], [65, 64]] {
            asked.store(pack(wrong), Ordering::Relaxed);
            assert_eq!(writer.asked(), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_frame_carries_the_viewpoint_it_was_drawn_from_and_its_viewport_revision() {
        let mut reader = Reader::create(1, 1).expect("memory for a view");
        let mut writer = Writer::open(reader.name()).expect("the memory");
        // 1,000 km out, with its position in `f64`. `f32` would round it to 1,000,000.3125.
        let perspective = Viewpoint {
            position: [1_000_000.3, -2.5, 3.0],
            rotation: [0.0, 0.6, 0.0, 0.8],
            projection: Projection::Perspective {
                fov: std::f32::consts::FRAC_PI_3,
                near: 0.01,
            },
        };
        for (viewpoint, revision) in [(SEEN, 0), (perspective, 7), (SEEN, u64::MAX)] {
            let published = writer
                .publish([1, 1], 0, SystemTime::now(), viewpoint, revision, gray(0))
                .expect("a frame");
            let taken = reader.take().expect("the frame");
            assert_eq!(
                (taken.viewpoint, taken.viewport_revision),
                (viewpoint, revision)
            );
            assert_eq!(taken, published);
        }
    }

    /// A frame carries the game's times and how it ran, each as said before it's published. Before
    /// either is said, it carries none of it.
    #[test]
    fn a_frame_carries_the_times_and_the_run_said_before_it() {
        let mut reader = Reader::create(1, 1).expect("memory for a view");
        let mut writer = Writer::open(reader.name()).expect("the memory");
        let mut publish = |writer: &mut Writer| {
            let published = writer.publish([1, 1], 0, SystemTime::now(), SEEN, 0, gray(0));
            let taken = reader.take().expect("the frame");
            assert_eq!(Ok(taken), published.map_err(|error| error.kind()));
            taken
        };
        let before = publish(&mut writer);
        assert_eq!((before.times, before.run), (None, None), "before any");
        let times = Times {
            number: 3,
            frame: 4_000_000,
            gpu: 1_000_000,
            triangles: 12,
            ..Times::default()
        };
        writer.time(times);
        assert_eq!(publish(&mut writer).times, Some(times));
        for (paused, stopped) in [(false, false), (true, false), (false, true), (true, true)] {
            let run = Run {
                frame: 9,
                paused,
                stopped,
            };
            writer.set_run(run);
            assert_eq!(publish(&mut writer).run, Some(run));
        }
    }

    /// Each of the header's fields reads across its ends, as the other end last said.
    ///
    /// - The client reads whether the game wants the cursor grabbed. Before the game says, the
    ///   cursor is not grabbed.
    /// - The game reads the client's scale, and none before or of a scale that can't be.
    /// - The client reads the game's count of its asset database's changes, from 0, and none
    ///   before the game says.
    #[test]
    fn the_headers_fields_read_across_its_ends() {
        let reader = Reader::create(1, 1).expect("memory for a view");
        let writer = Writer::open(reader.name()).expect("the memory");
        assert!(!reader.cursor_grabbed());
        writer.set_cursor_grabbed(true);
        assert!(reader.cursor_grabbed());
        writer.set_cursor_grabbed(false);
        assert!(!reader.cursor_grabbed());
        assert_eq!(writer.scale(), None, "before the client says");
        reader.set_scale(2.0);
        assert_eq!(writer.scale(), Some(2.0));
        for refused in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            reader.set_scale(refused);
            assert_eq!(writer.scale(), None, "{refused}");
        }
        assert_eq!(reader.asset_changes(), None, "before the game says");
        writer.set_asset_changes(0);
        assert_eq!(reader.asset_changes(), Some(0));
        writer.set_asset_changes(3);
        assert_eq!(reader.asset_changes(), Some(3));
    }

    /// Frames like a game publishes when it writes over the header, or when its camera is at no
    /// finite place.
    #[test]
    fn a_frame_whose_viewpoint_doesnt_hold_together_is_refused() {
        let mut reader = Reader::create(1, 1).expect("memory for a view");
        let mut writer = Writer::open(reader.name()).expect("the memory");
        let now = SystemTime::now();
        writer
            .publish([1, 1], 0, now, SEEN, 0, gray(0))
            .expect("a frame");
        let header = reader.memory.header();
        let (slot, ..) = unpack_slots(header.latest.load(Ordering::Relaxed), header);
        let latest = &header.slots[slot as usize];
        latest.viewpoint[0].store(2, Ordering::Relaxed);
        assert_eq!(reader.take(), None, "a projection there's none of");
        assert_eq!(reader.frame(), None);
        let nowhere = Viewpoint {
            position: [f64::from(f32::NAN), 0.0, 0.0],
            ..SEEN
        };
        let unbounded = Viewpoint {
            projection: Projection::Perspective {
                fov: 1.0,
                near: f32::INFINITY,
            },
            ..SEEN
        };
        for viewpoint in [nowhere, unbounded] {
            writer
                .publish([1, 1], 0, now, viewpoint, 0, gray(0))
                .expect("a frame");
            assert_eq!(reader.take(), None, "{viewpoint:?}");
        }
        writer
            .publish([1, 1], 0, now, SEEN, 1, gray(0))
            .expect("a frame");
        let next = reader.take().map(|frame| frame.viewport_revision);
        assert_eq!(next, Some(1), "the next that holds together");
    }

    #[test]
    fn only_a_views_memory_opens() {
        for name in [
            "",
            "gg-view-",
            "gg-view-1",
            "gg-view-1-",
            "gg-view-a-1",
            "other-1-2",
            "gg-view-1-2-3",
        ] {
            let opened = Writer::open(name).map(|_| ());
            assert_eq!(
                opened.map_err(|error| error.kind()),
                Err(io::ErrorKind::InvalidInput),
                "{name:?}"
            );
        }
        assert!(Writer::open("gg-view-0-4294967295").is_err(), "not there");
        // Memory like a client makes when its engine predates viewpoints in frames.
        let reader = Reader::create(1, 1).expect("memory for a view");
        let older = u64::from_le_bytes(*b"ggview\0\x01");
        reader.memory.header().magic.store(older, Ordering::Release);
        let refused = Writer::open(reader.name()).map(|_| ()).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
        assert!(refused.to_string().contains("version 1 "), "{refused}");
    }

    #[test]
    fn a_tiny_shared_memory_object_is_refused_before_reading_its_header() {
        #[cfg(windows)]
        let make = windows::create_raw;
        #[cfg(not(windows))]
        let make = posix::create_raw;

        for tiny in [0, 16, size_of::<Header>() - 1] {
            let raw = make(tiny).expect("raw shared memory");
            let refused = Writer::open(&raw.name).map(|_| ()).unwrap_err();
            assert_eq!(
                refused.kind(),
                io::ErrorKind::InvalidData,
                "tiny={tiny}: {refused}"
            );
        }

        // A freshly created POSIX shm object without `ftruncate` has `st_size == 0` on both Linux
        // and macOS (where `ftruncate` rounds up to a page), so `Memory::open` itself rejects it.
        #[cfg(not(windows))]
        {
            let raw = make(0).expect("empty raw shared memory");
            let refused = Memory::open(&raw.name).map(|_| ()).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidData, "{refused}");
        }
    }

    /// Concurrent `Reader::take` and repeated `Writer::open` + `publish` hand off slots atomically
    /// without ever picking the reader's front slot or tearing a frame.
    #[test]
    fn concurrent_reader_takes_and_reopened_writers_never_collide_on_slots() {
        let mut reader = Reader::create(16, 16).expect("memory for a view");
        let name = reader.name().to_owned();
        {
            let mut probe = Writer::open(&name).expect("probe writer");
            let oversized =
                probe.publish([u32::MAX, u32::MAX], 0, SystemTime::now(), SEEN, 0, |_| {});
            assert_eq!(
                oversized.map_err(|error| error.kind()),
                Err(io::ErrorKind::InvalidInput)
            );
        }
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = Arc::clone(&done);
        let publishing = std::thread::spawn(move || {
            for round in 0..400u64 {
                let mut writer = Writer::open(&name).expect("reopened writer");
                for step in 0..3u64 {
                    let tag = ((round * 3 + step) % 251 + 1) as u8;
                    writer
                        .publish([16, 16], round, SystemTime::now(), SEEN, step, gray(tag))
                        .expect("published cleanly without slot collision");
                }
            }
            stop.store(true, Ordering::Release);
        });
        let mut buf = vec![0u8; 16 * 16 * PIXEL];
        while !done.load(Ordering::Acquire) {
            if reader.take().is_some() {
                reader.read(&mut buf);
                let first = buf[0];
                assert_ne!(first, 0);
                assert!(
                    buf.iter().all(|&b| b == first),
                    "frame tore while writer reopened"
                );
            }
        }
        publishing.join().expect("publisher finished");
        if reader.take().is_some() {
            reader.read(&mut buf);
            let first = buf[0];
            assert!(buf.iter().all(|&b| b == first));
        }
    }

    #[test]
    fn a_failed_fill_publishes_no_frame() {
        let mut reader = Reader::create(4, 2).expect("memory for a view");
        let mut writer = Writer::open(reader.name()).expect("writer");
        let pacer = writer.pacer();
        let started = SystemTime::now();

        let first = writer
            .publish([4, 2], 7, started, SEEN, 1, gray(10))
            .expect("first frame");
        assert_eq!(first.number, 1);
        assert_eq!(pacer.published(), 1);
        assert_eq!(reader.take().map(|frame| frame.number), Some(1));

        let failed = writer
            .try_publish([4, 2], 8, started, SEEN, 2, |pixels| {
                pixels.fill(99);
                Err("readback failed")
            })
            .expect("memory layout valid");
        assert_eq!(failed, Err("readback failed"));
        assert_eq!(pacer.published(), 1, "published counter must not advance");
        assert!(
            reader.take().is_none(),
            "failed fill must not expose stale or partial pixels"
        );

        let second = writer
            .try_publish([4, 2], 9, started, SEEN, 3, |pixels| {
                gray(20)(pixels);
                Ok::<(), &str>(())
            })
            .expect("memory layout valid")
            .expect("subsequent publish succeeds");
        assert_eq!(second.number, 2);
        let taken = reader.take().expect("second frame published");
        assert_eq!(taken.number, 2);
        let mut pixels = vec![0; 4 * 2 * PIXEL];
        reader.read(&mut pixels);
        assert!(pixels.iter().all(|&b| b == 20));
    }
}
