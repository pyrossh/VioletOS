//! The other end of a TLS 1.2 connection, for tests only: a server with one certificate, which may ask for the
//! client's. It speaks through the parts of the client (..), so that both agree says nothing of whether they
//! are right: test_tls.py has OpenSSL as the server for that. The software access point of
//! tests/integration/radio/ap.rs signs a phone in with it.
use super::tls::certificate::{self, Anchor, PublicKey};
use super::tls::identity::Private;
use super::tls::record::{Cipher, Direction, Queue, ADDED, HEAD, MOST};
use super::tls::secret::{expand, Random};
use super::tls::{alert, curve_number, curve_of, hash_number, hash_of, message, Alert, Exchange, Fields, Suite, Transcript, SUITES};
use super::tls::{ALERT, BY_ECDSA, CHANGE_CIPHER, DATA, HANDSHAKE};
use crypto::{Curve, Hash, Hasher, Key};

pub struct Server {
    /// Its own first; each in DER.
    pub certificates: Vec<Vec<u8>>,
    pub key: Private,
    /// Ask for a certificate that this authority signed for this name.
    pub client: Option<(Vec<u8>, &'static [u8])>,
    /// Those it takes, and what else it may do or leave.
    pub suites: Vec<u16>,
    pub curve: Curve,
    pub hash: Hash,
    pub extended: bool,
    pub random: Random,
    pub alert: Option<u8>,
    suite: Suite,
    coming: Vec<u8>,
    heard: Vec<u8>,
    out: Vec<u8>,
    data: Vec<Vec<u8>>,
    client_random: [u8; 32],
    server_random: [u8; 32],
    transcript: Transcript,
    share: Option<Key>,
    client_key: Option<Vec<u8>>,
    master: [u8; 48],
    pub master_ready: bool,
    reading: Direction,
    writing: Direction,
    pub up: bool,
    failed: bool,
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

impl Server {
    pub fn new(certificates: Vec<Vec<u8>>, key: &[u8], seed: [u8; 32]) -> Self {
        Self {
            certificates, key: Private::read(key).expect("a private key"), client: None, suites: SUITES.iter().map(|suite| suite.number).collect(),
            curve: Curve::P256, hash: Hash::Sha256, extended: true, random: Random(seed), alert: None, suite: SUITES[0],
            coming: Vec::new(), heard: Vec::new(), out: Vec::new(), data: Vec::new(), client_random: [0; 32], server_random: [0; 32],
            transcript: Transcript::new(), share: None, client_key: None, master: [0; 48], master_ready: false,
            reading: Direction::new(Cipher::Plain), writing: Direction::new(Cipher::Plain), up: false, failed: false,
        }
    }
    /// Bytes from the client. False once it is over.
    pub fn input(&mut self, bytes: &[u8]) -> bool {
        self.coming.extend_from_slice(bytes);
        while !self.failed && self.coming.len() >= HEAD {
            let size = HEAD + usize::from(self.coming[3]) * 256 + usize::from(self.coming[4]);
            if self.coming.len() < size {
                break;
            }
            let mut record: Vec<u8> = self.coming.drain(..size).collect();
            let kind = record[0];
            let done = self.reading.open(kind, &mut record[HEAD..]).and_then(|content| self.content(kind, &record[HEAD..][content]));
            if let Err(why) = done {
                self.failed = true;
                self.say(ALERT, &[2, why]);
            }
        }
        !self.failed
    }
    pub fn output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
    pub fn read(&mut self) -> Option<Vec<u8>> {
        (!self.data.is_empty()).then(|| self.data.remove(0))
    }
    pub fn export(&self, label: &[u8], out: &mut [u8]) {
        assert!(self.up);
        expand(self.suite.hash, &self.master, label, &[&self.client_random, &self.server_random], out);
    }
    /// One record, whatever its kind.
    pub fn say(&mut self, kind: u8, content: &[u8]) {
        assert!(content.len() <= MOST);
        let mut bytes = vec![0; content.len() + ADDED];
        let mut queue = Queue { bytes: &mut bytes, filled: 0 };
        assert!(self.writing.seal(kind, &[content], &mut self.random, &mut queue));
        let filled = queue.filled;
        self.out.extend_from_slice(&bytes[..filled]);
    }
    fn tell(&mut self, kind: u8, body: &[u8]) {
        let mut whole = vec![kind];
        whole.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        whole.extend_from_slice(body);
        self.transcript.update(&whole);
        whole.chunks(MOST).for_each(|part| self.say(HANDSHAKE, part));
    }
    fn content(&mut self, kind: u8, content: &[u8]) -> Result<(), Alert> {
        match kind {
            ALERT => {
                self.alert = Some(content[1]);
                self.failed |= content[0] == 2 || content[1] == 0;
            }
            DATA if self.up => self.data.push(content.to_vec()),
            CHANGE_CIPHER if self.master_ready && self.heard.is_empty() => {
                let cipher = self.suite.cipher(0, &self.master, &self.client_random, &self.server_random);
                self.reading = Direction::new(cipher.unwrap());
            }
            HANDSHAKE => {
                self.heard.extend_from_slice(content);
                while self.heard.len() >= 4 {
                    let size = 4 + usize::from(self.heard[2]) * 256 + usize::from(self.heard[3]);
                    if self.heard.len() < size {
                        break;
                    }
                    let whole: Vec<u8> = self.heard.drain(..size).collect();
                    self.message(&whole)?;
                }
            }
            _ => return Err(alert::UNEXPECTED_MESSAGE),
        }
        Ok(())
    }
    fn message(&mut self, whole: &[u8]) -> Result<(), Alert> {
        let (kind, body) = (whole[0], &whole[4..]);
        let before = self.transcript.clone();
        self.transcript.update(whole);
        match kind {
            message::CLIENT_HELLO => self.hello(body),
            message::CERTIFICATE => {
                let (ca, name) = self.client.clone().ok_or(alert::UNEXPECTED_MESSAGE)?;
                let chain = Fields(body).sized(3)?;
                if chain.is_empty() {
                    return Err(alert::HANDSHAKE_FAILURE);
                }
                self.client_key = Some(chain.to_vec());
                certificate::check(chain, &Anchor::new(&ca).unwrap(), name, now()).map(|_| ())
            }
            message::CLIENT_KEY => self.secret(body),
            message::CERTIFICATE_VERIFY => {
                let chain = self.client_key.take().ok_or(alert::UNEXPECTED_MESSAGE)?;
                let (ca, name) = self.client.clone().unwrap();
                let ca = Anchor::new(&ca).unwrap();
                let own = certificate::check(&chain, &ca, name, now())?;
                let mut fields = Fields(body);
                let hash = hash_of(fields.number(1)? as u8).unwrap();
                assert_eq!(fields.number(1)? == usize::from(BY_ECDSA), matches!(own.key, PublicKey::Ec(..)));
                let (digest, size) = before.digest(hash);
                own.key.verify(hash, &digest[..size], fields.sized(2)?).then_some(()).ok_or(alert::DECRYPT_ERROR)
            }
            message::FINISHED => {
                if self.client_key.is_some() || body != before.finished(self.suite.hash, &self.master, b"client finished") {
                    return Err(alert::DECRYPT_ERROR);
                }
                self.say(CHANGE_CIPHER, &[1]);
                let cipher = self.suite.cipher(1, &self.master, &self.client_random, &self.server_random);
                self.writing = Direction::new(cipher.unwrap());
                let last = self.transcript.finished(self.suite.hash, &self.master, b"server finished");
                self.tell(message::FINISHED, &last);
                self.up = true;
                Ok(())
            }
            _ => Err(alert::UNEXPECTED_MESSAGE),
        }
    }
    fn hello(&mut self, body: &[u8]) -> Result<(), Alert> {
        let mut fields = Fields(body);
        assert_eq!(fields.take(2)?, [3, 3]);
        self.client_random.copy_from_slice(fields.take(32)?);
        assert!(fields.sized(1)?.is_empty());
        let offered = fields.sized(2)?;
        assert_eq!(fields.sized(1)?, [0]);
        let mut extensions = Fields(fields.sized(2)?);
        fields.end()?;
        let mut extended = false;
        while !extensions.0.is_empty() {
            extended |= extensions.number(2)? == 23;
            extensions.sized(2)?;
        }
        self.suite = *offered
            .chunks(2)
            .map(|one| u16::from_be_bytes([one[0], one[1]]))
            .filter(|number| self.suites.contains(number))
            .filter_map(|number| SUITES.iter().find(|suite| suite.number == number))
            .find(|suite| match suite.exchange {
                Exchange::Signed(kind) => kind == self.key.kind(),
                Exchange::Encrypted => self.key.kind() != BY_ECDSA,
            })
            .ok_or(alert::HANDSHAKE_FAILURE)?;
        self.extended &= extended;
        let mut random = [0; 32];
        self.random.fill(&mut random);
        self.server_random = random;
        let mut hello = vec![3, 3];
        hello.extend_from_slice(&random);
        hello.extend_from_slice(&[4, 1, 2, 3, 4]);
        hello.extend_from_slice(&self.suite.number.to_be_bytes());
        hello.push(0);
        let extensions: &[u8] = if self.extended { &[0, 9, 0xff, 1, 0, 1, 0, 0, 23, 0, 0] } else { &[0, 5, 0xff, 1, 0, 1, 0] };
        hello.extend_from_slice(extensions);
        self.tell(message::SERVER_HELLO, &hello);
        let mut chain = Vec::new();
        for one in &self.certificates {
            chain.extend_from_slice(&(one.len() as u32).to_be_bytes()[1..]);
            chain.extend_from_slice(one);
        }
        let mut whole = (chain.len() as u32).to_be_bytes()[1..].to_vec();
        whole.append(&mut chain);
        self.tell(message::CERTIFICATE, &whole);
        if let Exchange::Signed(kind) = self.suite.exchange {
            let share = loop {
                let mut own = [0; 48];
                self.random.fill(&mut own);
                if let Some(key) = Key::new(self.curve, &own[..self.curve.size()]) {
                    break key;
                }
            };
            let mut point = [0; 97];
            let size = share.public(&mut point);
            self.share = Some(share);
            let mut body = vec![3, 0, curve_number(self.curve), size as u8];
            body.extend_from_slice(&point[..size]);
            assert_eq!(curve_of(&body[1..3]), Some(self.curve));
            let (mut hasher, mut digest, mut signature) = (Hasher::new(self.hash), [0; 64], [0; 512]);
            [&self.client_random[..], &self.server_random, &body].into_iter().for_each(|piece| hasher.update(piece));
            let size = hasher.finish(&mut digest);
            let size = self.key.sign(self.hash, &digest[..size], &mut signature).unwrap();
            body.extend_from_slice(&[hash_number(self.hash), kind, (size >> 8) as u8, size as u8]);
            body.extend_from_slice(&signature[..size]);
            self.tell(message::SERVER_KEY, &body);
        }
        if self.client.is_some() {
            self.tell(message::CERTIFICATE_REQUEST, &[2, 64, 1, 0, 8, 4, 3, 4, 1, 5, 3, 5, 1, 0, 0]);
        }
        self.tell(message::SERVER_DONE, &[]);
        Ok(())
    }
    fn secret(&mut self, body: &[u8]) -> Result<(), Alert> {
        let mut secret = [0; 48];
        let mut fields = Fields(body);
        let size = match (&self.share, &self.key) {
            (Some(share), _) => {
                if !share.shared(fields.sized(1)?, &mut secret) {
                    return Err(alert::ILLEGAL_PARAMETER);
                }
                share.curve().size()
            }
            (None, Private::Rsa(key)) => {
                let mut block = fields.sized(2)?.to_vec();
                assert!(key.decrypt(&mut block, &mut secret) && secret[..2] == [3, 3]);
                48
            }
            _ => unreachable!(),
        };
        fields.end()?;
        if self.extended {
            let (digest, taken) = self.transcript.digest(self.suite.hash);
            expand(self.suite.hash, &secret[..size], b"extended master secret", &[&digest[..taken]], &mut self.master);
        } else {
            expand(self.suite.hash, &secret[..size], b"master secret", &[&self.client_random, &self.server_random], &mut self.master);
        }
        self.master_ready = true;
        Ok(())
    }
}
