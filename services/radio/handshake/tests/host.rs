//! Agreeing on keys, both sides against each other. test_handshake.py has the packets themselves.
#![allow(dead_code)]
#[path = "../mod.rs"]
mod handshake;
use handshake::access_point::{AccessPoint, Step, RSN};
use handshake::{Begin, Heard, Link, Station, Way};
use handshake::authenticator::Authenticator;

const OWN: [u8; 6] = [2, 0, 0, 0, 0, 1];
const HOST: [u8; 6] = [2, 0, 0, 0, 0, 2];
const SECRET: [u8; 32] = [0x5e; 32];

#[derive(Default)]
struct Driver {
    sent: Vec<Vec<u8>>,
    drawn: u8,
    pairwise: Vec<[u8; 16]>,
    group: Vec<(u8, [u8; 16])>,
    integrity: Vec<(u8, [u8; 16])>,
    /// It does nothing of what it is asked.
    broken: bool,
}
impl Link for Driver {
    fn random(&mut self, out: &mut [u8]) -> bool {
        self.drawn += 1;
        out.fill(self.drawn);
        !self.broken
    }
    fn send(&mut self, packet: &[u8]) -> bool {
        self.sent.push(packet.to_vec());
        !self.broken
    }
    fn pairwise(&mut self, key: &[u8; 16]) -> bool {
        self.pairwise.push(*key);
        !self.broken
    }
    fn group(&mut self, number: u8, key: &[u8; 16], _: &[u8; 6]) -> bool {
        self.group.push((number, *key));
        !self.broken
    }
    fn integrity(&mut self, number: u8, key: &[u8; 16], _: &[u8; 6]) -> bool {
        self.integrity.push((number, *key));
        !self.broken
    }
}

fn station(way: Way, secret: &[u8; 32], protects: bool) -> Station {
    Station::new(&Begin { way, own: &OWN, access_point: &HOST, secret, theirs: &RSN, their_more: &[], ours: &RSN, our_more: &[], protects }).unwrap()
}
const WAYS: [Way; 5] = [Way::Password, Way::PasswordSha256, Way::Sae, Way::Enterprise, Way::EnterpriseSha256];

/// A station with keys, its access point and its driver.
fn joined(way: Way) -> (Station, Authenticator, Driver) {
    let (mut phone, mut host, mut driver) = (station(way, &SECRET, true), Authenticator::new(way, HOST, OWN, SECRET, &RSN, &[], true), Driver::default());
    assert_eq!(phone.hear(&mut host.first(), &mut driver), Heard::Nothing);
    let mut third = host.hear(&driver.sent.pop().unwrap()).unwrap();
    assert_eq!(phone.hear(&mut third, &mut driver), Heard::Done);
    assert!(host.hear(&driver.sent.pop().unwrap()).is_none() && host.done);
    (phone, host, driver)
}

#[test]
fn every_way_ends_with_the_same_keys() {
    for way in WAYS {
        let (mut phone, mut host, mut driver) = joined(way);
        assert_eq!(host.elements, RSN);
        assert_eq!(driver.pairwise, [host.traffic().unwrap()]);
        assert_eq!((&driver.group[..], &driver.integrity[..]), (&[host.group][..], &[host.integrity.unwrap()][..]));
        // The third packet again, as if the answer had been lost: an answer, and no key is installed twice.
        assert_eq!(phone.hear(&mut host.third(), &mut driver), Heard::Done);
        host.hear(&driver.sent.pop().unwrap());
        assert_eq!((driver.pairwise.len(), driver.group.len(), driver.integrity.len()), (1, 1, 1));
        // New keys for everybody.
        (host.group, host.integrity) = ((2, [9; 16]), Some((5, [8; 16])));
        assert_eq!(phone.hear(&mut host.new_group(), &mut driver), Heard::Done);
        assert_eq!((driver.pairwise.len(), driver.group[1], driver.integrity[1]), (1, (2, [9; 16]), (5, [8; 16])));
        host.hear(&driver.sent.pop().unwrap());
        // And a whole new handshake on the link: other numbers, so another key.
        host.nonce = [0x77; 32];
        assert_eq!(phone.hear(&mut host.first(), &mut driver), Heard::Nothing);
        let mut third = host.hear(&driver.sent.pop().unwrap()).unwrap();
        assert_eq!(phone.hear(&mut third, &mut driver), Heard::Done);
        assert_eq!((driver.pairwise.len(), driver.pairwise[1]), (2, host.traffic().unwrap()));
        assert_ne!(driver.pairwise[0], driver.pairwise[1]);
        assert_eq!(driver.group.len(), 2, "the group's key is the same");
    }
}

