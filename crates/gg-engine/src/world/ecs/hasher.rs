//! Hashers for the world's lookup maps, cheaper than std's SipHash.
//!
//! Both maps are looked up and never iterated, so their hasher can't change what a run does.

use std::hash::{BuildHasher, Hasher, RandomState};

/// A multiplier of no structure: 2^64 over the golden ratio, odd.
const MIX: u64 = 0x9e37_79b9_7f4a_7c15;

/// The high and low halves of `a * b`, XORed: the folded multiply foldhash and wyhash build on.
fn folded(a: u64, b: u64) -> u64 {
    let full = u128::from(a) * u128::from(b);
    (full as u64) ^ ((full >> 64) as u64)
}

/// Hashes keys that are already well mixed, such as a `TypeId`, with one multiply a word.
///
/// It isn't keyed, so it suits only keys no file or peer chooses.
#[derive(Clone, Copy, Default)]
pub(crate) struct Mixed;

impl BuildHasher for Mixed {
    type Hasher = MixedHasher;

    fn build_hasher(&self) -> MixedHasher {
        MixedHasher(0)
    }
}

/// [`Mixed`]'s hasher.
pub(crate) struct MixedHasher(u64);

impl Hasher for MixedHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(26) ^ word).wrapping_mul(MIX);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// Hashes keys a file or peer may choose, such as entity IDs, under a key random to each map.
///
/// Its folded multiplies are about a tenth of SipHash's cost. Without the key, keys can't be chosen
/// to collide.
#[derive(Clone, Copy)]
pub(crate) struct Keyed {
    seeds: [u64; 2],
}

impl Default for Keyed {
    fn default() -> Self {
        let random = RandomState::new();
        Self {
            seeds: [random.hash_one(0_u64), random.hash_one(1_u64) | 1],
        }
    }
}

impl BuildHasher for Keyed {
    type Hasher = KeyedHasher;

    fn build_hasher(&self) -> KeyedHasher {
        KeyedHasher {
            state: self.seeds[0],
            key: self.seeds[1],
        }
    }
}

/// [`Keyed`]'s hasher.
pub(crate) struct KeyedHasher {
    state: u64,
    key: u64,
}

impl Hasher for KeyedHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, word: u64) {
        self.state = folded(self.state ^ word, self.key);
    }

    fn finish(&self) -> u64 {
        folded(self.state, MIX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::TypeId;

    /// Neighboring keys spread over a small table's buckets, by its low bits, and over its tags,
    /// the top seven bits hashbrown keeps.
    #[test]
    fn neighboring_keys_spread_over_buckets_and_tags() {
        let keyed = Keyed::default();
        let spread = |hashes: &[u64]| {
            let mut buckets = [0_u32; 64];
            let mut tags = [0_u32; 128];
            for hash in hashes {
                buckets[(hash & 63) as usize] += 1;
                tags[(hash >> 57) as usize] += 1;
            }
            let full = |counts: &[u32]| counts.iter().filter(|count| **count > 0).count();
            (full(&buckets), full(&tags))
        };
        let ids: Vec<u64> = (1..=1024_u64).map(|id| keyed.hash_one(id)).collect();
        let (buckets, tags) = spread(&ids);
        assert!(
            buckets == 64 && tags > 120,
            "{buckets} buckets, {tags} tags"
        );
        let types = [
            TypeId::of::<u8>(),
            TypeId::of::<u16>(),
            TypeId::of::<u32>(),
            TypeId::of::<u64>(),
            TypeId::of::<String>(),
            TypeId::of::<Vec<u8>>(),
        ];
        let hashes: Vec<u64> = types.iter().map(|id| Mixed.hash_one(id)).collect();
        for (i, hash) in hashes.iter().enumerate() {
            assert!(!hashes[..i].contains(hash), "two types hash alike");
        }
    }

    /// Two maps' keys differ, so a collision found against one doesn't carry to another.
    #[test]
    fn each_map_has_its_own_key() {
        let (one, two) = (Keyed::default(), Keyed::default());
        assert_ne!(one.hash_one(7_u64), two.hash_one(7_u64));
        assert_eq!(one.hash_one(7_u64), one.hash_one(7_u64));
    }
}
