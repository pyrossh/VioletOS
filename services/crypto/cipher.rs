//! AES-128 and AES-256: a block, and the two modes of TLS 1.2: GCM and CBC.
use crate::hash::{equal, hmac_hidden, less};
use crate::{same, Hash};
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use ghash::{universal_hash::UniversalHash, GHash};

pub type Block = [u8; 16];

pub enum Aes {
    Aes128(aes::Aes128),
    Aes256(aes::Aes256),
}
impl Aes {
    /// None for a key of another size than 16 or 32 bytes.
    pub fn new(key: &[u8]) -> Option<Self> {
        match key.len() {
            16 => aes::Aes128::new_from_slice(key).ok().map(Self::Aes128),
            32 => aes::Aes256::new_from_slice(key).ok().map(Self::Aes256),
            _ => None,
        }
    }
    pub fn encrypt(&self, block: &mut Block) {
        match self {
            Self::Aes128(aes) => aes.encrypt_block(block.into()),
            Self::Aes256(aes) => aes.encrypt_block(block.into()),
        }
    }
    pub fn decrypt(&self, block: &mut Block) {
        match self {
            Self::Aes128(aes) => aes.decrypt_block(block.into()),
            Self::Aes256(aes) => aes.decrypt_block(block.into()),
        }
    }
}

/// CBC: `data` is whole blocks.
pub fn cbc_encrypt(aes: &Aes, iv: &Block, data: &mut [u8]) {
    let mut last = *iv;
    for block in data.as_chunks_mut::<16>().0 {
        block.iter_mut().zip(last).for_each(|(byte, last)| *byte ^= last);
        aes.encrypt(block);
        last = *block;
    }
}
pub fn cbc_decrypt(aes: &Aes, iv: &Block, data: &mut [u8]) {
    let mut last = *iv;
    for block in data.as_chunks_mut::<16>().0 {
        let next = *block;
        aes.decrypt(block);
        block.iter_mut().zip(last).for_each(|(byte, last)| *byte ^= last);
        last = next;
    }
}

/// Opens a record of TLS 1.2 in CBC mode: `data`, decrypted in its place, is a message, its HMAC with `hash`
/// (SHA-1 or SHA-256), and padding. The message's size if both are right. How long it takes says nothing of
/// what was wrong. `head` is what the HMAC has before the message's size: number, kind and version.
pub fn cbc_open(aes: &Aes, hash: Hash, secret: &[u8], iv: &Block, head: &[u8; 11], data: &mut [u8]) -> Option<usize> {
    let code = hash.size();
    let most = data.len().checked_sub(code + 1).filter(|_| data.len() % 16 == 0)?;
    cbc_decrypt(aes, iv, data);
    // Each byte of the padding is its length without the last.
    let padding = usize::from(data[data.len() - 1]);
    let mut good = !less(most, padding);
    for (back, &byte) in data.iter().rev().take(256).enumerate() {
        good &= !less(back, padding + 1) | equal(usize::from(byte), padding);
    }
    let size = most - (padding & usize::from_ne_bytes([good; size_of::<usize>()]));
    let mut about = [0; 13];
    about[..11].copy_from_slice(head);
    about[11..].copy_from_slice(&(size as u16).to_be_bytes());
    let mut wanted = [0; 32];
    hmac_hidden(hash, secret, &about, &data[..most], size, &mut wanted);
    let first = most.saturating_sub(255);
    for (at, &wanted) in wanted[..code].iter().enumerate() {
        let found = (first + at..=most + at).fold(0, |found, place| found | data[place] & equal(place, size + at));
        good &= equal(usize::from(found), usize::from(wanted));
    }
    (good != 0).then_some(size)
}

/// GCM with a nonce of 12 bytes and a tag of 16.
pub struct Gcm {
    aes: Aes,
    hash: GHash,
}
impl Gcm {
    pub fn new(key: &[u8]) -> Option<Self> {
        let aes = Aes::new(key)?;
        let mut zero = [0; 16];
        aes.encrypt(&mut zero);
        Some(Self { aes, hash: GHash::new(&zero.into()) })
    }
    fn count(&self, nonce: &[u8; 12], number: u32) -> Block {
        let mut block = [0; 16];
        block[..12].copy_from_slice(nonce);
        block[12..].copy_from_slice(&number.to_be_bytes());
        self.aes.encrypt(&mut block);
        block
    }
    fn stream(&self, nonce: &[u8; 12], data: &mut [u8]) {
        for (number, chunk) in (2..).zip(data.chunks_mut(16)) {
            chunk.iter_mut().zip(self.count(nonce, number)).for_each(|(byte, key)| *byte ^= key);
        }
    }
    fn tag(&self, nonce: &[u8; 12], about: &[u8], data: &[u8]) -> Block {
        let mut hash = self.hash.clone();
        hash.update_padded(about);
        hash.update_padded(data);
        let mut sizes = [0; 16];
        sizes[..8].copy_from_slice(&(8 * about.len() as u64).to_be_bytes());
        sizes[8..].copy_from_slice(&(8 * data.len() as u64).to_be_bytes());
        hash.update(&[sizes.into()]);
        let mut tag: Block = hash.finalize().into();
        tag.iter_mut().zip(self.count(nonce, 1)).for_each(|(byte, key)| *byte ^= key);
        tag
    }
    /// Encrypts `data` in its place; the tag of it and of `about`, which goes along unencrypted.
    pub fn seal(&self, nonce: &[u8; 12], about: &[u8], data: &mut [u8]) -> Block {
        self.stream(nonce, data);
        self.tag(nonce, about, data)
    }
    /// Decrypts `data` in its place, if the tag is right.
    pub fn open(&self, nonce: &[u8; 12], about: &[u8], data: &mut [u8], tag: &[u8]) -> bool {
        let good = same(&self.tag(nonce, about, data), tag);
        if good {
            self.stream(nonce, data);
        }
        good
    }
}
