//! Persistent entity IDs. Files, operations, diagnostics and the tool API name an entity by its ID.
//! Each world draws IDs from its own stream and finds its entities by them.

use std::fmt;
use std::num::NonZeroU64;
use std::str::FromStr;

use gg_core::{Error, Result};
use gg_diag::About;

use super::{Entity, World};
use crate::codes;

/// An entity's persistent ID, which files, operations, diagnostics and the tool API name it by.
///
/// Its [`Entity`] handle is the world's own. Where an entity's ID comes from:
///
/// - A world draws one at random for each entity code spawns.
/// - A loaded scene's entities keep their IDs.
/// - A placed prefab's entities get IDs mixed from the prefab's own.
///
/// No two living entities share an ID.
///
/// An ID is written as 16 lowercase hex digits, such as `5f3a9c0e12b47d68`. So IDs sort as text and
/// never read as a handle. An ID is parsed only from that text.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntityId(NonZeroU64);

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl fmt::Debug for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl EntityId {
    /// The ID with this [`get`](Self::get) number; `None` for 0.
    #[doc(hidden)]
    pub fn new(number: u64) -> Option<Self> {
        NonZeroU64::new(number).map(Self)
    }

    /// The ID's number, never 0.
    #[doc(hidden)]
    pub fn get(self) -> u64 {
        self.0.get()
    }
}

/// Parses an ID exactly as `Display` writes one: 16 lowercase hex digits, not all zero.
///
/// So each ID has one text. Fails with `ecs.bad_id` for any other text.
impl FromStr for EntityId {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        let n = (text.len() == 16 && text.bytes().all(hex))
            .then(|| u64::from_str_radix(text, 16).ok())
            .flatten()
            .and_then(NonZeroU64::new);
        n.map(Self).ok_or_else(|| {
            Error::new(
                codes::ECS_BAD_ID,
                format!(
                    "`{text}` isn't an entity's ID: an ID is 16 lowercase hex digits, not all \
                     zero, such as `5f3a9c0e12b47d68`"
                ),
            )
        })
    }
}

/// What SplitMix64's state steps by.
const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;

/// Steps `state` and returns the stream's next number, by Sebastiano Vigna's SplitMix64
/// (<https://prng.di.unimi.it/splitmix64.c>).
///
/// The state steps by an odd constant, so it visits all 2^64 values before repeating. The mix is a
/// bijection, so a stream gives 2^64 different numbers before repeating. The mix can be undone, so
/// one number gives away the rest of its stream: the numbers are not secrets.
#[doc(hidden)]
pub fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(GAMMA);
    mix64(*state)
}

/// SplitMix64's mix: xorshifts and odd multiplications.
///
/// The mix is a bijection of the 64-bit numbers. It spreads each bit of `z` over all the bits.
#[doc(hidden)]
pub fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(MIX[0]);
    z = (z ^ (z >> 27)).wrapping_mul(MIX[1]);
    z ^ (z >> 31)
}

/// [`mix64`]'s odd multipliers, in order.
const MIX: [u64; 2] = [0xbf58_476d_1ce4_e5b9, 0x94d0_49bb_1331_11eb];

/// The number [`mix64`] mixes to `z`.
///
/// Each step is undone, last first. `y = x ^ (x >> k)` is undone by
/// `x = y ^ (y >> k) ^ (y >> 2k) ^ ...`. An odd multiplication is undone by the inverse modulo
/// 2^64.
#[cfg(feature = "dev")]
fn unmix64(mut z: u64) -> u64 {
    fn unshift(y: u64, k: u32) -> u64 {
        let mut x = y;
        let mut by = k;
        while by < 64 {
            x ^= y >> by;
            by += k;
        }
        x
    }
    z = unshift(z, 31).wrapping_mul(inverse(MIX[1]));
    z = unshift(z, 27).wrapping_mul(inverse(MIX[0]));
    unshift(z, 30)
}

