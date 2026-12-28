//! Records, in which everything goes: a kind, a version and a size in the open, and what is in them
//! encrypted once both sides have keys.
use super::secret::Random;
use super::{alert, Alert};
use core::ops::Range;
use crypto::cipher::{cbc_encrypt, cbc_open, Aes, Gcm};
use crypto::{Hash, Hmac};

pub const HEAD: usize = 5;
/// The most in one record, and with what the encryption adds: a block before, a code, and padding.
pub const MOST: usize = 1 << 14;
pub const SEALED: usize = MOST + 16 + 32 + 256;
/// The most that `Direction::seal` adds, with the head.
pub const ADDED: usize = HEAD + 16 + 32 + 16;
const VERSION: [u8; 2] = [3, 3];

/// `repr`: so that memory for a session is all zeros before there is one, and no part of a package's file.
#[repr(u8)]
pub enum Cipher {
    /// None yet: records go in the open.
    Plain,
    /// The key, and the part of the nonce that both sides know.
    Gcm(Gcm, [u8; 4]),
    /// The key, and that of the code with SHA-1 or SHA-256.
    Cbc(Aes, Hash, [u8; 32]),
}
impl Drop for Cipher {
    fn drop(&mut self) {
        if let Self::Cbc(_, _, secret) = self {
            super::wipe(secret);
        }
    }
}

/// What waits to be sent.
pub struct Queue<'a> {
    pub bytes: &'a mut [u8],
    pub filled: usize,
}
impl Queue<'_> {
    pub fn take(&mut self, out: &mut [u8]) -> usize {
        let size = self.filled.min(out.len());
        out[..size].copy_from_slice(&self.bytes[..size]);
        self.bytes.copy_within(size..self.filled, 0);
        self.filled -= size;
        size
    }
}

/// One way of the connection: its keys, and how many records went by with them.
pub struct Direction {
    cipher: Cipher,
    number: u64,
}
impl Direction {
    pub const fn new(cipher: Cipher) -> Self {
        Self { cipher, number: 0 }
    }
    /// What the code of a record is also over, without its size: number, kind and version.
    fn about(&mut self, kind: u8) -> [u8; 11] {
        let mut about = [0; 11];
        about[..8].copy_from_slice(&self.number.to_be_bytes());
        about[8] = kind;
        about[9..].copy_from_slice(&VERSION);
        self.number += 1;
        about
    }
    /// Puts one record with these pieces into `queue`. False if there is no room.
    pub fn seal(&mut self, kind: u8, pieces: &[&[u8]], random: &mut Random, queue: &mut Queue) -> bool {
        let size: usize = pieces.iter().map(|piece| piece.len()).sum();
        let room = &mut queue.bytes[queue.filled..];
        if size > MOST || room.len() < size + ADDED {
            return false;
        }
        let about = self.about(kind);
        let before = match self.cipher {
            Cipher::Plain => 0,
            Cipher::Gcm(..) => 8,
            Cipher::Cbc(..) => 16,
        };
        let (head, room) = room.split_at_mut(HEAD);
        let (first, room) = room.split_at_mut(before);
        let mut at = 0;
        for piece in pieces {
            room[at..at + piece.len()].copy_from_slice(piece);
            at += piece.len();
        }
        let bytes = (size as u16).to_be_bytes();
        match &self.cipher {
            Cipher::Plain => {}
            Cipher::Gcm(key, salt) => {
                // Any number that never comes twice will do.
                first.copy_from_slice(&about[..8]);
                let mut whole = [0; 13];
                whole[..11].copy_from_slice(&about);
                whole[11..].copy_from_slice(&bytes);
                let code = key.seal(&nonce(salt, first), &whole, &mut room[..size]);
                room[size..size + 16].copy_from_slice(&code);
                at += 16;
            }
            Cipher::Cbc(key, hash, secret) => {
                let mut code = Hmac::new(*hash, &secret[..hash.size()]);
                code.update(&about);
                code.update(&bytes);
                code.update(&room[..size]);
                at += code.finish(&mut room[size..]);
                let padding = 16 - at % 16;
                room[at..at + padding].fill(padding as u8 - 1);
                at += padding;
                let mut start = [0; 16];
                random.fill(&mut start);
                first.copy_from_slice(&start);
                cbc_encrypt(key, &start, &mut room[..at]);
            }
        }
        head[0] = kind;
        head[1..3].copy_from_slice(&VERSION);
        head[3..].copy_from_slice(&((before + at) as u16).to_be_bytes());
        queue.filled += HEAD + before + at;
        true
    }
    /// Opens the inside of a record in its place: where in it the content is.
    pub fn open(&mut self, kind: u8, body: &mut [u8]) -> Result<Range<usize>, Alert> {
        let about = self.about(kind);
        let content = match &self.cipher {
            Cipher::Plain => 0..body.len(),
            Cipher::Gcm(key, salt) => {
                let size = body.len().checked_sub(8 + 16).ok_or(alert::BAD_RECORD_MAC)?;
                let (first, rest) = body.split_at_mut(8);
                let (data, code) = rest.split_at_mut(size);
                let mut whole = [0; 13];
                whole[..11].copy_from_slice(&about);
                whole[11..].copy_from_slice(&(size as u16).to_be_bytes());
                if !key.open(&nonce(salt, first), &whole, data, code) {
                    return Err(alert::BAD_RECORD_MAC);
                }
                8..8 + size
            }
            Cipher::Cbc(key, hash, secret) => {
                let (first, data) = body.split_first_chunk_mut::<16>().ok_or(alert::BAD_RECORD_MAC)?;
                let size = cbc_open(key, *hash, &secret[..hash.size()], first, &about, data).ok_or(alert::BAD_RECORD_MAC)?;
                16..16 + size
            }
        };
        if content.len() > MOST { Err(alert::RECORD_OVERFLOW) } else { Ok(content) }
    }
}
fn nonce(salt: &[u8; 4], sent: &[u8]) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[..4].copy_from_slice(salt);
    nonce[4..].copy_from_slice(sent);
    nonce
}
