//! Random numbers, and what TLS 1.2 makes of a secret (RFC 5246, 5).
use crypto::{hmac, Hash, Hmac};

/// Random numbers from one seed. What was given out cannot be worked out from what it holds later.
pub struct Random(pub [u8; 32]);
impl Random {
    pub fn fill(&mut self, out: &mut [u8]) {
        for out in out.chunks_mut(32) {
            let mut block = [0; 32];
            hmac(Hash::Sha256, &self.0, &[&[0]], &mut block);
            out.copy_from_slice(&block[..out.len()]);
            let mut old = self.0;
            hmac(Hash::Sha256, &old, &[&[1]], &mut self.0);
            super::wipe(&mut old);
            super::wipe(&mut block);
        }
    }
}
impl Drop for Random {
    fn drop(&mut self) {
        super::wipe(&mut self.0);
    }
}

/// As many bytes as `out` has from `secret`, for one purpose.
pub fn expand(hash: Hash, secret: &[u8], label: &[u8], seed: &[&[u8]], out: &mut [u8]) {
    let key = Hmac::new(hash, secret);
    let code = |first: &[u8], rest: &[&[u8]], out: &mut [u8; 64]| {
        let mut code = key.clone();
        code.update(first);
        rest.iter().for_each(|piece| code.update(piece));
        code.finish(out)
    };
    let (mut chain, mut block) = ([0; 64], [0; 64]);
    let size = code(label, seed, &mut chain);
    for out in out.chunks_mut(size) {
        let mut last = chain;
        let mut own = key.clone();
        own.update(&last[..size]);
        own.update(label);
        seed.iter().for_each(|piece| own.update(piece));
        own.finish(&mut block);
        out.copy_from_slice(&block[..out.len()]);
        code(&last[..size], &[], &mut chain);
        super::wipe(&mut last);
    }
    super::wipe(&mut chain);
    super::wipe(&mut block);
}
