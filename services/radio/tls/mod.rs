//! A TLS 1.2 client (RFC 5246), for what Radio itself says over TLS: the HTTPS request that tests a
//! connection (https.rs), and a sign-in to a Wi-Fi network of a company or a school, whose TLS goes in EAP
//! packets (targets/moto-g-pure/eap.rs). Apps bring their own.
//!
//! It has what those two need and nothing else: one authority to trust and one name the server must have,
//! AES in GCM or CBC mode, keys agreed over P-256 or P-384 or sent encrypted with RSA, and a certificate of
//! its own where a network asks for one. There is no way to accept any certificate, no session is resumed,
//! nothing is compressed, and keys are not agreed anew. The cryptography is services/crypto.
//!
//! It opens no connection and takes no memory: a `Session` turns the bytes that came (`input`) into bytes to
//! send (`output`), in the `Buffers` it is given. Whatever is wrong ends it for good.
pub mod certificate;
mod der;
pub mod https;
pub mod identity;
pub mod record;
pub mod secret;

pub use certificate::Anchor;
pub use identity::Identity;

use certificate::{PublicKey, SIGNS, TAKES_KEYS};
use core::mem::take;
use crypto::cipher::{Aes, Gcm};
pub use crypto::wipe;
use crypto::{same, Curve, Hash, Hasher, Key, RsaPublic};
use record::{Cipher, Direction, Queue, HEAD, SEALED};
use secret::{expand, Random};

/// Why it ended, in the numbers of RFC 5246, 7.2.
pub type Alert = u8;
pub mod alert {
    pub const CLOSE_NOTIFY: u8 = 0;
    pub const UNEXPECTED_MESSAGE: u8 = 10;
    pub const BAD_RECORD_MAC: u8 = 20;
    pub const RECORD_OVERFLOW: u8 = 22;
    pub const HANDSHAKE_FAILURE: u8 = 40;
    pub const BAD_CERTIFICATE: u8 = 42;
    pub const UNSUPPORTED_CERTIFICATE: u8 = 43;
    pub const CERTIFICATE_EXPIRED: u8 = 45;
    pub const ILLEGAL_PARAMETER: u8 = 47;
    pub const UNKNOWN_CA: u8 = 48;
    pub const DECODE_ERROR: u8 = 50;
    pub const DECRYPT_ERROR: u8 = 51;
    pub const PROTOCOL_VERSION: u8 = 70;
    pub const INTERNAL_ERROR: u8 = 80;
    pub const NO_RENEGOTIATION: u8 = 100;
    pub const UNSUPPORTED_EXTENSION: u8 = 110;
}
const WARNING: u8 = 1;
const FATAL: u8 = 2;

/// Kinds of records.
pub const CHANGE_CIPHER: u8 = 20;
pub const ALERT: u8 = 21;
pub const HANDSHAKE: u8 = 22;
pub const DATA: u8 = 23;
/// Kinds of messages in a handshake.
pub mod message {
    pub const HELLO_REQUEST: u8 = 0;
    pub const CLIENT_HELLO: u8 = 1;
    pub const SERVER_HELLO: u8 = 2;
    pub const CERTIFICATE: u8 = 11;
    pub const SERVER_KEY: u8 = 12;
    pub const CERTIFICATE_REQUEST: u8 = 13;
    pub const SERVER_DONE: u8 = 14;
    pub const CERTIFICATE_VERIFY: u8 = 15;
    pub const CLIENT_KEY: u8 = 16;
    pub const FINISHED: u8 = 20;
}
use message::*;
/// How a handshake names what makes signatures.
pub const BY_RSA: u8 = 1;
pub const BY_ECDSA: u8 = 3;
/// What a server may sign with, the best first. Not SHA-1 (RFC 9155).
const SIGNED_WITH: [Hash; 4] = [Hash::Sha256, Hash::Sha384, Hash::Sha512, Hash::Sha224];
/// Extensions of a hello.
const SERVER_NAME: u16 = 0;
const GROUPS: u16 = 10;
const POINT_FORMATS: u16 = 11;
const SIGNATURES: u16 = 13;
const PROTOCOLS: u16 = 16;
const EXTENDED_MASTER_SECRET: u16 = 23;
const RENEGOTIATION: u16 = 0xff01;