/// The inverse of odd `c` modulo 2^64, by Newton's iteration `x = x(2 - cx)`.
///
/// Each step doubles the right bits. `c` is its own inverse modulo 8, and five steps reach 96 bits.
#[cfg(feature = "dev")]
const fn inverse(c: u64) -> u64 {
    let mut x = c;
    let mut step = 0;
    while step < 5 {
        x = x.wrapping_mul(2u64.wrapping_sub(c.wrapping_mul(x)));
        step += 1;
    }
    x
}

/// Constants mixed in by a reseed, a placement and a linked instance.
///
/// - A reseed mixes `RESEED` into the stream's state.
/// - A placement mixes `PLACE` into its instance.
/// - A linked instance mixes `LINK` into its root's ID.
///
/// They are 64-bit slices of pi's fraction, constants that hide nothing. The hash's constants
/// (hash.rs) are the three after `PLACE`, and `LINK` is the one after those. All are fixed,
/// because seeded worlds reseed the same way every run, and scenes hold the IDs copies and
/// instances mix to.
const RESEED: u64 = 0x243f_6a88_85a3_08d3;
const PLACE: u64 = 0x1319_8a2e_0370_7344;
const LINK: u64 = 0xbe54_66cf_34e9_0c6c;

/// The ID of prefab entity `local` in the copy placed as `instance`.
///
/// A copy's IDs stay as distinct as the prefab's, because each instance permutes them. They spread
/// over the 64-bit numbers, so copies meet only by chance. `None` for the one local ID that mixes
/// to zero.
pub(super) fn placed(instance: EntityId, local: EntityId) -> Option<EntityId> {
    let key = mix64(instance.0.get() ^ PLACE);
    NonZeroU64::new(mix64(local.0.get() ^ key)).map(EntityId)
}

/// The ID of prefab entity `local` in the linked instance whose root has ID `root`.
///
/// It is mixed like `placed` but by its own constant. So an instance's IDs meet neither a copy's
/// IDs nor its root model's nodes' IDs. `placed` also mixes the nodes' IDs from the root's ID.
#[doc(hidden)]
pub fn linked(root: EntityId, local: EntityId) -> Option<EntityId> {
    let key = mix64(root.0.get() ^ LINK);
    NonZeroU64::new(mix64(local.0.get() ^ key)).map(EntityId)
}

/// The local ID that [`linked`] mixes to `id` under `root`.
///
/// [`mix64`] is a bijection, so each ID has one local ID. A prefab saved from a subtree with these
/// local IDs gives each entity its ID again in the instance rooted at `root`. `None` for the one ID
/// that would need 0.
#[cfg(feature = "dev")]
#[doc(hidden)]
pub fn unlinked(root: EntityId, id: EntityId) -> Option<EntityId> {
    let key = mix64(root.0.get() ^ LINK);
    NonZeroU64::new(unmix64(id.0.get()) ^ key).map(EntityId)
}

/// A world's stream of entity IDs: SplitMix64 from a seed.
///
/// It never repeats an ID until reseeded. A reseed moves it to another window on its cycle.
/// Streams seeded apart are windows on the one 2^64-state cycle. They share IDs only where they
/// overlap, like a stream's windows before and after a reseed: for n and m IDs, about
/// (n + m) / 2^64.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct IdStream(u64);

impl IdStream {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The stream's next number, skipping the one zero.
    pub(super) fn draw(&mut self) -> EntityId {
        loop {
            if let Some(id) = NonZeroU64::new(splitmix64(&mut self.0)) {
                return EntityId(id);
            }
        }
    }

    /// Moves to another place in the cycle.
    ///
    /// It is for a stream that has walked into another session's run and draws IDs a loaded scene
    /// has. The same state gives the same place, so a seeded world stays the same every run.
    pub(super) fn reseed(&mut self) {
        self.0 = mix64(self.0.rotate_left(32) ^ RESEED);
    }

    /// Where the stream is on its cycle. The IDs to come follow from it.
    pub(super) fn state(self) -> u64 {
        self.0
    }
}

impl World {
    /// `entity`'s persistent ID; `None` if not alive.
    ///
    /// The ID stays constant from spawn to despawn, across table moves. The handle is checked, so a
    /// stale handle never gives the ID of the slot's new entity.
    pub fn id(&self, entity: Entity) -> Option<EntityId> {
        self.location(entity)?;
        self.entity_ids[entity.index as usize]
    }

