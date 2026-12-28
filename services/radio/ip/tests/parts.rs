//! The parts that stand alone: pieces of packets, and IPv4 over IPv6 as RFC 6052 and 7915 have it.
use super::ip::clat::{source_in, Clat, Incoming, Prefix, OWN};
use super::ip::clock::Clock;
use super::ip::names::{Answer, Names, Want};
use super::ip::packet::{in_pieces, packet, v4, v6, Pieces, LONGEST};
use super::world::{datagram, pattern};

const NET: [u8; 16] = [0x20, 1, 0xd, 0xb8, 0, 0x64, 0, 1, 0, 0, 0, 0, 0, 0, 0, 5];
const KNOWN: Prefix = Prefix { bits: 96, bytes: [0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] };

#[test]
fn milliseconds_go_on_when_the_counter_starts_anew() {
    // 13 MHz: the counter has 330 seconds.
    let mut clock = Clock::NEW;
    let begin = clock.at(5_000_000, 13_000);
    for ms in (0..1_000_000u64).step_by(77) {
        assert!(u64::from(clock.at((5_000_000 + ms * 13_000 + 12_345) as u32, 13_000) - begin).abs_diff(ms) <= 1, "{ms}");
    }
    // A counter whose speed is not known yet.
    clock = Clock::NEW;
    assert_eq!(clock.at(7, 0), 7);
}

#[test]
fn addresses_behind_a_translator() {
    // RFC 6052, 2.4: 192.0.2.33 behind 2001:db8:122:344::/n.
    let all = [0x20, 1, 0xd, 0xb8, 1, 0x22, 3, 0x44, 0, 0, 0, 0, 0, 0, 0, 0];
    for (bits, wanted) in [
        (32, [0x20, 1, 0xd, 0xb8, 192, 0, 2, 33, 0, 0, 0, 0, 0, 0, 0, 0]),
        (40, [0x20, 1, 0xd, 0xb8, 1, 192, 0, 2, 0, 33, 0, 0, 0, 0, 0, 0]),
        (48, [0x20, 1, 0xd, 0xb8, 1, 0x22, 192, 0, 0, 2, 33, 0, 0, 0, 0, 0]),
        (56, [0x20, 1, 0xd, 0xb8, 1, 0x22, 3, 192, 0, 0, 2, 33, 0, 0, 0, 0]),
        (64, [0x20, 1, 0xd, 0xb8, 1, 0x22, 3, 0x44, 0, 192, 0, 2, 33, 0, 0, 0]),
        (96, [0x20, 1, 0xd, 0xb8, 1, 0x22, 3, 0x44, 0, 0, 0, 0, 192, 0, 2, 33]),
    ] {
        let prefix = Prefix { bits, bytes: all };
        assert_eq!((prefix.embed([192, 0, 2, 33]), prefix.extract(&wanted)), (Some(wanted), Some([192, 0, 2, 33])));
        for last in [170, 171] {
            let found = Prefix::before_known(prefix.embed([192, 0, 0, last]).unwrap()).unwrap();
            assert_eq!((found.bits, found.embed([192, 0, 2, 33])), (bits, Some(wanted)));
        }
    }
    assert_eq!(Prefix { bits: 33, bytes: all }.embed([1; 4]), None);
    assert_eq!(Prefix::before_known(NET), None);
}

#[test]
fn packets_there_and_back() {
    let (phone, server) = ((v4(u32::from_be_bytes(OWN)), 4000), (v4(0x5db8_d822), 53));
    let source = source_in(&NET, &KNOWN);
    assert_eq!(source[..8], NET[..8]);
    let clat = Clat { prefix: KNOWN, source, shared: false };
    let far = |port| (v6(KNOWN.embed([0x5d, 0xb8, 0xd8, 0x22]).unwrap()), port);
    let (mut out, mut back) = ([0; LONGEST], [0; LONGEST]);
    let there = datagram(phone, server, b"question");
    let bytes = clat.outgoing(&there, &mut out).unwrap();
    let seen = packet(&out[..bytes]).unwrap().datagram().expect("a good checksum");
    assert_eq!((seen.from, seen.to, seen.data), (v6(source), far(53).0, &b"question"[..]));
    let answer = datagram(far(53), (v6(source), 4000), b"answer");
    let Incoming::Packet(bytes, None) = clat.incoming(&answer, &mut back) else { panic!("not translated") };
    let seen = packet(&back[..bytes]).unwrap().datagram().expect("a good checksum");
    assert_eq!(((seen.from, seen.from_port), (seen.to, seen.to_port), seen.data), (server, phone, &b"answer"[..]));
    // Not the translator's, or not for this end.
    assert_eq!(clat.incoming(&datagram((v6(NET), 53), (v6(source), 4000), b"x"), &mut back), Incoming::Other);
    assert_eq!(clat.incoming(&datagram(far(53), (v6(NET), 4000), b"x"), &mut back), Incoming::Other);
    // One in pieces, and one a router on the way found too long.
    let mut piece = there.clone();
    piece[6..8].copy_from_slice(&[0x20, 0]);
    let bytes = clat.outgoing(&piece, &mut out).unwrap();
    assert_eq!((bytes, out[6], out[40], &out[42..44]), (48 + 16, 44, 17, &[0, 1][..]));
    let mut long = [&[0x60, 0, 0, 0, 0, 16, 58, 60][..], &far(0).0.octets_(), &source, &[2, 0, 0, 0, 0, 0, 5, 0], &[0; 8]].concat();
    long[46..48].copy_from_slice(&1400u16.to_be_bytes());
    let Incoming::Packet(28, Some(1380)) = clat.incoming(&long, &mut back) else { panic!("no word of its length") };
    assert_eq!((back[20], back[21], &back[26..28]), (3, 4, &1380u16.to_be_bytes()[..]));
    // Groups, this phone itself, nobody; the last router it may pass.
    for to in [0xe000_0001, 0x7f00_0001, 0, u32::MAX] {
        assert_eq!(clat.outgoing(&datagram(phone, (v4(to), 1), b"x"), &mut out), None);
    }
    let mut last = there;
    last[8] = 1;
    assert_eq!(clat.outgoing(&last, &mut out), None);
}
trait Octets {
    fn octets_(&self) -> [u8; 16];
}
impl Octets for smoltcp::wire::IpAddress {
    fn octets_(&self) -> [u8; 16] {
        if let Self::Ipv6(ip) = self { ip.octets() } else { panic!("IPv4") }
    }
}