/// How the two get a secret.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exchange {
    /// ECDHE, signed by the server's key: `BY_ECDSA` or `BY_RSA`.
    Signed(u8),
    /// Encrypted with the server's RSA key.
    Encrypted,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Suite {
    pub number: u16,
    pub exchange: Exchange,
    /// How long the AES key is.
    pub key: usize,
    /// CBC, with a code by this one, instead of GCM.
    pub code: Option<Hash>,
    /// What makes keys from secrets.
    pub hash: Hash,
}
const fn suite(number: u16, exchange: Exchange, key: usize, code: Option<Hash>, hash: Hash) -> Suite {
    Suite { number, exchange, key, code, hash }
}
/// What servers that check who joins a network have, the best first.
pub const SUITES: [Suite; 15] = {
    use Exchange::{Encrypted, Signed};
    use Hash::{Sha1, Sha256, Sha384};
    [
        suite(0xc02b, Signed(BY_ECDSA), 16, None, Sha256),
        suite(0xc02f, Signed(BY_RSA), 16, None, Sha256),
        suite(0xc02c, Signed(BY_ECDSA), 32, None, Sha384),
        suite(0xc030, Signed(BY_RSA), 32, None, Sha384),
        suite(0xc023, Signed(BY_ECDSA), 16, Some(Sha256), Sha256),
        suite(0xc027, Signed(BY_RSA), 16, Some(Sha256), Sha256),
        suite(0xc009, Signed(BY_ECDSA), 16, Some(Sha1), Sha256),
        suite(0xc013, Signed(BY_RSA), 16, Some(Sha1), Sha256),
        suite(0xc00a, Signed(BY_ECDSA), 32, Some(Sha1), Sha256),
        suite(0xc014, Signed(BY_RSA), 32, Some(Sha1), Sha256),
        suite(0x009c, Encrypted, 16, None, Sha256),
        suite(0x009d, Encrypted, 32, None, Sha384),
        suite(0x003c, Encrypted, 16, Some(Sha256), Sha256),
        suite(0x002f, Encrypted, 16, Some(Sha1), Sha256),
        suite(0x0035, Encrypted, 32, Some(Sha1), Sha256),
    ]
};
impl Suite {
    /// The keys of one way: what the client (`side` 0) sends with, or the server (1).
    pub fn cipher(&self, side: usize, master: &[u8; 48], client: &[u8; 32], server: &[u8; 32]) -> Option<Cipher> {
        let mut block = [0; 2 * (32 + 32)];
        // Codes first, then the ciphers, then what GCM's nonces start with; for each, the client's first.
        let (code, salt) = self.code.map_or((0, 4), |hash| (hash.size(), 0));
        expand(self.hash, master, b"key expansion", &[server, client], &mut block[..2 * (code + self.key + salt)]);
        let key = &block[2 * code + side * self.key..][..self.key];
        let cipher = match self.code {
            None => {
                let mut salt = [0; 4];
                salt.copy_from_slice(&block[2 * self.key + 4 * side..][..4]);
                Gcm::new(key).map(|key| Cipher::Gcm(key, salt))
            }
            Some(hash) => {
                let mut secret = [0; 32];
                secret[..code].copy_from_slice(&block[side * code..][..code]);
                Aes::new(key).map(|key| Cipher::Cbc(key, hash, secret))
            }
        };
        wipe(&mut block);
        cipher
    }
}

/// How a handshake names a hash.
pub fn hash_number(hash: Hash) -> u8 {
    match hash {
        Hash::Sha1 => 2,
        Hash::Sha224 => 3,
        Hash::Sha256 => 4,
        Hash::Sha384 => 5,
        Hash::Sha512 => 6,
    }
}
pub fn hash_of(number: u8) -> Option<Hash> {
    [Hash::Sha1, Hash::Sha224, Hash::Sha256, Hash::Sha384, Hash::Sha512].into_iter().find(|&hash| hash_number(hash) == number)
}
pub fn curve_number(curve: Curve) -> u8 {
    match curve {
        Curve::P256 => 23,
        Curve::P384 => 24,
    }
}
pub fn curve_of(number: &[u8]) -> Option<Curve> {
    [Curve::P256, Curve::P384].into_iter().find(|&curve| number == [0, curve_number(curve)])
}

/// Everything said in the handshake so far, hashed both ways a suite may ask for.
#[derive(Clone)]
pub struct Transcript([Hasher; 2]);
impl Transcript {
    pub fn new() -> Self {
        Self([Hasher::new(Hash::Sha256), Hasher::new(Hash::Sha384)])
    }
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.iter_mut().for_each(|hash| hash.update(bytes));
    }
    /// Its digest with SHA-384 or else SHA-256, and how long that is.
    pub fn digest(&self, hash: Hash) -> ([u8; 64], usize) {
        let mut out = [0; 64];
        let size = self.0[usize::from(hash == Hash::Sha384)].clone().finish(&mut out);
        (out, size)
    }
    /// What a side says at the end, so that both know they heard the same.
    pub fn finished(&self, hash: Hash, master: &[u8; 48], label: &[u8]) -> [u8; 12] {
        let ((digest, size), mut out) = (self.digest(hash), [0; 12]);
        expand(hash, master, label, &[&digest[..size]], &mut out);
        out
    }
}

