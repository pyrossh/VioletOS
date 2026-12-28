//! Joining a network, one step after the other: the radio goes to the access point's channel, the
//! phone asks twice (802.11's authentication and association), and the program hears what was
//! agreed. The keys come after that (keys.rs).
use super::super::machine::{barrier, frequency, ticks};
use super::super::report::note;
use super::super::scan::passive_scan::AccessPoint;
use super::super::shared::store;
use super::super::station::{request, response, REQUEST_MAX};
use super::super::text::Text;
use super::rings::{self, Rings, To};
use super::{commands, Address};

/// The frames that ask, 256 bytes for each.
const ASKING: usize = 0x1b_0000;

/// How far it is. After each command and each question it waits.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
#[repr(u8)]
pub enum Stage {
    Free,
    Tune,
    Tunes,
    Meet,
    Ask,
    Asked,
    Join,
    Joining,
    Agree,
    Up,
    Joined,
    Lost,
}
#[derive(Clone, Copy)]
pub struct Network {
    pub ap: AccessPoint,
    pub mhz: u32,
}
/// What the program has of the network, and has to give back in this order.
#[derive(Default)]
struct Given {
    up: bool,
    peer: bool,
    tuned: bool,
}
pub struct Station {
    pub stage: Stage,
    pub network: Option<Network>,
    due: u64,
    tries: u32,
    /// How many frames asked.
    frames: u32,
    /// What the access point said: the phone's number there, and what it can do.
    number: u32,
    abilities: u32,
    /// What the phone said that it wants of the keys. The exchange repeats it.
    pub wish: Text<32>,
    given: Given,
    /// The program was told to stop, and until when it should say that it did.
    stopping: Option<u64>,
    stopped: bool,
    /// It did not in time, and USB knows.
    late: bool,
    leaving: bool,
}
impl Station {
    pub const NEW: Self = Station {
        stage: Stage::Free,
        network: None,
        due: 0,
        tries: 0,
        frames: 0,
        number: 0,
        abilities: 0,
        wish: Text::EMPTY,
        given: Given { up: false, peer: false, tuned: false },
        stopping: None,
        stopped: false,
        late: false,
        leaving: false,
    };
    pub fn joined(&self) -> bool {
        self.stage == Stage::Joined
    }
    /// The access point, once one was chosen.
    pub fn at(&self) -> Address {
        self.network.as_ref().map_or([0; 6], |network| network.ap.bssid)
    }
    pub fn open(&self) -> bool {
        self.network.as_ref().is_some_and(|network| network.ap.open)
    }