#[test]
fn a_driver_that_fails_ends_the_link_for_good() {
    let (mut phone, mut host, mut driver) = joined(Way::Password);
    (host.group, driver.broken) = ((2, [9; 16]), true);
    assert_eq!(phone.hear(&mut host.new_group(), &mut driver), Heard::GaveUp);
    driver.broken = false;
    assert_eq!(phone.hear(&mut host.new_group(), &mut driver), Heard::GaveUp);
}

/// Anybody can send the first packet, so it ends nothing, not even where the driver has no numbers or no room
/// for the answer. The access point asks again.
#[test]
fn a_first_packet_without_an_answer_ends_nothing() {
    let (mut phone, mut host, mut driver) = joined(Way::Password);
    driver.broken = true;
    host.nonce = [0x66; 32];
    assert_eq!(phone.hear(&mut host.first(), &mut driver), Heard::Nothing);
    assert_eq!((driver.sent.len(), driver.drawn), (0, 2), "no answer without a number");
    driver.broken = false;
    assert_eq!(phone.hear(&mut host.first(), &mut driver), Heard::Nothing);
    let mut third = host.hear(&driver.sent.pop().unwrap()).unwrap();
    // Somebody else's, whose answer found no room: the one that went still counts.
    driver.broken = true;
    host.nonce = [0x99; 32];
    assert_eq!(phone.hear(&mut host.first(), &mut driver), Heard::Nothing);
    driver.broken = false;
    assert_eq!(phone.hear(&mut third, &mut driver), Heard::Done);
    assert_eq!(driver.pairwise.len(), 2);
}

/// Its own third packet is signed right too, and is no answer.
#[test]
fn an_access_point_does_not_answer_itself() {
    let (mut phone, mut host) = (station(Way::Password, &SECRET, false), AccessPoint::IDLE);
    let (mut ours, mut theirs) = (Driver::default(), Driver { drawn: 100, ..Driver::default() });
    host.start(&HOST, &OWN, &SECRET, 0, &mut theirs);
    phone.hear(&mut theirs.sent.pop().unwrap(), &mut ours);
    host.hear(&mut ours.sent.pop().unwrap(), 1, &mut theirs);
    let third = theirs.sent.pop().unwrap();
    assert!(host.hear(&mut third.clone(), 2, &mut theirs) && host.step == Step::Third && theirs.pairwise.is_empty());
    phone.hear(&mut third.clone(), &mut ours);
    assert!(host.hear(&mut ours.sent.pop().unwrap(), 3, &mut theirs) && host.step == Step::Done);
}

/// Every bit of every packet turned, every length: no panic, and never a key from a packet that was changed.
#[test]
fn a_changed_packet_gives_no_key() {
    for way in [Way::Password, Way::Sae] {
        let begin = || {
            let mut host = Authenticator::new(way, HOST, OWN, SECRET, &RSN, &[], true);
            let (mut phone, mut driver) = (station(way, &SECRET, true), Driver::default());
            phone.hear(&mut host.first(), &mut driver);
            let third = host.hear(&driver.sent.pop().unwrap()).unwrap();
            (phone, driver, third)
        };
        let (_, _, third) = begin();
        let size = third.len();
        let bits = (0..8 * size).map(|bit| {
            let mut packet = third.clone();
            packet[bit / 8] ^= 1 << (bit % 8);
            packet
        });
        for mut packet in bits.chain((0..size).map(|size| third[..size].to_vec())) {
            let (mut phone, mut driver, mut good) = begin();
            assert_ne!(phone.hear(&mut packet, &mut driver), Heard::Done);
            assert!(driver.pairwise.is_empty() && driver.group.is_empty() && driver.integrity.is_empty() && driver.sent.is_empty());
            // It did not end the link: what anybody can send must not.
            assert_eq!(phone.hear(&mut good, &mut driver), Heard::Done);
        }
    }
}