/// Reads what a message is made of, front to back.
pub struct Fields<'a>(pub &'a [u8]);
impl<'a> Fields<'a> {
    pub fn take(&mut self, size: usize) -> Result<&'a [u8], Alert> {
        let (taken, rest) = self.0.split_at_checked(size).ok_or(alert::DECODE_ERROR)?;
        self.0 = rest;
        Ok(taken)
    }
    /// A number of this many bytes.
    pub fn number(&mut self, bytes: usize) -> Result<usize, Alert> {
        Ok(self.take(bytes)?.iter().fold(0, |all, &byte| all << 8 | usize::from(byte)))
    }
    /// As many bytes as the number of this many bytes before them says.
    pub fn sized(&mut self, bytes: usize) -> Result<&'a [u8], Alert> {
        let size = self.number(bytes)?;
        self.take(size)
    }
    pub fn end(&self) -> Result<(), Alert> {
        self.0.is_empty().then_some(()).ok_or(alert::DECODE_ERROR)
    }
}
/// Writes a short message, front to back. It must fit.
struct Writer<const SIZE: usize>([u8; SIZE], usize);
impl<const SIZE: usize> Writer<SIZE> {
    fn put(&mut self, bytes: &[u8]) {
        self.0[self.1..self.1 + bytes.len()].copy_from_slice(bytes);
        self.1 += bytes.len();
    }
    /// What `inside` writes, with its size in two bytes before it.
    fn sized(&mut self, inside: impl FnOnce(&mut Self)) {
        let start = self.1;
        self.1 += 2;
        inside(self);
        let size = (self.1 - start - 2) as u16;
        self.0[start..start + 2].copy_from_slice(&size.to_be_bytes());
    }
    fn extension(&mut self, number: u16, inside: impl FnOnce(&mut Self)) {
        self.put(&number.to_be_bytes());
        self.sized(inside);
    }
    fn written(&self) -> &[u8] {
        &self.0[..self.1]
    }
}

/// Memory for one session. What was in it is written over at the end.
pub struct Buffers {
    /// The record that is coming.
    record: [u8; HEAD + SEALED],
    /// In a handshake its message, which may come in many records; later the data that nobody has read.
    message: [u8; 32 * 1024],
    out: [u8; 8 * 1024],
    /// The keys, which are much for a stack.
    peer: Peer,
    reading: Direction,
    writing: Direction,
}
impl Buffers {
    pub const fn new() -> Self {
        Self {
            record: [0; HEAD + SEALED], message: [0; 32 * 1024], out: [0; 8 * 1024],
            peer: Peer::Unknown, reading: Direction::new(Cipher::Plain), writing: Direction::new(Cipher::Plain),
        }
    }
}
/// Radio has them once: it does one thing at a time, and the test of a connection needs the network that a
/// sign-in joined, so the two never have a session at the same time. Whoever takes them sees to that.
pub fn shared() -> *mut Buffers {
    static mut BUFFERS: Buffers = Buffers::new();
    &raw mut BUFFERS
}

/// What a session is for.
pub struct Asked<'a> {
    /// The name the server's certificate must have, and who must have signed for it.
    pub host: &'a [u8],
    pub anchor: Anchor<'a>,
    pub suites: &'static [Suite],
    /// What is spoken inside, for a server that has several.
    pub protocol: Option<&'static [u8]>,
    pub identity: Option<Identity<'a>>,
    /// Now, for the dates in certificates: seconds since 1970.
    pub unix: u64,
}

/// What comes next from the server.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Next {
    Hello,
    Certificate,
    Key,
    /// A request for a certificate, or that it is done.
    RequestOrDone,
    Done,
    ChangeCipher,
    Finished,
    /// The handshake is over, and all is well.
    Data,
    /// The server said that it is over, or something was wrong.
    Closed,
    Failed,
}
/// The server's key, once its certificate is good.
#[repr(u8)] // As for `Cipher`
enum Peer {
    Unknown,
    Rsa(RsaPublic),
    Ec(Curve, [u8; 97]),
}

