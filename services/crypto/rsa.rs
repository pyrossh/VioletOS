//! RSA with keys of up to 4096 bits, padded as PKCS #1 v1.5 has it (RFC 8017): signatures, and the
//! encryption of a TLS session's first secret.
use crate::{same, Hash};
use zeroize::Zeroize;

/// The longest key, in bytes.
pub const MOST: usize = 512;
const LEAST: usize = 128;

/// A number below 2^4096, least significant word first.
type Number = [u64; MOST / 8];
fn number(bytes: &[u8]) -> Number {
    let mut number = [0; MOST / 8];
    bytes.rchunks(8).zip(&mut number).for_each(|(bytes, word)| *word = bytes.iter().fold(0, |all, &byte| all << 8 | u64::from(byte)));
    number
}
fn bytes(number: &Number, out: &mut [u8]) {
    out.rchunks_mut(8).zip(number).for_each(|(bytes, word)| {
        let size = bytes.len();
        bytes.copy_from_slice(&word.to_be_bytes()[8 - size..]);
    });
}

/// A public key.
#[derive(Clone)]
pub struct Public {
    modulus: Number,
    /// How long it is, in words and in bytes.
    words: usize,
    size: usize,
    exponent: u64,
    /// -1 / modulus, in one word, and 2^(128 `words`), for Montgomery's way to multiply.
    inverse: u64,
    square: Number,
}
impl Public {
    /// `modulus` has no zeros in front. None for a key of less than 1024 or more than 4096 bits, or one
    /// that is none.
    pub fn new(modulus: &[u8], exponent: &[u8]) -> Option<Self> {
        let size = modulus.len();
        if !(LEAST..=MOST).contains(&size) || modulus[0] == 0 || modulus[size - 1] % 2 == 0 || exponent.len() > 8 {
            return None;
        }
        let exponent = exponent.iter().fold(0, |all, &byte| all << 8 | u64::from(byte));
        let modulus = number(modulus);
        // Each round doubles how many bits of it are right.
        let inverse = (0..6).fold(1u64, |inverse, _| inverse.wrapping_mul(2u64.wrapping_sub(modulus[0].wrapping_mul(inverse))));
        let mut key = Self { modulus, words: size.div_ceil(8), size, exponent, inverse: inverse.wrapping_neg(), square: [0; MOST / 8] };
        key.square[0] = 1;
        for _ in 0..128 * key.words {
            let mut over = 0;
            for word in &mut key.square[..key.words] {
                (*word, over) = (*word << 1 | over, *word >> 63);
            }
            Self::reduce(&mut key.square, &key.modulus, key.words, over);
        }
        (exponent >= 3 && exponent % 2 == 1).then_some(key)
    }
    /// How long its modulus, a signature by it and what it encrypts are.
    pub const fn size(&self) -> usize {
        self.size
    }
    /// Takes the modulus from `number`, and `over` above it, if it is not below that.
    fn reduce(number: &mut Number, modulus: &Number, words: usize, over: u64) {
        let mut less = [0; MOST / 8];
        let mut borrow = false;
        for at in 0..words {
            let (word, one) = number[at].overflowing_sub(modulus[at]);
            let (word, two) = word.overflowing_sub(u64::from(borrow));
            (less[at], borrow) = (word, one | two);
        }
        // Kept as it is only if nothing is over and the subtraction borrowed.
        choose(number, &less, core::hint::black_box((over | u64::from(!borrow)).wrapping_neg()));
        less.zeroize();
    }
    /// a * b / 2^(64 `words`), in `a`.
    fn multiply(&self, a: &mut Number, b: &Number) {
        let (mut sum, mut over): (Number, u64) = ([0; MOST / 8], 0);
        for word in &b[..self.words] {
            let (mut carry, mut other) = (0u64, 0u64);
            let factor = sum[0].wrapping_add(a[0].wrapping_mul(*word)).wrapping_mul(self.inverse);
            for at in 0..self.words {
                let one = u128::from(a[at]) * u128::from(*word) + u128::from(sum[at]) + u128::from(carry);
                let two = u128::from(self.modulus[at]) * u128::from(factor) + u128::from(one as u64) + u128::from(other);
                (carry, other) = ((one >> 64) as u64, (two >> 64) as u64);
                // Its lowest word is zero, and all others move down.
                if at > 0 {
                    sum[at - 1] = two as u64;
                }
            }
            let top = u128::from(carry) + u128::from(other) + u128::from(over);
            (sum[self.words - 1], over) = (top as u64, (top >> 64) as u64);
        }
        Self::reduce(&mut sum, &self.modulus, self.words, over);
        *a = sum;
        sum.zeroize();
    }
    /// `block` to a power, whose bits come highest first, in its place. False if it is not below the modulus.
    fn power(&self, block: &mut [u8], exponent: impl Iterator<Item = bool>) -> bool {
        let mut base = number(block);
        if base.iter().rev().cmp(self.modulus.iter().rev()).is_ge() {
            return false;
        }
        self.multiply(&mut base, &self.square);
        let mut power = [0; MOST / 8];
        power[0] = 1;
        self.multiply(&mut power, &self.square);
        // All bits take the same time.
        for bit in exponent {
            let same = power;
            self.multiply(&mut power, &same);
            let mut next = power;
            self.multiply(&mut next, &base);
            choose(&mut power, &next, core::hint::black_box(u64::from(bit).wrapping_neg()));
            next.zeroize();
        }
        let mut one = [0; MOST / 8];
        one[0] = 1;
        self.multiply(&mut power, &one);
        bytes(&power, block);
        power.zeroize();
        base.zeroize();
        true
    }
    fn raise(&self, block: &mut [u8]) -> bool {
        self.power(block, (0..u64::BITS - self.exponent.leading_zeros()).rev().map(|bit| self.exponent >> bit & 1 != 0))
    }
    /// Whether `signature` is one by this key over a digest.
    pub fn verify(&self, hash: Hash, digest: &[u8], signature: &[u8]) -> bool {
        let (mut found, mut wanted) = ([0; MOST], [0; MOST]);
        let (found, wanted) = (&mut found[..self.size], &mut wanted[..self.size]);
        if signature.len() != self.size || digest.len() != hash.size() {
            return false;
        }
        found.copy_from_slice(signature);
        // The whole of it is compared with what it must be, so nothing of it is ever parsed.
        self.raise(found) && pad(hash, digest, wanted) && same(found, wanted)
    }
    /// Encrypts `secret` into the first `size` bytes of `out`, with random bytes from `random` before it.
    pub fn encrypt(&self, secret: &[u8], mut random: impl FnMut(&mut [u8]), out: &mut [u8]) -> bool {
        let Some(filled) = self.size.checked_sub(secret.len() + 3).filter(|&filled| filled >= 8) else { return false };
        let Some(out) = out.get_mut(..self.size) else { return false };
        out[0] = 0;
        out[1] = 2;
        for byte in &mut out[2..2 + filled] {
            *byte = 0;
            while *byte == 0 {
                random(core::slice::from_mut(byte));
            }
        }
        out[2 + filled] = 0;
        out[3 + filled..].copy_from_slice(secret);
        self.raise(out)
    }
}

