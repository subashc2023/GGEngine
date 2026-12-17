//! SHA-256 (FIPS 180-4) and HMAC-SHA-256 (RFC 2104).
//!
//! `gg fetch` and `gg setup` check what they download and keep with the hash. The tool API's
//! `hello` proves each side holds the session's token with the HMAC (gg-api's root). A relay
//! proves that a socket receives at its address with it too (gg-relay's root).
//!
//! It's a crate of its own so that development builds compile it optimized, as the workspace's
//! `.cargo/config.toml` says why. A package's optimization level can't be set for one module.

/// SHA-256's block, in bytes.
const BLOCK: usize = 64;

/// Streaming SHA-256 hasher (FIPS 180-4).
#[derive(Clone, Debug)]
pub struct Hasher {
    hash: [u32; 8],
    buf: [u8; BLOCK],
    buffered: usize,
    len: u64,
}

impl Default for Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher {
    /// Starts an empty SHA-256 hash.
    #[must_use]
    pub const fn new() -> Self {
        // The first 32 bits of the fractional parts of the square roots of the first 8 primes.
        Self {
            hash: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; BLOCK],
            buffered: 0,
            len: 0,
        }
    }

    /// Feeds `bytes` into the hash.
    pub fn update(&mut self, mut bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let added = u64::try_from(bytes.len()).expect("fewer than 2^64 bytes");
        self.len = self.len.checked_add(added).expect("fewer than 2^64 bytes");
        if self.buffered > 0 {
            let take = (BLOCK - self.buffered).min(bytes.len());
            self.buf[self.buffered..self.buffered + take].copy_from_slice(&bytes[..take]);
            self.buffered += take;
            bytes = &bytes[take..];
            if self.buffered == BLOCK {
                compress(&mut self.hash, &self.buf);
                self.buffered = 0;
            }
        }
        let (blocks, rest) = bytes.as_chunks::<BLOCK>();
        for block in blocks {
            compress(&mut self.hash, block);
        }
        if !rest.is_empty() {
            self.buf[..rest.len()].copy_from_slice(rest);
            self.buffered = rest.len();
        }
    }

    /// Finishes the hash and returns its 32-byte digest.
    #[must_use]
    pub fn finalize(mut self) -> [u8; 32] {
        // Pad: a 1 bit, zeros, and the message's length in bits (64-bit big-endian).
        let bits = self.len.checked_mul(8).expect("fewer than 2^61 bytes");
        self.buf[self.buffered] = 0x80;
        self.buffered += 1;
        if self.buffered > 56 {
            self.buf[self.buffered..].fill(0);
            compress(&mut self.hash, &self.buf);
            self.buffered = 0;
        }
        self.buf[self.buffered..56].fill(0);
        self.buf[56..].copy_from_slice(&bits.to_be_bytes());
        compress(&mut self.hash, &self.buf);
        let mut digest = [0; 32];
        for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(self.hash) {
            *bytes = word.to_be_bytes();
        }
        digest
    }
}

/// The SHA-256 of `data` (FIPS 180-4), in lowercase hex.
pub fn sha256(data: &[u8]) -> String {
    hex(&digest(data))
}

/// The HMAC-SHA-256 of `message` under `key` (RFC 2104).
///
/// A key longer than a block is hashed first, and a shorter one padded with zeros.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Hasher::new();
    inner.update(&block.map(|byte| byte ^ 0x36));
    inner.update(message);
    let mut outer = Hasher::new();
    outer.update(&block.map(|byte| byte ^ 0x5c));
    outer.update(&inner.finalize());
    outer.finalize()
}