pub struct Session<'a> {
    asked: Asked<'a>,
    record: &'a mut [u8],
    /// How much of a record came.
    got: usize,
    message: &'a mut [u8],
    filled: usize,
    queue: Queue<'a>,
    random: Random,
    next: Next,
    /// The handshake went well, so what is in `message` is data, also after the end.
    data: bool,
    suite: Suite,
    client: [u8; 32],
    server: [u8; 32],
    transcript: Transcript,
    /// The master secret is also made from the transcript (RFC 7627).
    extended: bool,
    peer: &'a mut Peer,
    /// The server's point for this session.
    share: Option<(Curve, [u8; 97])>,
    /// It wants a certificate, and takes a signature with this hash by the key there is.
    wanted: Option<Option<Hash>>,
    master: [u8; 48],
    reading: &'a mut Direction,
    writing: &'a mut Direction,
    error: i32,
}

// The steps of a handshake that need much of the stack are kept out of each other's frames
// (`inline(never)`): Radio signs in to a network deep in calls of its own.
impl<'a> Session<'a> {
    /// `seed` is as good as the secrets made from it. None if the name is no name, or there is no time.
    pub fn new(buffers: &'a mut Buffers, asked: Asked<'a>, seed: &[u8; 32]) -> Option<Self> {
        if asked.host.is_empty() || asked.host.len() > 255 || asked.unix == 0 || asked.suites.is_empty() {
            return None;
        }
        (buffers.peer, buffers.reading, buffers.writing) = (Peer::Unknown, Direction::new(Cipher::Plain), Direction::new(Cipher::Plain));
        let mut random = Random(*seed);
        let mut client = [0; 32];
        random.fill(&mut client);
        let mut own = Self {
            suite: asked.suites[0], asked, record: &mut buffers.record, got: 0, message: &mut buffers.message, filled: 0,
            queue: Queue { bytes: &mut buffers.out, filled: 0 }, random, next: Next::Hello, data: false, client, server: [0; 32],
            transcript: Transcript::new(), extended: false, peer: &mut buffers.peer, share: None, wanted: None, master: [0; 48],
            reading: &mut buffers.reading, writing: &mut buffers.writing, error: 0,
        };
        own.hello().ok().map(|()| own)
    }

    /// Bytes from the server, in any pieces. False once it is over.
    pub fn input(&mut self, mut data: &[u8]) -> bool {
        while !data.is_empty() && !self.ended() {
            let whole = if self.got < HEAD { HEAD } else { HEAD + usize::from(self.record[3]) * 256 + usize::from(self.record[4]) };
            let (taken, rest) = data.split_at(data.len().min(whole - self.got));
            self.record[self.got..self.got + taken.len()].copy_from_slice(taken);
            self.got += taken.len();
            data = rest;
            let done = if self.got == HEAD { self.head() } else { Ok(()) };
            let done = done.and_then(|()| if self.got >= HEAD && self.got == self.size() { self.whole() } else { Ok(()) });
            if let Err(why) = done {
                self.fail(why);
            }
        }
        !self.ended()
    }
    /// Bytes for the server: how many are now in `out`, 0 if there are none.
    pub fn output(&mut self, out: &mut [u8]) -> usize {
        self.queue.take(out)
    }
    /// The server is who it should be, and what is sent and read from now on is with it alone.
    pub fn established(&self) -> bool {
        self.next == Next::Data
    }
    /// The server said that nothing more comes, and nothing was wrong.
    pub fn closed(&self) -> bool {
        self.next == Next::Closed
    }
    /// Nothing more goes in or out.
    pub fn ended(&self) -> bool {
        matches!(self.next, Next::Closed | Next::Failed)
    }
    /// Why it ended: 0 if it did not, the alert this side sent, or 256 and the alert that came.
    pub fn error(&self) -> i32 {
        self.error
    }
    /// Key material for a purpose of its own (RFC 5705, without a context).
    pub fn export(&self, label: &[u8], out: &mut [u8]) -> bool {
        if self.established() {
            expand(self.suite.hash, &self.master, label, &[&self.client, &self.server], out);
        }
        self.established()
    }
    /// Sends data, in one record.
    pub fn write(&mut self, data: &[u8]) -> bool {
        self.established() && self.writing.seal(DATA, &[data], &mut self.random, &mut self.queue)
    }
    /// Data that came: of one record in each call, as much of it as fits. 0 if there is none.
    pub fn read(&mut self, out: &mut [u8]) -> usize {
        if !self.data || self.filled == 0 {
            return 0;
        }
        let there = usize::from(self.message[0]) << 8 | usize::from(self.message[1]);
        let size = there.min(out.len());
        out[..size].copy_from_slice(&self.message[2..2 + size]);
        // What is left of a record keeps a size before it.
        let gone = if size == there { 2 + size } else { size };
        self.message.copy_within(gone..self.filled, 0);
        self.filled -= gone;
        if size < there {
            self.message[..2].copy_from_slice(&((there - size) as u16).to_be_bytes());
        }
        size
    }

