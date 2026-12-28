//! SHA-1 and the SHA-2 family, and HMAC (RFC 2104) with any of them.
use sha2::Digest;
use zeroize::Zeroize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}
impl Hash {
    /// How long its digest is.
    pub const fn size(self) -> usize {
        match self {
            Hash::Sha1 => 20,
            Hash::Sha224 => 28,
            Hash::Sha256 => 32,
            Hash::Sha384 => 48,
            Hash::Sha512 => 64,
        }
    }
    /// How much it takes in at a time.
    pub const fn block(self) -> usize {
        if self.size() > 32 { 128 } else { 64 }
    }
    /// The digest of `data`, at the start of `out`: its length.
    pub fn of(self, data: &[u8], out: &mut [u8]) -> usize {
        let mut hash = Hasher::new(self);
        hash.update(data);
        hash.finish(out)
    }
}

/// SHA-256 of what comes in pieces.
#[derive(Clone)]
pub struct Sha256(sha2::Sha256);
impl Sha256 {
    pub fn new() -> Self {
        Self(Digest::new())
    }
    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    pub fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}
impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

/// Any of them, of what comes in pieces.
#[derive(Clone)]
pub enum Hasher {
    Sha1(sha1::Sha1),
    Sha224(sha2::Sha224),
    Sha256(sha2::Sha256),
    Sha384(sha2::Sha384),
    Sha512(sha2::Sha512),
}
impl Hasher {
    pub fn new(hash: Hash) -> Self {
        match hash {
            Hash::Sha1 => Self::Sha1(Digest::new()),
            Hash::Sha224 => Self::Sha224(Digest::new()),
            Hash::Sha256 => Self::Sha256(Digest::new()),
            Hash::Sha384 => Self::Sha384(Digest::new()),
            Hash::Sha512 => Self::Sha512(Digest::new()),
        }
    }
    pub fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha1(hash) => hash.update(data),
            Self::Sha224(hash) => hash.update(data),
            Self::Sha256(hash) => hash.update(data),
            Self::Sha384(hash) => hash.update(data),
            Self::Sha512(hash) => hash.update(data),
        }
    }
    /// The digest, at the start of `out`: its length.
    pub fn finish(self, out: &mut [u8]) -> usize {
        fn put(digest: &[u8], out: &mut [u8]) -> usize {
            out[..digest.len()].copy_from_slice(digest);
            digest.len()
        }
        match self {
            Self::Sha1(hash) => put(&hash.finalize(), out),
            Self::Sha224(hash) => put(&hash.finalize(), out),
            Self::Sha256(hash) => put(&hash.finalize(), out),
            Self::Sha384(hash) => put(&hash.finalize(), out),
            Self::Sha512(hash) => put(&hash.finalize(), out),
        }
    }
}

/// HMAC of what comes in pieces.
#[derive(Clone)]
pub struct Hmac {
    inner: Hasher,
    outer: Hasher,
}
impl Hmac {
    pub fn new(hash: Hash, key: &[u8]) -> Self {
        let mut block = [0; 128];
        let block = &mut block[..hash.block()];
        if key.len() > block.len() {
            hash.of(key, block);
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let (mut inner, mut outer) = (Hasher::new(hash), Hasher::new(hash));
        block.iter_mut().for_each(|byte| *byte ^= 0x36);
        inner.update(block);
        block.iter_mut().for_each(|byte| *byte ^= 0x36 ^ 0x5c);
        outer.update(block);
        block.zeroize();
        Self { inner, outer }
    }
    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }
    /// The code, at the start of `out`: its length.
    pub fn finish(mut self, out: &mut [u8]) -> usize {
        let mut digest = [0; 64];
        let size = self.inner.finish(&mut digest);
        self.outer.update(&digest[..size]);
        digest.zeroize();
        self.outer.finish(out)
    }
}
/// HMAC of these pieces, at the start of `out`: its length.
pub fn hmac(hash: Hash, key: &[u8], pieces: &[&[u8]], out: &mut [u8]) -> usize {
    let mut code = Hmac::new(hash, key);
    pieces.iter().for_each(|piece| code.update(piece));
    code.finish(out)
}