/// `bytes` in lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SHA-256 of `data` (FIPS 180-4).
pub fn digest(data: &[u8]) -> [u8; 32] {
    let mut hasher = Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

fn compress(hash: &mut [u32; 8], block: &[u8; BLOCK]) {
    /// The first 32 bits of the fractional parts of the cube roots of the first 64 primes.
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut w = [0u32; 64];
    for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = (w[i - 16].wrapping_add(s0))
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *hash;
    for (k, w) in K.iter().zip(w) {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = (e & f) ^ (!e & g);
        let t1 = (h.wrapping_add(s1).wrapping_add(choice))
            .wrapping_add(*k)
            .wrapping_add(w);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(majority);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (word, add) in hash.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(add);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NIST's examples hash as NIST says. Some examples' padding spills into a block of its own,
    /// and some examples' padding doesn't.
    #[test]
    fn sha256_is_fips_180_4s() {
        let cases = [
            (
                &b""[..],
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklm\
                  nopqrlmnopqrsmnopqrstnopqrstu",
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
        ];
        for (data, hash) in cases {
            assert_eq!(sha256(data), hash, "{}", String::from_utf8_lossy(data));
        }
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256(&million),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    /// RFC 4231's test cases give RFC 4231's MACs. They cover keys shorter than a block and
    /// longer, and a message longer than a block. Case 5's MAC is cut to 128 bits.
    #[test]
    fn hmac_sha256_is_rfc_4231s() {
        let key_4: Vec<u8> = (1..=25).collect();
        let long = vec![0xaa; 131];
        let cases: [(&[u8], &[u8], &str); 7] = [
            (
                &[0x0b; 20],
                b"Hi There",
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            (
                b"Jefe",
                b"what do ya want for nothing?",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            (
                &[0xaa; 20],
                &[0xdd; 50],
                "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
            ),
            (
                &key_4,
                &[0xcd; 50],
                "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
            ),
            (
                &[0x0c; 20],
                b"Test With Truncation",
                "a3b6167473100ee06e0c796c2955552b",
            ),
            (
                &long,
                b"Test Using Larger Than Block-Size Key - Hash Key First",
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            ),
            (
                &long,
                b"This is a test using a larger than block-size key and a larger than block-size \
                  data. The key needs to be hashed before being used by the HMAC algorithm.",
                "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
            ),
        ];
        for (number, (key, message, mac)) in cases.into_iter().enumerate() {
            let whole = hex(&hmac_sha256(key, message));
            assert_eq!(&whole[..mac.len()], mac, "case {}", number + 1);
        }
    }

    /// Streaming `Hasher` matches `sha256` and `hmac_sha256` across block and padding boundaries.
    #[test]
    fn streaming_hasher_matches_across_chunk_boundaries() {
        let data: Vec<u8> = (0..260).map(|i| (i * 37 + 13) as u8).collect();
        for len in [0, 1, 55, 56, 57, 63, 64, 65, 119, 120, 127, 128, 129, 260] {
            let slice = &data[..len];
            let expected = sha256(slice);
            for step in [1, 3, 7, 16, 31, 55, 56, 63, 64, 65, 128] {
                let mut hasher = Hasher::new();
                hasher.update(&[]);
                for chunk in slice.chunks(step) {
                    hasher.update(chunk);
                    hasher.update(&[]);
                }
                assert_eq!(hex(&hasher.finalize()), expected, "len={len} step={step}");
            }
            // Compare streaming HMAC construction against `hmac_sha256` on the same boundaries.
            let key = &data[..len.min(80)];
            let mut pad = [0; BLOCK];
            if key.len() > BLOCK {
                pad[..32].copy_from_slice(&digest(key));
            } else {
                pad[..key.len()].copy_from_slice(key);
            }
            let mut inner = Hasher::default();
            inner.update(&pad.map(|b| b ^ 0x36));
            for chunk in slice.chunks(13) {
                inner.update(chunk);
            }
            let mut outer = Hasher::new();
            outer.update(&pad.map(|b| b ^ 0x5c));
            outer.update(&inner.finalize());
            assert_eq!(outer.finalize(), hmac_sha256(key, slice), "hmac len={len}");
        }
    }
}