    /// The living entity with ID `id`.
    ///
    /// ```
    /// # extern crate gg_world as gg_engine;
    /// use gg_engine::{Transform, World};
    ///
    /// let mut world = World::default();
    /// let entity = world.spawn(Transform::IDENTITY);
    /// let id = world.id(entity).expect("alive");
    /// assert_eq!(world.entity(id), Some(entity));
    /// world.despawn(entity)?;
    /// assert_eq!(world.id(entity), None);
    /// assert_eq!(world.entity(id), None);
    /// # Ok::<(), gg_core::Error>(())
    /// ```
    pub fn entity(&self, id: EntityId) -> Option<Entity> {
        self.by_id.get(&id).copied()
    }

    /// Reserves room in `by_id` for `extra` more entities while keeping it at most half full
    /// ([`find_by_id`](Self::find_by_id)).
    pub(super) fn reserve_by_id(&mut self, extra: usize) {
        if extra == 0 {
            return;
        }
        let target = self.by_id.len().saturating_add(extra);
        if target > self.id_room / 2 {
            let need = target.saturating_mul(2).saturating_sub(self.by_id.len());
            self.by_id.reserve(need);
            self.id_room = self.by_id.capacity();
        }
    }

    /// Draws a fresh ID for `entity` and inserts it into `by_id` in a single hash probe, assuming
    /// `by_id` already has room from [`reserve_by_id`](Self::reserve_by_id).
    pub(super) fn draw_id_reserved(&mut self, entity: Entity, given: &[EntityId]) -> EntityId {
        use std::collections::hash_map::Entry;

        let has_kept = !self.kept.is_empty();
        loop {
            let id = self.stream.draw();
            if (has_kept && self.kept.contains_key(&id)) || given.contains(&id) {
                let code = codes::ECS_RESEED.as_str();
                tracing::debug!(code, id = %id, "Drew an ID that's taken");
                self.stream.reseed();
                continue;
            }
            match self.by_id.entry(id) {
                Entry::Vacant(slot) => {
                    slot.insert(entity);
                    return id;
                }
                Entry::Occupied(_) => {
                    let code = codes::ECS_RESEED.as_str();
                    tracing::debug!(code, id = %id, "Drew an ID that's taken");
                    self.stream.reseed();
                }
            }
        }
    }

    /// Finds `entity` by `id` from now on. Returns the entity `id` found before, like
    /// [`HashMap::insert`](std::collections::HashMap::insert).
    ///
    /// The map keeps room for twice the entities it finds.
    ///
    /// Once removals' leftover entries use up its room, std's map rehashes in place if at most half
    /// full, else grows (hashbrown's `reserve_rehash_inner`). Its random keys decide when. So the
    /// map grows only here, when the world holds over half its room, to twice as many. Spawning and
    /// despawning at a population the world has held never allocates.
    pub(super) fn find_by_id(&mut self, id: EntityId, entity: Entity) -> Option<Entity> {
        let finding = self.by_id.len() + 1;
        if finding > self.id_room / 2 {
            // Room for `finding + 1` more than the `finding - 1` it holds.
            self.by_id.reserve(finding + 1);
            self.id_room = self.by_id.capacity();
        }
        self.by_id.insert(id, entity)
    }

    /// The ID stream's position. A world seeded with it goes on from there. Before the first draw,
    /// it is the seed.
    #[doc(hidden)]
    pub fn stream_state(&self) -> u64 {
        self.stream.state()
    }

    /// Goes on from where `other`'s ID stream is, so this world draws none of the IDs it drew.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn draw_ids_after(&mut self, other: &World) {
        self.stream = other.stream;
    }

    /// How diagnostics name `entity`: by its ID while alive, by its handle once not.
    pub(super) fn name_of(&self, entity: Entity) -> Named {
        match self.id(entity) {
            Some(id) => Named::Id(id),
            None => Named::Handle(entity),
        }
    }
}

/// An entity as diagnostics name it, by its ID, or by its handle if it has none.
#[derive(Clone, Copy)]
pub(super) enum Named {
    Id(EntityId),
    Handle(Entity),
}