/// HMAC with SHA-1 or SHA-256 of `head` and the start of `data`, as far as `size`, in a time that does not
/// tell `size`: only `data.len()` and that at most 255 bytes of it are left out (the padding of a TLS record
/// in CBC mode, which must not be told from how long its check takes: Lucky Thirteen).
pub fn hmac_hidden(hash: Hash, key: &[u8], head: &[u8], data: &[u8], size: usize, out: &mut [u8]) {
    const BLOCK: usize = 64;
    let mut pad = [0x36; BLOCK];
    pad.iter_mut().zip(key).for_each(|(pad, key)| *pad ^= key);
    let mut state = State::new(hash);
    state.compress(&pad);
    // Behind the message come 0x80, zeros, and its length in bits at the end of a block.
    let total = head.len() + size;
    let bits = 8 * (BLOCK + total) as u64;
    let last = (total + 8) / BLOCK;
    let blocks = (head.len() + data.len() + 8) / BLOCK + 1;
    let first = (head.len() + data.len().saturating_sub(255) + 8) / BLOCK;
    let mut found = State::new(hash);
    for number in 0..blocks {
        let mut block = [0; BLOCK];
        for (at, byte) in block.iter_mut().enumerate() {
            let place = number * BLOCK + at;
            let own = head.get(place).or_else(|| data.get(place - head.len())).copied().unwrap_or(0);
            *byte = own & less(place, total) | 0x80 & equal(place, total);
        }
        let ends = equal(number, last);
        block[BLOCK - 8..].iter_mut().zip(bits.to_be_bytes()).for_each(|(byte, bits)| *byte |= bits & ends);
        state.compress(&block);
        if number >= first {
            found.take(&state, ends);
        }
    }
    let mut outer = Hasher::new(hash);
    pad.iter_mut().for_each(|pad| *pad ^= 0x36 ^ 0x5c);
    outer.update(&pad);
    pad.zeroize();
    let mut digest = [0; 32];
    found.0.iter().zip(digest.chunks_exact_mut(4)).for_each(|(word, out)| out.copy_from_slice(&word.to_be_bytes()));
    outer.update(&digest[..hash.size()]);
    outer.finish(out);
}
/// All bits set if `a` is less than `b`, without a branch.
pub(crate) fn less(a: usize, b: usize) -> u8 {
    core::hint::black_box(((a as isize - b as isize) >> (isize::BITS - 1)) as u8)
}
pub(crate) fn equal(a: usize, b: usize) -> u8 {
    !(less(a, b) | less(b, a))
}

/// What SHA-1 or SHA-256 carries from block to block.
struct State([u32; 8], bool);
impl State {
    fn new(hash: Hash) -> Self {
        if hash == Hash::Sha1 {
            Self([0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0, 0, 0, 0], true)
        } else {
            debug_assert!(hash == Hash::Sha256);
            Self([0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19], false)
        }
    }
    fn compress(&mut self, block: &[u8; 64]) {
        if self.1 {
            let mut state = [self.0[0], self.0[1], self.0[2], self.0[3], self.0[4]];
            sha1::block_api::compress(&mut state, core::slice::from_ref(block));
            self.0[..5].copy_from_slice(&state);
        } else {
            sha2::block_api::compress256(&mut self.0, core::slice::from_ref(block));
        }
    }
    /// `other` in its place where `mask` is set.
    fn take(&mut self, other: &Self, mask: u8) {
        let mask = u32::from_ne_bytes([mask; 4]);
        self.0.iter_mut().zip(other.0).for_each(|(own, other)| *own = *own & !mask | other & mask);
    }
}
