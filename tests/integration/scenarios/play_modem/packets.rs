//! What goes between the modem and Radio below the messages: packets and their pieces, the lists
//! of services, single bits, and the lines that the modem leaves when it stops. And where the
//! phone is.
use super::modem::crash::End;
use super::modem::link::{Inbox, LONGEST};
use super::modem::location::Location;
use super::modem::packets::{self, News, Packet, Services, CONTROL, HERE};
use super::modem::signals::Signals;
use super::modem::{Address, Radio};
use super::phone::{framed, load, message, peer, unwords, value, Pipe, GOOD};
use super::queues::{Queues, DATA, MORE_DATA};
use super::smem::Item;
use super::{machine, report};
use std::cell::{Cell, RefCell};

/// Some memory for a queue or for words of single bits.
const MEMORY: usize = 0x4600_0000;

/// The pieces as they are in the queue, and what is put together of them.
struct Pieces {
    pipe: Pipe,
    queues: Queues,
    inbox: Box<Inbox>,
}
impl Pieces {
    fn new() -> Self {
        let pipe = Pipe { places: MEMORY + 8, at: MEMORY + 0x1000, bytes: 0x4000 };
        let item = Item { at: pipe.at, bytes: pipe.bytes };
        Pieces { pipe, queues: Queues { places: [MEMORY, MEMORY + 8], send: item, receive: item, bell: None }, inbox: Box::new(Inbox::NEW) }
    }
    fn add(&mut self, what: u32, room: u32, piece: &[u8], left: usize) -> Option<Vec<u8>> {
        assert!(self.pipe.write(&framed(&[3 << 16 | what, room, piece.len() as u32, left as u32], piece)));
        let m = self.queues.next().unwrap().unwrap();
        let whole = self.inbox.add(&m).map(<[u8]>::to_vec);
        self.queues.taken(&m);
        whole
    }
}
fn bytes(seed: usize, count: usize) -> Vec<u8> {
    (0..count).map(|i| (i * 7 + seed) as u8).collect()
}

#[test]
fn packets_that_come_in_pieces() {
    let mut all = Pieces::new();
    let (single, small, big) = (bytes(1, 32), bytes(2, 1000), bytes(3, LONGEST));
    assert_eq!(all.add(DATA, 1, &single, 0), Some(single.clone()));
    // The longest one in three pieces, and in between another in two.
    assert_eq!(all.add(DATA, 3, &big[..4000], 4192), None);
    assert_eq!(all.add(DATA, 2, &small[..600], 400), None);
    assert_eq!(all.add(MORE_DATA, 3, &big[4000..7000], 1192), None);
    assert!(all.add(MORE_DATA, 2, &small[600..], 0) == Some(small));
    assert!(all.add(MORE_DATA, 3, &big[7000..], 0) == Some(big.clone()));
    assert_eq!(all.inbox.pieces, 3);

    // More of nothing; too long; and one that does not fit to the ones before it.
    assert_eq!(all.add(MORE_DATA, 4, &single, 0), None);
    assert_eq!(all.add(DATA, 5, &big[..8000], 193), None);
    assert_eq!(all.add(MORE_DATA, 5, &big[..193], 0), None);
    assert_eq!((all.add(DATA, 5, &single, 16), all.add(MORE_DATA, 5, &single[..8], 12)), (None, None));
    assert_eq!(all.add(MORE_DATA, 5, &single[..16], 0), None);
    // A first piece makes the ones before it void. The link ends: what is not whole will not be.
    assert_eq!((all.add(DATA, 5, &[9; 16], 16), all.add(DATA, 5, &single[..16], 16)), (None, None));
    assert_eq!(all.add(MORE_DATA, 5, &single[16..], 0), Some(single.clone()));
    assert_eq!(all.add(DATA, 5, &single[..16], 16), None);
    all.inbox.clear();
    assert_eq!(all.add(MORE_DATA, 5, &single[16..], 0), None);
    // Four that are not whole are the most.
    assert!((1..=5).all(|room| all.add(DATA, room, &single[..16], 16).is_none()));
    let ends: Vec<bool> = (1..=5).map(|room| all.add(MORE_DATA, room, &single[16..], 0).is_some()).collect();
    assert_eq!(ends, [true, true, true, true, false]);
}