impl Named {
    /// What a diagnostic about the entity is about: its ID, while it has one.
    pub(super) fn about(self) -> About {
        match self {
            Self::Id(id) => About::default().entity(id.get()),
            Self::Handle(_) => About::default(),
        }
    }
}

impl fmt::Display for Named {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => id.fmt(f),
            Self::Handle(entity) => entity.fmt(f),
        }
    }
}

/// How many slots are vacant: kept for deleted entities, neither alive, free nor retired.
#[cfg(any(test, feature = "testing"))]
pub fn vacated(world: &World) -> usize {
    let mut free = vec![false; world.meta.len()];
    for &index in &world.free {
        free[index as usize] = true;
    }
    let slots = world.meta.iter().zip(free);
    slots
        .filter(|(meta, free)| {
            meta.location.is_none() && !free && meta.generation != std::num::NonZeroU32::MAX
        })
        .count()
}

/// Panics unless IDs agree with slots.
///
/// - A slot has an ID exactly while its entity is alive, and the ID finds the entity.
/// - No more entities are found by ID than are alive.
/// - As many IDs are kept as there are vacant slots.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub fn check_ids(world: &World) {
    assert_eq!(
        world.entity_ids.len(),
        world.meta.len(),
        "an ID for each slot"
    );
    let mut alive = 0;
    for (index, (meta, id)) in world.meta.iter().zip(&world.entity_ids).enumerate() {
        assert_eq!(id.is_some(), meta.location.is_some(), "slot {index}'s ID");
        if let Some(id) = *id {
            let entity = Entity {
                index: index as u32,
                generation: meta.generation,
            };
            assert_eq!(world.entity(id), Some(entity), "slot {index}'s ID {id}");
            alive += 1;
        }
    }
    assert_eq!(world.by_id.len(), alive, "the entities found by ID");
    let kept: u32 = world.kept.values().sum();
    assert_eq!(
        kept as usize,
        vacated(world),
        "the IDs kept for vacant slots"
    );
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::HashSet;

    use super::*;

    /// SplitMix64's numbers from a seed of 0, like Vigna's C gives them. Every platform draws the
    /// same IDs from a seed, because replays need it.
    #[test]
    fn a_stream_draws_splitmix64s_numbers() {
        let mut stream = IdStream::new(0);
        let drawn = [0; 3].map(|_| stream.draw().to_string());
        assert_eq!(
            drawn,
            ["e220a8397b1dcdaf", "6e789e6aa1b965f4", "06c45d188009454f"]
        );
    }

    #[test]
    fn a_stream_draws_past_zero() {
        // A stream whose first state is 0, and 0 mixes to 0.
        let mut stream = IdStream::new(0u64.wrapping_sub(GAMMA));
        assert_eq!(stream.draw().to_string(), "e220a8397b1dcdaf");
    }

    #[test]
    fn ids_are_written_as_16_hex_digits_which_sort_as_they_do() {
        let id = |n| EntityId(NonZeroU64::new(n).expect("not zero"));
        assert_eq!(id(1).to_string(), "0000000000000001");
        assert_eq!(format!("{:?}", id(0xab)), "00000000000000ab");
        assert_eq!(id(u64::MAX).to_string(), "ffffffffffffffff");
        let mut stream = IdStream::new(7);
        let mut by_value: Vec<EntityId> = (0..1000).map(|_| stream.draw()).collect();
        let mut by_text: Vec<String> = by_value.iter().map(ToString::to_string).collect();
        by_value.sort();
        by_text.sort();
        let sorted: Vec<String> = by_value.iter().map(ToString::to_string).collect();
        assert_eq!(sorted, by_text);
    }

    #[test]
    fn an_id_is_parsed_from_its_text_alone() {
        let mut stream = IdStream::new(3);
        for _ in 0..100 {
            let id = stream.draw();
            assert_eq!(id.to_string().parse::<EntityId>().ok(), Some(id));
        }
        let parsed: EntityId = "00000000000000ff".parse().expect("an ID");
        assert_eq!(parsed.0.get(), 0xff);
        for text in [
            "",
            "5f3a9c0e12b47d6",
            "5f3a9c0e12b47d680",
            "5F3A9C0E12B47D68",
            "0000000000000000",
            " 5f3a9c0e12b47d6",
            "5f3a9c0e12b47d6g",
            "+f3a9c0e12b47d68",
            "0x3a9c0e12b47d68",
            "5f3a9c0e12b47d6é",
            "\"5f3a9c0e12b47d68\"",
        ] {
            let error = text.parse::<EntityId>().expect_err(text);
            assert_eq!(error.code(), "ecs.bad_id", "{text}");
            let says = format!("`{text}` isn't an entity's ID: an ID is 16 lowercase hex digits");
            assert!(error.to_string().starts_with(&says), "{error}");
        }
    }

    /// Pinned, because seeded worlds reseed the same way every run, and scenes hold the IDs copies
    /// and linked instances mix to.
    #[test]
    fn reseeding_and_placing_mix_as_they_always_have() {
        let mut stream = IdStream::new(0);
        stream.reseed();
        let drawn = [0; 2].map(|_| stream.draw().to_string());
        assert_eq!(drawn, ["74d28e025ceaac29", "890710ced7fbc4af"]);
        let id = |n| EntityId(NonZeroU64::new(n).expect("not zero"));
        let mixed = [(1, 1), (1, 2), (2, 1), (u64::MAX, 0x5f3a_9c0e_12b4_7d68)];
        let mixed = mixed.map(|(instance, local)| {
            let placed = placed(id(instance), id(local)).expect("not zero");
            placed.to_string()
        });
        let pinned = [
            "7ef7947dab2f6a6f",
            "c0f6b07d9e7819fb",
            "37275696e7b56e52",
            "776f67f8ae5c03a9",
        ];
        assert_eq!(mixed, pinned);
        let mixed = [(1, 1), (1, 2), (2, 1), (u64::MAX, 0x5f3a_9c0e_12b4_7d68)];
        let mixed = mixed.map(|(root, local)| {
            let linked = linked(id(root), id(local)).expect("not zero");
            linked.to_string()
        });
        let pinned = [
            "81c568c0872c998b",
            "8fcab490b1070e89",
            "9fd4bdef2d5d0871",
            "c67ece635afbab7b",
        ];
        assert_eq!(mixed, pinned);
        // A permutation of the local IDs for each instance, linked or not.
        let locals: Vec<EntityId> = (1..=1000).map(id).collect();
        let copies: HashSet<EntityId> = locals.iter().filter_map(|&l| placed(id(9), l)).collect();
        assert_eq!(copies.len(), 1000);
        let instance: HashSet<EntityId> = locals.iter().filter_map(|&l| linked(id(9), l)).collect();
        assert_eq!(instance.len(), 1000);
    }

    /// The mix is undone: each ID an instance holds has exactly one local ID that links to it.
    #[cfg(feature = "dev")]
    #[test]
    fn the_mix_is_undone() {
        let mut stream = IdStream::new(11);
        let edges = [0, 1, u64::MAX, 1 << 63, GAMMA];
        let numbers = edges
            .into_iter()
            .chain((0..1000).map(|_| stream.draw().get()));
        for z in numbers {
            assert_eq!(unmix64(mix64(z)), z, "{z:016x}");
            assert_eq!(mix64(unmix64(z)), z, "{z:016x}");
        }
        for c in MIX {
            assert_eq!(c.wrapping_mul(inverse(c)), 1);
        }
        let id = |n| EntityId(NonZeroU64::new(n).expect("not zero"));
        for (root, held) in [(1, 1), (9, 0xab), (u64::MAX, 0x5f3a_9c0e_12b4_7d68)] {
            let local = unlinked(id(root), id(held)).expect("not zero");
            assert_eq!(linked(id(root), local), Some(id(held)));
        }
        // The one ID whose local ID would be 0.
        let key = mix64(9 ^ LINK);
        assert_eq!(unlinked(id(9), id(mix64(key))), None);
    }

    #[test]
    fn each_world_draws_its_own_ids() {
        let [a, b] = [0, 1].map(|_| {
            let mut world = World::default();
            let entity = world.spawn(());
            world.id(entity).expect("alive")
        });
        assert_ne!(a, b);
    }
}
