//! The access point's side, for the one phone that the Moto G Pure's own network has, with a password (WPA2).
use super::frame::{self, Keys, Sign};
use super::{Link, Way};
use crypto::cipher::wrap;
use crypto::wipe;

/// What it says in its beacon that it can do (softap.rs): CCMP and a password.
pub const RSN: [u8; 22] = [48, 20, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 2, 0, 0];
/// A packet is sent again after a second, and four times at most.
const TRIES: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Idle,
    /// The first packet went, or the third.
    First,
    Third,
    Done,
    Failed,
}
/// The phone's address, and what the two of them have between them.
pub struct AccessPoint {
    pub step: Step,
    own: [u8; 6],
    phone: [u8; 6],
    secret: [u8; 32],
    nonce: [u8; 32],
    group: [u8; 16],
    /// The last packet's number, which each has for itself (a phone takes none twice), and the first one of
    /// this step: an answer to any of them will do.
    counter: u64,
    from: u64,
    keys: Option<Keys>,
    /// When the last packet went, and how often it did.
    sent: u32,
    tries: u8,
    /// Packets that came, and those that were signed with another password.
    received: u8,
    wrong: u8,
}

impl AccessPoint {
    pub const IDLE: Self = Self {
        step: Step::Idle,
        own: [0; 6],
        phone: [0; 6],
        secret: [0; 32],
        nonce: [0; 32],
        group: [0; 16],
        counter: 0,
        from: 1,
        keys: None,
        sent: 0,
        tries: 0,
        received: 0,
        wrong: 0,
    };
    /// A phone has joined. `now` is any clock.
    pub fn start(&mut self, own: &[u8; 6], phone: &[u8; 6], secret: &[u8; 32], now: u32, link: &mut impl Link) -> bool {
        *self = Self::IDLE;
        (self.own, self.phone, self.secret) = (*own, *phone, *secret);
        self.step = Step::First;
        let good = link.random(&mut self.nonce) && link.random(&mut self.group) && self.send(now, link);
        if !good {
            self.step = Step::Failed;
        }
        good
    }
    /// Sends the packet of this step.
    fn send(&mut self, now: u32, link: &mut impl Link) -> bool {
        use frame::{ACK, HEAD, HIDDEN, INSTALL, PAIRWISE, SECURE, SIGNED};
        const INFO: u16 = Sign::Sha1 as u16 | PAIRWISE | ACK;
        (self.sent, self.tries, self.counter) = (now, self.tries + 1, self.counter + 1);
        let mut packet = [0; HEAD + 64];
        let Some(keys) = self.keys.as_ref().filter(|_| self.step == Step::Third) else {
            let size = frame::write(&mut packet, INFO, 16, self.counter, &self.nonce, &[]);
            return link.send(&packet[..size]);
        };
        // The beacon's element, and the group's key with the number 1, filled up to whole pieces.
        let mut data = [0; 8 + 48];
        data[8..30].copy_from_slice(&RSN);
        data[30..38].copy_from_slice(&[0xdd, 22, 0x00, 0x0f, 0xac, 1, 1, 0]);
        data[38..54].copy_from_slice(&self.group);
        data[54] = 0xdd;
        wrap(&keys.hide, &mut data);
        let size = frame::write(&mut packet, INFO | INSTALL | SIGNED | SECURE | HIDDEN, 16, self.counter, &self.nonce, &[&data]);
        keys.sign(Sign::Sha1, &mut packet[..size]);
        link.send(&packet[..size])
    }
    /// A packet of kind 0x888e from the phone. False: this handshake failed.
    pub fn hear(&mut self, packet: &mut [u8], now: u32, link: &mut impl Link) -> bool {
        use frame::{ACK, PAIRWISE, REQUEST, SECURE, SIGNED};
        if matches!(self.step, Step::Idle | Step::Done | Step::Failed) {
            return self.step != Step::Failed;
        }
        let Ok((head, packet)) = frame::read(packet) else { return true };
        self.received = self.received.saturating_add(1);
        // Not one that asks for an answer: that is its own, which somebody sent back.
        let kind = head.info & (SIGNED | PAIRWISE | ACK | REQUEST);
        if !(self.from..=self.counter).contains(&head.counter) || kind != SIGNED | PAIRWISE {
            return true;
        }
        if self.step == Step::First {
            let keys = Keys::new(Way::Password, &self.secret, [&self.own, &self.phone], [&self.nonce, &head.nonce]);
            if !keys.signed(Sign::Sha1, packet) {
                // Another password, or an old packet: there may be a better one.
                self.wrong = self.wrong.saturating_add(1);
                return true;
            }
            self.keys = Some(keys);
            (self.from, self.tries, self.step) = (self.counter + 1, 0, Step::Third);
            return self.send(now, link);
        }
        let Some(keys) = self.keys.as_ref().filter(|keys| head.info & SECURE != 0 && keys.signed(Sign::Sha1, packet)) else { return true };
        let good = link.pairwise(&keys.traffic);
        if good {
            self.step = Step::Done;
        }
        good
    }
    /// Now and then: sends a packet again that had no answer for `second`. False: this handshake failed.
    pub fn poll(&mut self, now: u32, second: u32, link: &mut impl Link) -> bool {
        if matches!(self.step, Step::First | Step::Third) && now.wrapping_sub(self.sent) >= second {
            if self.tries < TRIES {
                return self.send(now, link);
            }
            self.step = Step::Failed;
        }
        self.step != Step::Failed
    }
    /// For Diagnostics: the step, how often its packet went, what came, and what was signed wrong.
    pub fn report(&self) -> u32 {
        self.step as u32 | u32::from(self.tries) << 4 | u32::from(self.received) << 8 | u32::from(self.wrong) << 16
    }
}
impl Drop for AccessPoint {
    fn drop(&mut self) {
        wipe(&mut self.secret);
        wipe(&mut self.group);
    }
}