#[test]
fn both_headers_of_packets() {
    let body = b"twelve bytes";
    let old = |words: [u32; 8]| [&unwords(&words)[..], body].concat();
    let whole = old([1, 1, 3, 0x42, 1, 12, 1, 0x700a]);
    let new = [&unwords(&[3 | 1 << 8 | 1 << 16 | 4 << 24, 12, 3 | 0x42 << 16, 1 | 0x700a << 16, 0])[..], body].concat();
    for all in [&whole, &new] {
        let packet = Packet::read(all).unwrap();
        assert_eq!((packet.kind, packet.from, packet.port, packet.confirm, packet.body), (1, Address { node: 3, port: 0x42 }, 0x700a, true, &body[..]));
        assert!(packet.news().is_none());
        assert!((0..all.len()).all(|bytes| Packet::read(&all[..bytes]).is_none()), "all of it is there or nothing");
    }
    assert!(Packet::read(&old([2, 1, 3, 0x42, 1, 12, 1, 0x700a])).is_none());
    assert!(Packet::read(&old([1, 1, 3, 0x42, 1, u32::MAX, 1, 0x700a])).is_none());
    assert!(Packet::read(&[&unwords(&[3 | 1 << 8 | 2 << 24, 4, 0, 0])[..], &[0; 6]].concat()).is_none());

    // What goes from here comes out the same there.
    let (head, words) = packets::head(1, 0x7004, Address { node: 0, port: 21 }, body.len());
    assert_eq!((head, words), ([1, 1, HERE, 0x7004, 0, 12, 0, 21], 3));
}

#[test]
fn services_that_come_and_go() {
    let news = |kind: u32, from: u32, to: u32, words: [u32; 5]| {
        let all = [&unwords(&[1, kind, 0, from, 0, 20, 1, to])[..], &packets::list(words)].concat();
        Packet::read(&all).unwrap().news().map(|news| match news {
            News::Service { service, instance, at } => (service, instance, at.node, at.port),
            News::Gone { service, at } => (service, 0, at.node, at.port),
            News::Lookup { service } => (service, 0, 0, 0),
        })
    };
    assert_eq!(news(4, CONTROL, CONTROL, [4, 0x31, 0x20, 3, 0x42]), Some((0x31, 0x20, 3, 0x42)));
    assert_eq!(news(5, 0xfffe, 0xffff, [5, 0x31, 0x20, 3, 0x42]), Some((0x31, 0, 3, 0x42)));
    assert_eq!(news(10, CONTROL, CONTROL, [10, 0x31, 0, 0, 0]), Some((0x31, 0, 0, 0)));
    // From a program, for a program, of another kind than the packet, or of nothing.
    let wrong = [(4, 20, CONTROL, 4), (4, CONTROL, 0x7001, 4), (4, CONTROL, CONTROL, 5), (2, CONTROL, CONTROL, 2)];
    assert!(wrong.iter().all(|(kind, from, to, first)| news(*kind, *from, *to, [*first, 0x31, 0, 3, 0x42]).is_none()));

    let mut all = Services::NONE;
    let at = |port: u32| Address { node: 0, port };
    [(0x1a, 0x41), (0x31, 0x42), (0x30, 0x43)].into_iter().for_each(|(service, port)| all.add(service, at(port)));
    all.remove(0x30, at(0x44));
    assert_eq!([0x1a, 0x31, 0x30].map(|service| all.find(service).map(|at| at.port)), [Some(0x41), Some(0x42), Some(0x43)]);
    all.remove(0x30, at(0x43));
    assert_eq!((all.find(0x30), all.find(0x31), all.gone), (None, Some(at(0x42)), 2));
    // The modem has about 40. The last of them count too.
    (0..36).for_each(|i| all.add(0x1000 + i, at(0x100 + i)));
    [(0x10, 0x130), (0x45, 0x131)].into_iter().for_each(|(service, port)| all.add(service, at(port)));
    assert_eq!((all.find(0x10), all.find(0x45), all.find(0x31)), (Some(at(0x130)), Some(at(0x131)), Some(at(0x42))));
    // One that is told of twice is one. Far too many do no harm.
    all.add(0x31, at(0x42));
    all.remove(0x31, at(0x42));
    assert_eq!(all.find(0x31), None);
    (0..100).for_each(|i| all.add(0x2000 + i, at(i)));
    assert_eq!(all.find(0x10), Some(at(0x130)));
    assert_eq!((all.seen, all.numbers), (3 + 38 + 1 + 100, 1 << 0x1a | 1 << 0x31 | 1 << 0x30 | 1 << 0x10));
    assert_eq!(all.large, [0x1000, 0x1001, 0x1002, 0x1003, 0x1004, 0x1005]);
    all.clear();
    assert_eq!(all.find(0x10), None);
    all.wanted(0x31);
    all.wanted(0x4d);
    (0..300).for_each(|_| all.drop(0x7abc));
    assert_eq!((all.lookups(), all.dropped()), (0x2_004d, 0xff_7abc));
}