/// Packets that are signed right and wrong all the same: an access point that lies.
#[test]
fn what_a_signed_packet_says_counts() {
    let odd = |change: fn(&mut Authenticator)| {
        let mut host = Authenticator::new(Way::Password, HOST, OWN, SECRET, &RSN, &[], true);
        let (mut phone, mut driver) = (station(Way::Password, &SECRET, true), Driver::default());
        phone.hear(&mut host.first(), &mut driver);
        host.hear(&driver.sent.pop().unwrap());
        change(&mut host);
        let heard = phone.hear(&mut host.third(), &mut driver);
        assert_eq!(heard == Heard::GaveUp, driver.pairwise.is_empty(), "no key if it ends");
        assert_eq!(heard == Heard::GaveUp, driver.sent.is_empty(), "and no answer");
        (heard, phone.disable(), driver.integrity.len())
    };
    let gone = (Heard::GaveUp, 0, 0);
    assert_eq!(odd(|_| ()), (Heard::Done, 0, 1));
    // Not what the beacon said.
    assert_eq!(odd(|host| host.rsn[13] = 2), gone);
    assert_eq!(odd(|host| host.rsn.clear()), gone);
    assert_eq!(odd(|host| host.more = vec![244, 1, 0x20]), gone);
    // Another number than in the first packet; elements longer than the data.
    assert_eq!(odd(|host| host.nonce[0] ^= 1), gone);
    assert_eq!(odd(|host| host.extra = vec![7, 200, 0]), gone);
    // A second pairwise key, which nobody asked for.
    assert_eq!(odd(|host| host.extra = vec![0xdd, 6, 0, 0x0f, 0xac, 10, 1, 0]), gone);
    assert_eq!(odd(|host| host.extra = vec![0xdd, 5, 0x50, 0x6f, 0x9a, 0x20, 1]), (Heard::Done, 1, 1));
    // A group's key of another size.
    assert_eq!(odd(|host| host.extra = vec![0xdd, 11, 0, 0x0f, 0xac, 1, 1, 0, 1, 2, 3, 4, 5]), gone);
}

#[test]
fn both_of_the_phones_sides_understand_each_other() {
    let (mut phone, mut host) = (station(Way::Password, &SECRET, false), AccessPoint::IDLE);
    let (mut ours, mut theirs) = (Driver::default(), Driver { drawn: 100, ..Driver::default() });
    assert!(host.poll(0, 10, &mut theirs) && host.hear(&mut [0; 200], 0, &mut theirs) && theirs.sent.is_empty());
    assert!(host.start(&HOST, &OWN, &SECRET, 0, &mut theirs));
    // The first packet is lost, and so are an answer and the last packet.
    assert!(host.poll(9, 10, &mut theirs) && theirs.sent.len() == 1);
    assert!(host.poll(10, 10, &mut theirs) && theirs.sent.len() == 2);
    let mut lose = 2;
    while host.step != Step::Done {
        let mut packet = theirs.sent.pop().unwrap();
        assert!(matches!(phone.hear(&mut packet, &mut ours), Heard::Nothing | Heard::Done));
        let mut answer = ours.sent.pop().unwrap();
        if (host.step, lose) == (Step::First, 2) || (host.step, lose) == (Step::Third, 1) {
            lose -= 1;
            theirs.sent.clear();
            assert!(host.poll(30 - 10 * lose, 10, &mut theirs));
            continue;
        }
        assert!(host.hear(&mut answer, 20, &mut theirs));
    }
    assert_eq!((ours.pairwise.len(), ours.group.len()), (1, 1));
    assert_eq!(ours.pairwise, theirs.pairwise);
    assert!(theirs.group.is_empty(), "the driver has the group's key from elsewhere, or none");
    assert!(host.poll(1000, 10, &mut theirs) && host.step == Step::Done);
}

#[test]
fn another_password_and_silence_fail() {
    let (mut phone, mut host) = (station(Way::Password, &[1; 32], false), AccessPoint::IDLE);
    let (mut ours, mut theirs) = (Driver::default(), Driver::default());
    host.start(&HOST, &OWN, &SECRET, 0, &mut theirs);
    for now in 1..=3 {
        phone.hear(&mut theirs.sent.pop().unwrap(), &mut ours);
        assert!(host.hear(&mut ours.sent.pop().unwrap(), now, &mut theirs) && theirs.sent.is_empty());
        assert!(host.poll(10 * now, 10, &mut theirs));
    }
    assert!(!host.poll(40, 10, &mut theirs), "four times, and no more");
    assert_eq!(host.report(), Step::Failed as u32 | 4 << 4 | 3 << 8 | 3 << 16);
    assert!(!host.hear(&mut theirs.sent.pop().unwrap(), 41, &mut theirs) && ours.pairwise.is_empty());
}