    /// The end, with what was wrong for the server to know.
    fn fail(&mut self, why: Alert) {
        self.next = Next::Failed;
        self.error = why.into();
        self.say(ALERT, &[&[FATAL, why]]);
    }
    fn say(&mut self, kind: u8, pieces: &[&[u8]]) -> bool {
        self.writing.seal(kind, pieces, &mut self.random, &mut self.queue)
    }
    /// Sends a message of the handshake.
    fn tell(&mut self, kind: u8, pieces: &[&[u8]]) -> Result<(), Alert> {
        let size: usize = pieces.iter().map(|piece| piece.len()).sum();
        let head = [kind, (size >> 16) as u8, (size >> 8) as u8, size as u8];
        self.transcript.update(&head);
        pieces.iter().for_each(|piece| self.transcript.update(piece));
        let mut all: [&[u8]; 5] = [&head, &[], &[], &[], &[]];
        all[1..1 + pieces.len()].copy_from_slice(pieces);
        self.say(HANDSHAKE, &all).then_some(()).ok_or(alert::INTERNAL_ERROR)
    }

    #[inline(never)]
    fn hello(&mut self) -> Result<(), Alert> {
        let mut hello = Writer([0; 640], 0);
        hello.put(&[3, 3]);
        hello.put(&self.client);
        hello.put(&[0]);
        hello.sized(|to| self.asked.suites.iter().for_each(|suite| to.put(&suite.number.to_be_bytes())));
        hello.put(&[1, 0]);
        let (host, protocol) = (self.asked.host, self.asked.protocol);
        hello.sized(|to| {
            to.extension(SERVER_NAME, |to| {
                to.sized(|to| {
                    to.put(&[0]);
                    to.sized(|to| to.put(host));
                })
            });
            to.extension(GROUPS, |to| to.sized(|to| [Curve::P256, Curve::P384].iter().for_each(|&curve| to.put(&[0, curve_number(curve)]))));
            to.extension(POINT_FORMATS, |to| to.put(&[1, 0]));
            to.extension(SIGNATURES, |to| {
                to.sized(|to| {
                    for hash in SIGNED_WITH {
                        to.put(&[hash_number(hash), BY_ECDSA, hash_number(hash), BY_RSA]);
                    }
                })
            });
            if let Some(protocol) = protocol {
                to.extension(PROTOCOLS, |to| {
                    to.sized(|to| {
                        to.put(&[protocol.len() as u8]);
                        to.put(protocol);
                    })
                });
            }
            to.extension(EXTENDED_MASTER_SECRET, |_| {});
            to.extension(RENEGOTIATION, |to| to.put(&[0]));
        });
        self.tell(CLIENT_HELLO, &[hello.written()])
    }