#[test]
fn a_long_packet_goes_in_pieces() {
    let whole = datagram((v6(NET), 9), (v6(KNOWN.bytes), 10), &pattern(1, 1472));
    let cut = |packet: &[u8], most| {
        let mut out = Vec::new();
        assert!(in_pieces(packet, most, 77, |piece| {
            out.push(piece.to_vec());
            true
        }));
        out
    };
    let pieces = cut(&whole, 1280);
    assert_eq!(pieces.iter().map(Vec::len).collect::<Vec<_>>(), [1280, 48 + 1480 - 1232]);
    let mut table = Pieces::new();
    let put = |table: &mut Pieces, piece: &[u8], now| table.add(piece, now).map(<[u8]>::to_vec);
    for order in [[0, 1], [1, 0]] {
        assert_eq!(put(&mut table, &pieces[order[0]], 0), None);
        assert_eq!(put(&mut table, &pieces[order[0]], 1), None); // Twice is no harm.
        assert!(put(&mut table, &pieces[order[1]], 2).as_ref() == Some(&whole));
    }
    // Two at a time, each with its own.
    let mut other = pieces.clone();
    other.iter_mut().for_each(|piece| piece[47] ^= 1);
    assert_eq!([put(&mut table, &pieces[0], 0), put(&mut table, &other[1], 0)], [None, None]);
    assert!(put(&mut table, &pieces[1], 0).is_some() && put(&mut table, &other[0], 0).is_some());
    // The rest comes too late.
    assert_eq!(put(&mut table, &pieces[0], 0), None);
    assert_eq!(put(&mut table, &pieces[1], 60_001), None);
    assert!(put(&mut table, &pieces[0], 60_002).is_some());
    // Pieces that lie on each other, reach past the end, or are no eights.
    let mut over = pieces[1].clone();
    over[42..44].copy_from_slice(&1224u16.to_be_bytes());
    assert_eq!([put(&mut table, &pieces[0], 0), put(&mut table, &over, 0), put(&mut table, &pieces[1], 0)], [None, None, None]);
    let mut table = Pieces::new();
    let mut past = pieces[0][..56].to_vec();
    past[5] = 16;
    past[4] = 0;
    past[42..44].copy_from_slice(&1481u16.to_be_bytes());
    assert_eq!([put(&mut table, &pieces[1], 0), put(&mut table, &past, 0), put(&mut table, &pieces[0], 0)], [None, None, None]);
    // IPv4's, with what its header says of them.
    let old = datagram((v4(1 << 24 | 1), 9), (v4(2 << 24), 10), &pattern(2, 1472));
    let pieces = cut(&old, 1300);
    let places: Vec<_> = pieces.iter().map(|piece| (piece.len(), u16::from_be_bytes([piece[6], piece[7]]))).collect();
    assert_eq!(places, [(1300, 0x2000), (20 + 200, 160)]);
    assert!([&pieces[0][20..], &pieces[1][20..]].concat() == old[20..]);
}

#[test]
fn a_question_without_a_number_is_not_asked_and_gives_its_place_back() {
    let (mut names, server) = (Names::new(), v4(0x0a00_0001));
    assert!(names.ask(b"violet.example", Want::Four, 7, 0) == Answer::Wait);
    for now in (0..=12_000).step_by(100) {
        names.poll([Some(server), None], now, || None, |_, _, _| panic!("asked with a number anybody knows"));
        // It has no port, so nothing is an answer to it.
        assert!(!names.take([Some(server), None], server, 0, &[0; 64], now));
    }
    assert!(names.ask(b"violet.example", Want::Four, 7, 12_000) == Answer::Never);
    // Asked again once there are numbers.
    assert!(names.ask(b"violet.example", Want::Four, 7, 14_000) == Answer::Wait);
    let mut asked = Vec::new();
    names.poll([Some(server), None], 14_000, || Some((0x1234, 0xc001)), |to, port, question| asked.push((to, port, question[..2].to_vec())));
    assert_eq!(asked, [(server, 0xc001, vec![0x12, 0x34])]);
}