    pub fn poll(&mut self, own: Address, rings: &mut Rings) {
        let Some(network) = &self.network else { return };
        let (at, now) = (network.ap.bssid, ticks());
        if matches!(self.stage, Stage::Tunes | Stage::Asked | Stage::Joining) {
            if now < self.due {
                return;
            }
            if self.stage == Stage::Tunes || self.tries >= 3 {
                note("wlan join: timed out at stage ", self.stage as u64);
                self.stage = Stage::Lost;
                return;
            }
            self.stage = if self.stage == Stage::Asked { Stage::Ask } else { Stage::Join };
        }
        let (command, next) = match self.stage {
            Stage::Ask | Stage::Join => {
                if self.ask(own, rings) {
                    self.stage = if self.stage == Stage::Ask { Stage::Asked } else { Stage::Joining };
                    self.due = now + frequency() / 2;
                    self.tries += 1;
                }
                return;
            }
            Stage::Tune => (commands::tune(network.mhz), Stage::Tunes),
            Stage::Meet => (commands::peer(at), Stage::Ask),
            Stage::Agree => {
                let (ap, mhz) = (&network.ap, network.mhz);
                let rates = &ap.rates[..ap.rate_count.min(16)];
                let terms = commands::Terms { number: self.number, abilities: self.abilities, open: ap.open, mhz, rates };
                (commands::agreed(at, &terms), Stage::Up)
            }
            Stage::Up => (commands::up(at, self.number), Stage::Joined),
            _ => return,
        };
        if !rings.send(To::Commands, command.get()) {
            return;
        }
        match self.stage {
            Stage::Tune => (self.due, self.given.tuned) = (now + 2 * frequency(), true),
            Stage::Meet => self.given.peer = true,
            Stage::Up => self.given.up = true,
            _ => {}
        }
        self.stage = next;
        if self.joined() {
            note("wlan join: associated, waiting for EAPOL ", 1);
        }
    }
    /// Send one of the two questions.
    fn ask(&mut self, own: Address, rings: &mut Rings) -> bool {
        let Some(network) = &self.network else { return false };
        // Without the lanes for urgent packets: the program was not told of any.
        let ap = AccessPoint { wmm: false, ..network.ap };
        let join = self.stage == Stage::Join;
        let mut frame = [0; REQUEST_MAX];
        let bytes = request(&ap, own, join, &mut frame);
        if bytes == 0 || self.frames >= 12 {
            return false;
        }
        if join && self.wish.get().is_empty() {
            self.wish = wish(&frame[..bytes]);
        }
        let number = self.frames + 1;
        let at = ASKING + 256 * number as usize;
        store(&frame, rings::bytes(at, REQUEST_MAX));
        barrier();
        let sent = rings.send(To::Commands, commands::frame(number, rings::seen(at), &frame[..bytes]).get());
        self.frames += sent as u32;
        sent
    }
    /// The radio is on the channel, or the program could not do it.
    pub fn tuned(&mut self, result: u32) {
        if self.stage == Stage::Tunes {
            self.given.tuned &= result == 0;
            self.stage = if result == 0 { Stage::Meet } else { Stage::Lost };
        }
    }
    /// What the access point answers. False if it refuses the phone.
    pub fn answered(&mut self, frame: &[u8], own: Address) -> bool {
        let Some(network) = &self.network else { return true };
        let join = match self.stage {
            Stage::Asked => false,
            Stage::Joining => true,
            _ => return true,
        };
        let Some(answer) = response(frame, &network.ap, own, join) else { return true };
        note(if join { "wlan join: association accepted " } else { "wlan join: authentication accepted " }, answer.is_ok() as u64);
        match answer {
            Err(_) => {
                self.stage = Stage::Lost;
                return !join;
            }
            Ok(number) if join => {
                self.number = number as u32;
                self.abilities = u16::from_le_bytes([frame[24], frame[25]]) as u32;
                self.stage = Stage::Agree;
            }
            Ok(_) => (self.tries, self.stage) = (0, Stage::Join),
        }
        true
    }

    /// The phone leaves the network. True if that is new.
    pub fn leave(&mut self) -> bool {
        self.stage = Stage::Lost;
        !core::mem::replace(&mut self.leaving, true)
    }
    /// The program gives back what it has of the network. True once it did: before that, it may
    /// still read the frames that go. `late` hears if it takes too long.
    pub fn give_back(&mut self, rings: &mut Rings, late: impl FnOnce()) -> bool {
        let at = self.at();
        let given = &mut self.given;
        for (has, command) in [(&mut given.up, commands::down()), (&mut given.peer, commands::forget(at))] {
            if *has && !rings.send(To::Commands, command.get()) {
                return false;
            }
            *has = false;
        }
        if !given.tuned || self.stopped {
            return true;
        }
        // Its answer does not say to which question. There is only ever one.
        let due = match self.stopping {
            Some(due) => due,
            None if rings.send(To::Commands, commands::stop().get()) => *self.stopping.insert(ticks() + frequency()),
            None => return false,
        };
        if !self.late && ticks() >= due {
            self.late = true;
            late();
        }
        false
    }
    pub fn stopped(&mut self) {
        self.stopped |= self.stopping.is_some();
    }
    pub fn was_tuned(&self) -> bool {
        self.given.tuned
    }
    pub fn free(&mut self) {
        *self = Self::NEW;
    }
}

/// The part of the question about keys, as it was sent.
fn wish(frame: &[u8]) -> Text<32> {
    let mut rest = frame.get(28..).unwrap_or(&[]);
    while let Some(part) = rest.get(1).and_then(|bytes| rest.get(..*bytes as usize + 2)) {
        if part[0] == 48 && part.len() <= 32 {
            return Text::of(part);
        }
        rest = &rest[part.len()..];
    }
    Text::EMPTY
}