    /// How long the record is, once its head is there.
    fn size(&self) -> usize {
        HEAD + (usize::from(self.record[3]) << 8 | usize::from(self.record[4]))
    }
    fn head(&mut self) -> Result<(), Alert> {
        if !(CHANGE_CIPHER..=DATA).contains(&self.record[0]) {
            return Err(alert::UNEXPECTED_MESSAGE);
        }
        // Before there is a version, a server may write another in its records.
        if self.record[1] != 3 || (self.record[2] != 3 && self.next != Next::Hello) {
            return Err(alert::PROTOCOL_VERSION);
        }
        if self.size() > self.record.len() { Err(alert::RECORD_OVERFLOW) } else { Ok(()) }
    }
    fn whole(&mut self) -> Result<(), Alert> {
        let (kind, size) = (self.record[0], take(&mut self.got));
        let record = take(&mut self.record);
        let body = &mut record[HEAD..size];
        let done = self.reading.open(kind, body).and_then(|content| self.content(kind, &body[content]));
        self.record = record;
        done
    }
    fn content(&mut self, kind: u8, content: &[u8]) -> Result<(), Alert> {
        match kind {
            // After the first that ends it no other counts.
            ALERT => return content.chunks(2).try_for_each(|one| if self.ended() { Ok(()) } else { self.alert(one) }),
            HANDSHAKE if self.next == Next::Data => {
                // It may ask for a new handshake at any time, and gets none.
                if content.is_empty() || content.len() % 4 != 0 || content.iter().any(|&byte| byte != HELLO_REQUEST) {
                    return Err(alert::UNEXPECTED_MESSAGE);
                }
                return self.say(ALERT, &[&[WARNING, alert::NO_RENEGOTIATION]]).then_some(()).ok_or(alert::INTERNAL_ERROR);
            }
            HANDSHAKE if !content.is_empty() => {
                let room = self.message.get_mut(self.filled..self.filled + content.len()).ok_or(alert::HANDSHAKE_FAILURE)?;
                room.copy_from_slice(content);
                self.filled += content.len();
            }
            CHANGE_CIPHER if self.next == Next::ChangeCipher && self.filled == 0 && content == [1] => {
                let cipher = self.suite.cipher(1, &self.master, &self.client, &self.server);
                *self.reading = Direction::new(cipher.ok_or(alert::INTERNAL_ERROR)?);
                self.next = Next::Finished;
                return Ok(());
            }
            DATA if self.next == Next::Data => {
                if !content.is_empty() {
                    let room = self.message.get_mut(self.filled..self.filled + 2 + content.len()).ok_or(alert::INTERNAL_ERROR)?;
                    room[..2].copy_from_slice(&(content.len() as u16).to_be_bytes());
                    room[2..].copy_from_slice(content);
                    self.filled += 2 + content.len();
                }
                return Ok(());
            }
            _ => return Err(alert::UNEXPECTED_MESSAGE),
        }
        let message = take(&mut self.message);
        let done = self.messages(message);
        self.message = message;
        done
    }
    fn alert(&mut self, one: &[u8]) -> Result<(), Alert> {
        match one {
            &[_, alert::CLOSE_NOTIFY] => {
                self.say(ALERT, &[&[WARNING, alert::CLOSE_NOTIFY]]);
                self.next = Next::Closed;
            }
            &[WARNING, _] => {}
            &[FATAL, why] => {
                self.next = Next::Failed;
                self.error = 256 + i32::from(why);
            }
            _ => return Err(alert::DECODE_ERROR),
        }
        Ok(())
    }
    /// All messages that are there as a whole.
    #[inline(never)]
    fn messages(&mut self, message: &mut [u8]) -> Result<(), Alert> {
        let mut from = 0;
        while let Some(&[kind, high, middle, low]) = message[from..self.filled].first_chunk::<4>() {
            let size = usize::from(high) << 16 | usize::from(middle) << 8 | usize::from(low);
            // Longer than any certificates it should need.
            if size > message.len() - 4 {
                return Err(alert::HANDSHAKE_FAILURE);
            }
            let Some(whole) = message[from..self.filled].get(..4 + size) else { break };
            from += 4 + size;
            if kind == HELLO_REQUEST && size == 0 {
                continue;
            }
            // Its last message is about all before it.
            let expected = self.transcript.finished(self.suite.hash, &self.master, b"server finished");
            self.transcript.update(whole);
            if kind == FINISHED && self.next == Next::Finished {
                if !same(&whole[4..], &expected) {
                    return Err(alert::DECRYPT_ERROR);
                }
                if from != self.filled {
                    return Err(alert::UNEXPECTED_MESSAGE);
                }
                (self.next, self.data) = (Next::Data, true);
            } else {
                self.heard(kind, &whole[4..])?;
            }
        }
        message.copy_within(from..self.filled, 0);
        self.filled -= from;
        Ok(())
    }
    fn heard(&mut self, kind: u8, body: &[u8]) -> Result<(), Alert> {
        match (kind, self.next) {
            (SERVER_HELLO, Next::Hello) => {
                self.answer(body)?;
                self.next = Next::Certificate;
            }
            (CERTIFICATE, Next::Certificate) => {
                let mut fields = Fields(body);
                let chain = fields.sized(3)?;
                fields.end()?;
                *self.peer = self.trusted(chain)?;
                self.next = if self.suite.exchange == Exchange::Encrypted { Next::RequestOrDone } else { Next::Key };
            }
            (SERVER_KEY, Next::Key) => {
                self.share = Some(self.signed(body)?);
                self.next = Next::RequestOrDone;
            }
            (CERTIFICATE_REQUEST, Next::RequestOrDone) => {
                let mut fields = Fields(body);
                fields.sized(1)?;
                let takes = fields.sized(2)?;
                // The authorities it names: there is only one certificate to choose.
                fields.sized(2)?;
                fields.end()?;
                let kind = self.asked.identity.and_then(|identity| identity.private()).map(|key| key.kind());
                let fits = |hash: &Hash| takes.chunks(2).any(|one| kind.is_some_and(|kind| one == [hash_number(*hash), kind]));
                self.wanted = Some([Hash::Sha256, Hash::Sha384].into_iter().find(fits));
                self.next = Next::Done;
            }
            (SERVER_DONE, Next::RequestOrDone | Next::Done) => {
                Fields(body).end()?;
                self.finish()?;
                self.next = Next::ChangeCipher;
            }
            _ => return Err(alert::UNEXPECTED_MESSAGE),
        }
        Ok(())
    }
    /// The server's hello: which of all that was offered it takes.
    fn answer(&mut self, body: &[u8]) -> Result<(), Alert> {
        let mut fields = Fields(body);
        if fields.take(2)? != [3, 3] {
            return Err(alert::PROTOCOL_VERSION);
        }
        self.server.copy_from_slice(fields.take(32)?);
        if fields.sized(1)?.len() > 32 {
            return Err(alert::DECODE_ERROR);
        }
        let suite = fields.number(2)?;
        self.suite = *self.asked.suites.iter().find(|known| usize::from(known.number) == suite).ok_or(alert::ILLEGAL_PARAMETER)?;
        if fields.number(1)? != 0 {
            return Err(alert::ILLEGAL_PARAMETER);
        }
        // It may leave them out as a whole.
        let mut extensions = Fields(if fields.0.is_empty() { &[] } else { fields.sized(2)? });
        fields.end()?;
        let mut seen = 0u8;
        while !extensions.0.is_empty() {
            let (number, inside) = (extensions.number(2)? as u16, extensions.sized(2)?);
            let (which, good) = match number {
                SERVER_NAME => (1, inside.is_empty()),
                POINT_FORMATS => (2, Fields(inside).sized(1)?.contains(&0)),
                PROTOCOLS if self.asked.protocol.is_some() => {
                    let mut names = Fields(Fields(inside).sized(2)?);
                    (4, Some(names.sized(1)?) == self.asked.protocol && names.0.is_empty())
                }
                EXTENDED_MASTER_SECRET => {
                    self.extended = true;
                    (8, inside.is_empty())
                }
                // The first handshake has none before it.
                RENEGOTIATION => (16, inside == [0]),
                _ => return Err(alert::UNSUPPORTED_EXTENSION),
            };
            if seen & which != 0 || !good {
                return Err(alert::ILLEGAL_PARAMETER);
            }
            seen |= which;
        }
        Ok(())
    }
    /// The key of the server's certificate, if that is good and fits what the suite does with it.
    #[inline(never)]
    fn trusted(&self, chain: &[u8]) -> Result<Peer, Alert> {
        let own = certificate::check(chain, &self.asked.anchor, self.asked.host, self.asked.unix)?;
        let (kind, usage) = match self.suite.exchange {
            Exchange::Signed(kind) => (kind, SIGNS),
            Exchange::Encrypted => (BY_RSA, TAKES_KEYS),
        };
        if !own.may(usage) || !own.server {
            return Err(alert::UNSUPPORTED_CERTIFICATE);
        }
        match own.key {
            PublicKey::Rsa { modulus, exponent } if kind == BY_RSA => RsaPublic::new(modulus, exponent).map(Peer::Rsa),
            PublicKey::Ec(curve, bytes) if kind == BY_ECDSA && bytes.len() == curve.point() => {
                let mut point = [0; 97];
                point[..bytes.len()].copy_from_slice(bytes);
                Some(Peer::Ec(curve, point))
            }
            _ => None,
        }
        .ok_or(alert::UNSUPPORTED_CERTIFICATE)
    }
    /// The server's point for this session, which its key has signed.
    #[inline(never)]
    fn signed(&self, body: &[u8]) -> Result<(Curve, [u8; 97]), Alert> {
        let mut fields = Fields(body);
        // A curve by its name
        if fields.number(1)? != 3 {
            return Err(alert::ILLEGAL_PARAMETER);
        }
        let curve = curve_of(fields.take(2)?).ok_or(alert::ILLEGAL_PARAMETER)?;
        let bytes = fields.sized(1)?;
        let about = &body[..4 + bytes.len()];
        let (hash, kind) = (fields.number(1)? as u8, fields.number(1)? as u8);
        let signature = fields.sized(2)?;
        fields.end()?;
        let fits = |hash: &Hash| SIGNED_WITH.contains(hash) && self.suite.exchange == Exchange::Signed(kind);
        let hash = hash_of(hash).filter(fits).ok_or(alert::ILLEGAL_PARAMETER)?;
        let (mut hasher, mut digest) = (Hasher::new(hash), [0; 64]);
        [&self.client[..], &self.server, about].into_iter().for_each(|piece| hasher.update(piece));
        let size = hasher.finish(&mut digest);
        let good = match &self.peer {
            Peer::Rsa(key) => key.verify(hash, &digest[..size], signature),
            Peer::Ec(curve, key) => curve.verify_der(&key[..curve.point()], &digest[..size], signature),
            Peer::Unknown => false,
        };
        if !good {
            return Err(alert::DECRYPT_ERROR);
        }
        let mut point = [0; 97];
        point.get_mut(..bytes.len()).filter(|_| bytes.len() == curve.point()).ok_or(alert::ILLEGAL_PARAMETER)?.copy_from_slice(bytes);
        Ok((curve, point))
    }
    /// This side's half: its certificate if it was asked for one, its part of the secret, and that from now
    /// on it encrypts.
    #[inline(never)]
    fn finish(&mut self) -> Result<(), Alert> {
        let signs = self.wanted.flatten().and_then(|hash| Some((self.asked.identity?, hash)));
        if self.wanted.is_some() {
            let size = |bytes: usize| [(bytes >> 16) as u8, (bytes >> 8) as u8, bytes as u8];
            match signs {
                Some((Identity { certificate, .. }, _)) => {
                    self.tell(CERTIFICATE, &[&size(certificate.len() + 3), &size(certificate.len()), certificate])?;
                }
                None => self.tell(CERTIFICATE, &[&size(0)])?,
            }
        }
        self.secret()?;
        if let Some((identity, hash)) = signs {
            self.sign(&identity, hash)?;
        }
        if !self.say(CHANGE_CIPHER, &[&[1]]) {
            return Err(alert::INTERNAL_ERROR);
        }
        let cipher = self.suite.cipher(0, &self.master, &self.client, &self.server);
        *self.writing = Direction::new(cipher.ok_or(alert::INTERNAL_ERROR)?);
        let last = self.transcript.finished(self.suite.hash, &self.master, b"client finished");
        self.tell(FINISHED, &[&last])
    }
    /// Its part of the secret, and from the whole of it the master secret.
    #[inline(never)]
    fn secret(&mut self) -> Result<(), Alert> {
        // Longest for P-384
        let mut secret = [0; 48];
        let secret_size = match (self.share, &*self.peer) {
            (Some((curve, theirs)), _) => {
                let key = loop {
                    let mut own = [0; 48];
                    self.random.fill(&mut own);
                    let key = Key::new(curve, &own[..curve.size()]);
                    wipe(&mut own);
                    if let Some(key) = key {
                        break key;
                    }
                };
                let mut point = [0; 97];
                let size = key.public(&mut point);
                if !key.shared(&theirs[..size], &mut secret) {
                    return Err(alert::ILLEGAL_PARAMETER);
                }
                self.tell(CLIENT_KEY, &[&[size as u8], &point[..size]])?;
                curve.size()
            }
            (None, Peer::Rsa(key)) => {
                self.random.fill(&mut secret);
                // The version that was offered, so that no one in between can have made it an older one.
                secret[..2].copy_from_slice(&[3, 3]);
                let (mut sealed, size) = ([0; 512], key.size());
                if !key.encrypt(&secret, |bytes| self.random.fill(bytes), &mut sealed) {
                    return Err(alert::INTERNAL_ERROR);
                }
                self.tell(CLIENT_KEY, &[&(size as u16).to_be_bytes(), &sealed[..size]])?;
                48
            }
            _ => return Err(alert::INTERNAL_ERROR),
        };
        let hash = self.suite.hash;
        if self.extended {
            let (digest, size) = self.transcript.digest(hash);
            expand(hash, &secret[..secret_size], b"extended master secret", &[&digest[..size]], &mut self.master);
        } else {
            expand(hash, &secret[..secret_size], b"master secret", &[&self.client, &self.server], &mut self.master);
        }
        wipe(&mut secret);
        Ok(())
    }
    /// That the certificate it sent is its own.
    #[inline(never)]
    fn sign(&mut self, identity: &Identity, hash: Hash) -> Result<(), Alert> {
        let (digest, size) = self.transcript.digest(hash);
        let mut signature = [0; 512];
        let key = identity.private().ok_or(alert::INTERNAL_ERROR)?;
        let size = key.sign(hash, &digest[..size], &mut signature).ok_or(alert::INTERNAL_ERROR)?;
        let head = [hash_number(hash), key.kind(), (size >> 8) as u8, size as u8];
        self.tell(CERTIFICATE_VERIFY, &[&head, &signature[..size]])
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        wipe(&mut self.master);
        wipe(self.record);
        wipe(self.message);
        wipe(self.queue.bytes);
        // The keys write over themselves.
        (*self.reading, *self.writing) = (Direction::new(Cipher::Plain), Direction::new(Cipher::Plain));
    }
}