#[test]
fn bits_for_the_modem_and_from_it() {
    let bell = || machine::rings(14);
    let [ours, theirs] = [MEMORY, MEMORY + 0x1000].map(|at| Item { at, bytes: 340 });
    let word = |item: Item, i: usize| machine::get(item.at + 4 * i);
    let mut signals = Signals::NEW;
    signals.begin(ours);
    assert_eq!(([0, 1, 2, 3].map(|i| word(ours, i)), bell()), ([0x504d_5324, 1, 1 << 16, 2 << 16 | 16], 1));
    assert_eq!(&machine::load(ours.at + 20, 40), b"master-kernel\0\0\0\0\0\0\0ipa\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
    signals.data_clock(true);
    assert_eq!((word(ours, 14), bell()), (3, 2));

    // Nothing is there yet. Then the modem runs, and wants to know whether the data path does.
    assert!(!signals.look(theirs));
    assert_eq!(report::page().modem_sampled.get(), 0);
    let set = |i: usize, value: u32| machine::put(theirs.at + 4 * i, value);
    [(1, 1), (2, 1 << 16), (3, 2 << 16 | 16), (9, 6), (14, 1), (0, 0x504d_5324)].into_iter().for_each(|(i, value)| set(i, value));
    machine::store(theirs.at + 20, b"slave-kernel");
    machine::store(theirs.at + 40, b"ipa");
    assert!(!signals.look(theirs));
    let page = report::page();
    assert_eq!((page.modem_sampled.get(), page.modem_state.get(), signals.theirs, bell()), (1, 6, 1, 3));
    // It hears of it once for each change.
    assert!(!signals.look(theirs) && bell() == 3);
    set(14, 0);
    assert!(!signals.look(theirs) && bell() == 4 && signals.theirs == 0 && word(ours, 14) == 3);
    signals.data_clock(false);
    assert_eq!((word(ours, 14), bell()), (1, 5));
    // It stopped. More words than there is room for are not looked at.
    set(9, 7);
    assert!(signals.look(theirs) && page.modem_changes.get() == 1);
    set(3, 17 << 16 | 16);
    assert!(!signals.look(theirs));
}

/// The line that is there from the start says nothing. The first real one stays.
#[test]
fn the_modems_last_line() {
    load();
    let page = report::page();
    let mut end = End::NONE;
    end.begin();
    end.look();
    assert_eq!(end.line.get(), b"SFR Init: wdog or kernel error suspected.");
    peer::last_words("ERR_FATAL rf_ctl.c:412\nNV missing", "");
    end.look();
    let line = || super::phone::text(&page.crash.smem421);
    assert_eq!((end.line.get(), &line()[..]), (&b"ERR_FATAL rf_ctl.c:412.NV missing"[..], "ERR_FATAL rf_ctl.c:412.NV missing"));
    peer::last_words("SFR Init: wdog or kernel error suspected.", "");
    end.look();
    assert_eq!(line(), "ERR_FATAL rf_ctl.c:412.NV missing");
    report::note("later", 77);
    assert_eq!(super::phone::last().0, "CRASH: ERR_FATAL rf_ctl.c:412.NV missing");
}

/// What Radio's parts ask for, as one test wants it.
#[derive(Default)]
struct Around {
    sent: RefCell<Vec<Vec<u8>>>,
    /// The link has no room.
    full: Cell<bool>,
}
impl Radio for Around {
    fn note(&self, _: &str, _: u64) {}
    fn send(&self, from: u32, to: Address, message: &[u8]) -> bool {
        assert_eq!((from, to), (0x7003, MODEM));
        if !self.full.get() {
            self.sent.borrow_mut().push(message.to_vec());
        }
        !self.full.get()
    }
    fn service(&self, _: u32) -> Option<Address> {
        None
    }
    fn data_clock(&self, _: bool) {}
    fn data_signal(&self) -> u32 {
        0
    }
    fn data_power(&self) -> u32 {
        0
    }
    fn may_send(&self, _: usize) -> bool {
        true
    }
    fn take(&self, _: u8, _: &[u8]) -> bool {
        true
    }
}
const MODEM: Address = Address { node: 0, port: 7 };

/// Where the phone is, for one app at a time, and only as long as it asks. A second is 100 ticks.
#[test]
fn where_the_phone_is() {
    let (mut location, around) = (Location::NEW, Around::default());
    assert_eq!(location.query(41, 1, 100), None, "the modem has no such service");
    location.service(Some(MODEM));
    assert!(location.is_at(MODEM) && location.query(41, 1, 100) == Some(None));
    let said = || around.sent.take().into_iter().map(|m| (m[3], value(&m, 1).unwrap().to_vec(), m)).collect::<Vec<_>>();
    let one = || {
        let all = said();
        assert_eq!(all.len(), 1);
        (all[0].0, all[0].1.clone())
    };
    let good = |transaction: u16, id: u16| message(2, transaction, id, &[GOOD]);
    // It is to tell what it finds, and then looks. There is no second question before an answer.
    location.poll(2, 100, &around);
    assert_eq!(one(), (0x21, vec![1, 0, 0, 0, 0, 0, 0, 0]));
    location.poll(3, 100, &around);
    location.hear(MODEM, &good(9, 0x21), 3);
    location.poll(3, 100, &around);
    assert!(said().is_empty());
    location.hear(MODEM, &good(1, 0x21), 3);
    location.poll(4, 100, &around);
    let start = said().remove(0);
    assert_eq!((start.0, &start.1[..], value(&start.2, 0x10), value(&start.2, 0x13)), (0x22, &[1][..], Some(&[1, 0, 0, 0][..]), Some(&1000u32.to_le_bytes()[..])));

    // 50 and 8 degrees.
    let [north, east] = [50f64, 8.].map(f64::to_le_bytes);
    let place = |session: u8, more: &[(u8, &[u8])]| {
        message(4, 0, 0x24, &[&[(1, &[0; 4][..]), (2, &[session]), (0x10, &north), (0x11, &east)], more].concat())
    };
    let fix = place(1, &[]);
    let found = Some(Some([north, east].concat().try_into().unwrap()));
    // Cut off, from somebody else, of another search, from the network alone, beyond a pole.
    location.hear(MODEM, &fix[..fix.len() - 1], 5);
    location.hear(Address { node: 0, port: 8 }, &fix, 5);
    location.hear(MODEM, &place(2, &[]), 5);
    location.hear(MODEM, &place(1, &[(0x23, &[4, 0, 0, 0])]), 5);
    for wrong in [90.1, -90.1, f64::NAN, f64::INFINITY] {
        location.hear(MODEM, &message(4, 0, 0x24, &[(1, &[0; 4]), (2, &[1]), (0x10, &wrong.to_le_bytes()), (0x11, &east)]), 5);
    }
    assert_eq!(location.query(41, 5, 100), Some(None));
    location.hear(MODEM, &fix, 5);
    assert_eq!(location.query(41, 6, 100), found);

    // Another app does not see it, and the modem has to begin anew for it.
    assert_eq!(location.query(42, 7, 100), Some(None));
    location.hear(MODEM, &fix, 8);
    assert_eq!(location.query(42, 9, 100), Some(None));
    location.poll(105, 100, &around);
    assert_eq!(one(), (0x23, vec![1]));
    // The link was full, so it is asked once more. The same question has the same number.
    location.hear(MODEM, &good(2, 0x22), 106);
    location.hear(MODEM, &good(3, 0x23), 106);
    around.full.set(true);
    location.poll(107, 100, &around);
    around.full.set(false);
    location.poll(107, 100, &around);
    assert_eq!(one(), (0x22, vec![2]));
    location.hear(MODEM, &place(2, &[]), 108);
    assert_eq!(location.query(42, 109, 100), found);
    // Five seconds later the app does not ask any more, or the place is old.
    location.poll(610, 100, &around);
    assert_eq!(one(), (0x23, vec![2]));
    location.hear(MODEM, &good(5, 0x23), 611);
    location.poll(700, 100, &around);
    assert!(said().is_empty());
    assert_eq!(location.query(42, 701, 100), Some(None));
}