/// The digest as a signature has it: 0, 1, many ff, 0, and which hash made it.
fn pad(hash: Hash, digest: &[u8], out: &mut [u8]) -> bool {
    const SHA1: [u8; 15] = [0x30, 0x21, 0x30, 9, 6, 5, 0x2b, 0x0e, 3, 2, 0x1a, 5, 0, 4, 0x14];
    // SEQUENCE { SEQUENCE { OID 2.16.840.1.101.3.4.2.x, NULL }, OCTET STRING }
    let sha2 = |which: u8| {
        let size = hash.size() as u8;
        [0x30, 0x11 + size, 0x30, 0x0d, 6, 9, 0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2, which, 5, 0, 4, size]
    };
    let long;
    let name: &[u8] = match hash {
        Hash::Sha1 => &SHA1,
        _ => {
            long = sha2(match hash {
                Hash::Sha256 => 1,
                Hash::Sha384 => 2,
                Hash::Sha512 => 3,
                _ => 4,
            });
            &long
        }
    };
    let Some(filled) = out.len().checked_sub(3 + name.len() + digest.len()).filter(|&filled| filled >= 8) else { return false };
    out[0] = 0;
    out[1] = 1;
    out[2..2 + filled].fill(0xff);
    out[2 + filled] = 0;
    out[3 + filled..][..name.len()].copy_from_slice(name);
    out[3 + filled + name.len()..].copy_from_slice(digest);
    true
}

/// A private key. It is written over when it goes.
pub struct Private {
    public: Public,
    exponent: Number,
}
impl Private {
    /// `exponent` is the private one.
    pub fn new(public: Public, exponent: &[u8]) -> Option<Self> {
        (exponent.len() <= public.size).then(|| Self { exponent: number(exponent), public })
    }
    pub const fn size(&self) -> usize {
        self.public.size
    }
    /// A signature over a digest, into the first `size` bytes of `out`.
    pub fn sign(&self, hash: Hash, digest: &[u8], out: &mut [u8]) -> bool {
        let Some(out) = out.get_mut(..self.public.size) else { return false };
        if digest.len() != hash.size() || !pad(hash, digest, out) {
            return false;
        }
        // One that a fault made wrong would give the key away.
        self.raise(out) && self.public.verify(hash, digest, out)
    }
    /// What was encrypted for this key: its last `secret.len()` bytes, and whether the rest was padding.
    pub fn decrypt(&self, block: &mut [u8], secret: &mut [u8]) -> bool {
        if block.len() != self.public.size || block.len() < secret.len() + 11 || !self.raise(block) {
            return false;
        }
        let start = block.len() - secret.len();
        secret.copy_from_slice(&block[start..]);
        block[0] == 0 && block[1] == 2 && block[2..start - 1].iter().all(|&byte| byte != 0) && block[start - 1] == 0
    }
    fn raise(&self, block: &mut [u8]) -> bool {
        self.public.power(block, (0..8 * self.public.size).rev().map(|bit| self.exponent[bit / 64] >> (bit % 64) & 1 != 0))
    }
}
/// `other` in the place of `number` if `mask` is set, without a branch.
fn choose(number: &mut Number, other: &Number, mask: u64) {
    number.iter_mut().zip(other).for_each(|(word, other)| *word = *word & !mask | other & mask);
}
impl Drop for Private {
    fn drop(&mut self) {
        self.exponent.zeroize();
    }
}
