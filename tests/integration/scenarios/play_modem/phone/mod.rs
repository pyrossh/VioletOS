//! A Moto G Play around Radio's driver: the processors that it speaks to, each as simple as it can
//! be and still answer as the real one. Each test has its own.
use super::machine::{self, get, pass, put, store, PAGE};
use super::{driver::Driver, driver::Room, handoff, handoff::Handoff, qmi, queues, shared, smem};
use std::cell::{Cell, RefCell};

pub mod chip;
pub mod network;
pub mod path;
pub mod peer;
pub mod power;

thread_local! {
    pub static POWER: RefCell<power::Power> = RefCell::default();
    pub static MODEM: RefCell<peer::Modem> = RefCell::default();
    pub static CHIP: RefCell<chip::Chip> = RefCell::default();
    pub static PATH: RefCell<path::Path> = RefCell::default();
    static DRIVER: Cell<Option<&'static Driver>> = const { Cell::new(None) };
}

/// The driver of this test's phone. Its parts are as large as on the phone, so they are made
/// where they stay.
pub fn driver() -> &'static Driver {
    DRIVER.get().unwrap_or_else(|| {
        let room = unsafe { Box::leak(Box::<Room>::new_zeroed().assume_init()) };
        let driver = &*Box::leak(Box::new(Driver::new(room)));
        DRIVER.set(Some(driver));
        driver
    })
}
pub fn page() -> &'static Handoff {
    unsafe { machine::page(PAGE) }
}

/// A millisecond passes, and everybody does what there is to do.
pub fn act() {
    pass(1);
    POWER.with_borrow_mut(|power| {
        power.act();
        PATH.with_borrow_mut(|path| path.clock = power.data_path());
    });
    MODEM.with_borrow_mut(|modem| modem.act());
    if MODEM.with_borrow(|modem| modem.wifi && !modem.dead) {
        CHIP.with_borrow_mut(|chip| chip.act());
    }
    PATH.with_borrow_mut(|path| path.act());
}
/// Radio's loop goes round once.
pub fn turn() {
    act();
    driver().poll();
    driver().poll_mobile();
}
pub fn turns(count: u32) {
    (0..count).for_each(|_| turn());
}
/// Until something is so. It has 20 seconds.
#[track_caller]
pub fn until(what: &str, mut so: impl FnMut() -> bool) {
    for _ in 0..20_000 {
        if so() {
            return;
        }
        turn();
    }
    panic!("not in time: {what}; the last note was {:?}", last());
}
/// The last thing that Radio noted, as USB shows it.
pub fn last() -> (String, u64) {
    (text(&page().last_event), page().detail.get())
}
pub fn text(bytes: &[shared::Shared<u8>]) -> String {
    bytes.iter().map(|c| c.get()).take_while(|c| *c != 0).map(char::from).collect()
}

/// The files of a phone, as the loader leaves them: how long each is.
pub const FACTORY: usize = 1000;
pub const PROGRAM: usize = 20_000;
pub const BOARD: usize = 14_000;
pub const COUNTRY: usize = 9000;
pub const FIRMWARE: usize = 0xc700_0000;
pub const EFS: usize = 0xc6a0_0000;
pub fn pattern(seed: usize, bytes: usize) -> Vec<u8> {
    (0..bytes).map(|i| (i.wrapping_mul(31) >> 3) as u8 ^ (i as u8).wrapping_add(seed as u8)).collect()
}
/// What the loader leaves. The modem and the others do not run yet.
pub fn load() {
    let page = page();
    let mut at = 0;
    for (i, (blob, bytes)) in page.blobs.iter().zip([FACTORY, PROGRAM, BOARD, COUNTRY]).enumerate() {
        blob[0].set(at as u32);
        blob[1].set(bytes as u32);
        store(FIRMWARE + at, &pattern(i, bytes));
        at += bytes.next_multiple_of(4096);
    }
    for (i, bytes) in [0x28_0000, 0x28_0000, 0x2_0000].into_iter().enumerate() {
        page.efs_bytes[i].set(bytes);
        store(EFS + i * 0x28_0000, &pattern(10 + i, 4096));
    }
    page.seed.iter().zip(1..).for_each(|(to, byte)| to.set(byte));
    page.ready.set(handoff::READY);
    peer::prepare();
    power::prepare();
}
/// The driver runs, and the modem has told of its services.
pub fn start() -> &'static Driver {
    load();
    assert!(driver().prepare() && driver().start(), "{:?}", last());
    until("the modem's services", || MODEM.with_borrow(|modem| modem.told_all()));
    driver()
}
/// And Wi-Fi's program does.
pub fn start_wifi() -> &'static Driver {
    start();
    until("Wi-Fi", || CHIP.with_borrow(|chip| chip.filled));
    driver()
}

/// The far end of a queue: how far it is read and written, and where it is.
#[derive(Clone, Copy, Default)]
pub struct Pipe {
    pub places: usize,
    pub at: usize,
    pub bytes: u32,
}
impl Pipe {
    /// The next message: all its words.
    pub fn read(&self) -> Option<Vec<u32>> {
        let (read, written) = (get(self.places), get(self.places + 4));
        if read == written {
            return None;
        }
        let word = |i: u32| get(self.at + ((read + 4 * i) % self.bytes) as usize);
        let bytes = 8 + match word(0) & 0xffff {
            queues::OPEN => word(1).next_multiple_of(8),
            queues::OFFERS => 8 * word(1),
            queues::DATA | queues::MORE_DATA => 8 + word(2).next_multiple_of(8),
            _ => 0,
        };
        let words = (0..bytes / 4).map(word).collect();
        put(self.places, (read + bytes) % self.bytes);
        Some(words)
    }
    /// False if there is no room for it.
    pub fn write(&self, words: &[u32]) -> bool {
        let (read, written) = (get(self.places), get(self.places + 4));
        let free = if written < read { read - written } else { self.bytes - written + read };
        if free as usize <= 4 * words.len() {
            return false;
        }
        for (i, word) in (0..).zip(words) {
            put(self.at + ((written + 4 * i) % self.bytes) as usize, *word);
        }
        put(self.places + 4, (written + 4 * words.len() as u32) % self.bytes);
        true
    }
}
/// A queue's message with a name or a packet in it: so many words of its own, and then bytes.
pub fn framed(head: &[u32], bytes: &[u8]) -> Vec<u32> {
    let mut bytes = bytes.to_vec();
    bytes.resize(bytes.len().next_multiple_of(8), 0);
    head.iter().copied().chain(words(&bytes)).collect()
}
pub fn words(bytes: &[u8]) -> Vec<u32> {
    bytes.chunks(4).map(|b| b.iter().rev().fold(0, |word, b| word << 8 | *b as u32)).collect()
}
pub fn unwords(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// A QMI message.
pub fn message(kind: u8, transaction: u16, id: u16, values: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = vec![0; 8192];
    let start = qmi::Writer::new(&mut out, kind, transaction, id);
    let bytes = values.iter().fold(start, |m, (number, value)| m.value(*number, value)).finish().unwrap();
    out.truncate(bytes);
    out
}
pub const GOOD: (u8, &[u8]) = (2, &[0; 4]);
/// A value of a message.
pub fn value(m: &[u8], number: u8) -> Option<&[u8]> {
    let mut values = qmi::Message::exactly(m).expect("a whole message").values;
    values.find(|value| value.0 == number).map(|value| value.1)
}
