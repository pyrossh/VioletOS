use super::ip::cellular::Bearer;
use super::ip::clat::Prefix;
use super::ip::links::Way;
use super::ip::packet::{packet, u16_at, v4, v6, Pieces};
use super::ip::page::{self, OPEN};
use super::ip::PLAY;
use super::world::*;
use smoltcp::wire::IpProtocol;

const OWN6: [u8; 16] = [0x20, 1, 0xd, 0xb8, 0, 0x64, 0, 1, 0, 0, 0, 0, 0, 0, 0, 5];
const NAMES6: [u8; 16] = [0x20, 1, 0xd, 0xb8, 0, 0x64, 0, 0xff, 0, 0, 0, 0, 0, 0, 0, 0x53];
const FAR6: [u8; 16] = [0x20, 1, 0xd, 0xb8, 0, 0xaa, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x80];
const KNOWN: Prefix = Prefix { bits: 96, bytes: [0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] };

fn only_six() -> Bearer {
    Bearer { up: 2, mux: 1, has_v6: 1, v6_network: 64, mtu: 1420, ip6: OWN6, names6: [NAMES6, [0; 16]], ..Bearer::default() }
}
fn only_four() -> Bearer {
    Bearer { up: 1, mux: 2, has_v4: 1, ip: 0x6440_0009, router: 0x6440_0001, names: [0x0a63_0001, 0x0a63_0002], ..Bearer::default() }
}
fn world(bearer: Bearer) -> World {
    behind(bearer, Say::Nothing)
}
/// A mobile network whose resolvers say this of ipv4only.arpa.
fn behind(bearer: Bearer, translator: Say) -> World {
    let mut world = World::new(&PLAY);
    world.name("ipv4only.arpa", translator);
    assert!(world.net.configure(bearer));
    assert!(!world.net.configure(bearer), "the same again is nothing new");
    world.net.choose(false);
    world.online = 1;
    step(&mut world, 1);
    world
}
/// A pass, with the mobile network's end: it cuts what is too long, and translates nothing.
fn step(world: &mut World, passes: u32) {
    for _ in 0..passes {
        world.step(1);
        deliver(world);
    }
}
fn deliver(world: &mut World) {
    let out = std::mem::take(&mut *world.air.cell.borrow_mut());
    for (mux, packet) in out {
        assert_eq!(mux, world.net.links.cell.bearer.unwrap().mux);
        world.air.seen.borrow_mut().push(packet.clone());
        world.internet().take(&packet);
    }
    while let Some(packet) = { let next = world.internet().back.pop_front(); next } {
        world.net.from_cell(world.net.links.cell.bearer.map_or(1, |bearer| bearer.mux), &packet);
    }
}
fn sent(world: &World) -> Vec<Vec<u8>> {
    std::mem::take(&mut *world.air.seen.borrow_mut())
}

#[test]
fn ipv4_as_it_is() {
    let mut world = world(only_four());
    assert_eq!((world.net.way(), world.net.links.cell.address()), (Some(Way::Cell), Some(0x6440_0009)));
    world.name("a.example", Say::Both(SERVER, FAR6));
    world.command(0, page::CMD_CONNECT, 0, 80, "a.example");
    step(&mut world, 6);
    assert_eq!((world.state(0), world.internet().peer(SERVER).phone.0), (OPEN, v4(0x6440_0009)));
    assert!(world.internet().asked.iter().all(|(_, six)| !six));
    assert_eq!(sent(&world)[0][16..20], 0x0a63_0001u32.to_be_bytes());
    let up = pattern(1, 40_000);
    world.send(0, &up);
    world.internet().peer(SERVER).queue.extend(&up);
    step(&mut world, 200);
    let got = world.read(0, usize::MAX);
    assert!(got == up && world.internet().peer(SERVER).received == up);
    // As long as the network takes (1420), no longer.
    assert_eq!(world.internet().peer(SERVER).largest, 1420 - 40);
    assert!(world.net.links.cell.sent > 20 && world.net.links.cell.received > 20);
    // Packets of another connection's, or no packets.
    let stray = datagram((v4(SERVER), 1), (v4(0x6440_0009), 2), b"x");
    assert!(!world.net.from_cell(7, &stray) && !world.net.from_cell(2, &stray[..19]) && !world.net.from_cell(2, &[]) && world.net.from_cell(0, &stray));
    let mut six = stray;
    six[0] = 0x65;
    assert!(!world.net.from_cell(2, &six));
}

#[test]
fn ipv4_over_ipv6() {
    let mut world = behind(only_six(), Say::Silence);
    // An address has to wait for the translator; one is looked for at once.
    world.connect(0, SERVER, 80);
    step(&mut world, 5);
    assert_eq!((world.state(0), world.net.links.cell.address()), (page::CONNECTING, None));
    assert_eq!(world.internet().asked, [("ipv4only.arpa".to_string(), true)]);
    let (to, from, question) = world.internet().unanswered[0].clone();
    assert_eq!((to.0, from), (v6(OWN6), v6(NAMES6)));
    let say = answer(&question, &Say::Six(KNOWN.embed([192, 0, 0, 170]).unwrap()), true, false);
    world.internet().back.push_back(datagram((from, 53), to, &say));
    step(&mut world, 3);
    assert_eq!(world.net.links.cell.address(), Some(0xc000_0004));
    // Now it goes, from an address of the phone's network that is not its own.
    let syn = sent(&world).pop().unwrap();
    assert_eq!((&syn[24..40], &syn[8..16]), (&KNOWN.embed(SERVER.to_be_bytes()).unwrap()[..], &OWN6[..8]));
    assert_ne!(syn[8..24], OWN6);
    assert!(packet(&syn).is_some());
    step(&mut world, 4);
    assert_eq!(world.state(0), OPEN);
    let far = v6(KNOWN.embed(SERVER.to_be_bytes()).unwrap());
    let bytes = pattern(4, 30_000);
    world.send(0, &bytes);
    let peer = world.internet().peers.len() - 1;
    assert_eq!(world.internet().peers[peer].own.0, far);
    world.internet().peers[peer].queue.extend(&bytes);
    step(&mut world, 200);
    let got = world.read(0, usize::MAX);
    assert!(got == bytes && world.internet().peers[peer].received == bytes);
    // What it carries is as long as an IPv4 packet that becomes one of 1420.
    assert_eq!(world.internet().peers[peer].largest, 1400 - 40);
    // A router on the way says that is too long.
    let source: [u8; 16] = syn[8..24].try_into().unwrap();
    let mut long = [&[0x60, 0, 0, 0, 0, 56, 58, 60][..], &KNOWN.embed([9, 9, 9, 9]).unwrap(), &source, &[2, 0, 0, 0, 0, 0, 5, 20], &[0; 48]].concat();
    long[48] = 0x60;
    world.internet().back.push_back(long);
    step(&mut world, 2);
    world.internet().peers[peer].largest = 0;
    world.send(0, &bytes);
    step(&mut world, 200);
    assert_eq!(world.internet().peers[peer].largest, 1300 - 20 - 40);
}

#[test]
fn names_and_ipv6_of_its_own() {
    let mut world = behind(only_six(), Say::Six(KNOWN.embed([192, 0, 0, 171]).unwrap()));
    world.name("six.example", Say::Both(SERVER, FAR6));
    world.name("old.example", Say::Four(SERVER));
    step(&mut world, 3);
    world.command(0, page::CMD_CONNECT, 0, 80, "six.example");
    world.command(1, page::CMD_CONNECT, 0, 80, "old.example");
    step(&mut world, 8);
    assert_eq!((world.state(0), world.state(1)), (OPEN, OPEN));
    let ends: Vec<_> = world.internet().peers.iter().map(|peer| (peer.own.0, peer.phone.0 == v6(OWN6))).collect();
    assert_eq!(ends, [(v6(FAR6), true), (v6(KNOWN.embed(SERVER.to_be_bytes()).unwrap()), false)]);
    // IPv6 was asked for first, IPv4 only where there is none.
    let asked: Vec<_> = world.internet().asked.iter().filter(|(name, _)| name != "ipv4only.arpa").cloned().collect();
    assert_eq!(asked, [("six.example".into(), true), ("old.example".into(), true), ("old.example".into(), false)]);
    // Datagrams: an answer from behind the translator comes from the IPv4 address it has here.
    world.command(2, page::CMD_UDP, 0, 0, "");
    step(&mut world, 1);
    world.say(2, SERVER, 123, "", b"now?");
    world.say(2, 0, 124, "six.example", b"and there?");
    step(&mut world, 2);
    let heard = world.internet().datagrams.clone();
    assert_eq!(heard.iter().map(|(_, to, _)| *to).collect::<Vec<_>>(), [(v6(KNOWN.embed(SERVER.to_be_bytes()).unwrap()), 123), (v6(FAR6), 124)]);
    heard.iter().for_each(|(from, to, _)| world.internet().back.push_back(datagram(*to, *from, b"yes")));
    step(&mut world, 1);
    assert_eq!([world.hear(2), world.hear(2)], [Some((SERVER, 123, b"yes".to_vec())), Some((0, 124, b"yes".to_vec()))]);
    // One too long goes in pieces, and comes in pieces.
    sent(&world);
    let long = pattern(6, 1472);
    world.say(2, 0, 124, "six.example", &long);
    world.say(2, SERVER, 125, "", &long);
    step(&mut world, 1);
    let mut whole = Vec::new();
    let mut table = Pieces::new();
    for piece in sent(&world) {
        assert!(piece.len() <= 1420 && Pieces::is_piece(&piece));
        let mut turned = [&piece[..8], &piece[24..40], &piece[8..24], &piece[40..]].concat();
        if u16_at(&piece, 42) & !7 == 0 {
            turned[48..52].rotate_left(2);
        }
        if let Some(packet) = table.add(&piece, 0) {
            whole.push(packet.to_vec());
        }
        // Back the same way, piece by piece.
        world.internet().back.push_back(turned);
    }
    assert_eq!(whole.iter().map(|packet| u16_at(packet, 42)).collect::<Vec<_>>(), [124, 125]);
    assert!(whole.iter().all(|packet| packet[48..] == long && super::ip::packet::packet(packet).unwrap().datagram().is_some()));
    step(&mut world, 1);
    assert!(world.hear(2) == Some((0, 124, long.clone())) && world.hear(2) == Some((SERVER, 125, long)));
}

#[test]
fn pieces_become_a_datagram() {
    for shared in [false, true] {
        let bearer = Bearer { v6_network: if shared { 128 } else { 64 }, has_prefix: 1, prefix_bits: 96, prefix: KNOWN.bytes, ..only_six() };
        let mut world = world(bearer);
        world.command(0, page::CMD_UDP, 0, 7000, "");
        step(&mut world, 1);
        world.say(0, SERVER, 9, "", b"hello");
        step(&mut world, 1);
        let (from, to, _) = world.internet().datagrams[0].clone();
        assert_eq!(from.0 == v6(OWN6), shared);
        let long = pattern(7, 1450);
        super::ip::packet::in_pieces(&datagram(to, from, &long), 1280, 5, |piece| {
            world.internet().back.push_front(piece.to_vec());
            true
        });
        step(&mut world, 1);
        assert_eq!(world.hear(0), Some((SERVER, 9, long)), "shared {shared}");
    }
}

#[test]
fn one_address_for_both() {
    // The network names its translator, and the phone has one address: its own connections and
    // translated ones are told apart by who knows them.
    let bearer = Bearer { v6_network: 128, has_prefix: 1, prefix_bits: 96, prefix: KNOWN.bytes, names6: [KNOWN.embed([9, 9, 9, 9]).unwrap(), [0; 16]], ..only_six() };
    let mut world = world(bearer);
    let near = KNOWN.embed((SERVER + 1).to_be_bytes()).unwrap();
    world.name("near.example", Say::Six(near));
    world.command(0, page::CMD_CONNECT, 0, 80, "near.example");
    world.connect(1, SERVER, 80);
    step(&mut world, 8);
    assert_eq!((world.state(0), world.state(1)), (OPEN, OPEN));
    assert!(world.internet().peers.iter().all(|peer| peer.phone.0 == v6(OWN6)));
    for at in 0..2 {
        world.internet().peers[at].queue.extend(pattern(at, 9000));
    }
    step(&mut world, 60);
    let mut got = [world.read(0, 9999), world.read(1, 9999)];
    let native = world.internet().peers[0].own.0 == v6(near);
    if !native {
        got.swap(0, 1);
    }
    assert!(got[0] == pattern(0, 9000) && got[1] == pattern(1, 9000));
    // No IPv4 yet is no reason to ask, as the network named it.
    assert!(world.internet().asked.iter().all(|(name, _)| name == "near.example"));
}

#[test]
fn a_translator_nobody_finds() {
    let mut world = world(Bearer { names6: [[0; 16]; 2], mtu: 0, ..only_six() });
    world.connect(0, SERVER, 80);
    world.command(1, page::CMD_UDP, 0, 0, "");
    step(&mut world, 1);
    world.say(1, SERVER, 9, "", b"nowhere");
    for _ in 0..101 {
        world.time(50);
        step(&mut world, 1);
    }
    assert_eq!((world.failed(0), world.get(1, page::TX_TAIL)), (Some(113), world.get(1, page::TX_HEAD)));
    // Asked again every two seconds, of Google's resolver as the network named none.
    assert!((3..=6).contains(&world.internet().asked.len()), "{:?}", world.internet().asked);
    assert_eq!(sent(&world)[0][24..40], [0x20, 1, 0x48, 0x60, 0x48, 0x60, 0, 0, 0, 0, 0, 0, 0, 0, 0x64, 0x64]);
    assert_eq!(world.net.links.cell.longest(true), 1420);
}

#[test]
fn from_one_network_to_the_other() {
    let mut world = world(only_four());
    world.connect(0, SERVER, 80);
    step(&mut world, 4);
    assert_eq!(world.state(0), OPEN);
    // A Wi-Fi network is tried: the mobile one stays until Radio settles on it.
    world.net.enter(PHONE_MAC, false);
    step(&mut world, 3);
    assert_eq!((world.net.way(), world.state(0)), (Some(Way::Cell), OPEN));
    while world.net.links.wifi.joined().is_none() {
        world.step(1);
    }
    assert_eq!((world.net.way(), world.state(0)), (Some(Way::Cell), OPEN));
    assert!(world.net.choose(true));
    assert!(!world.net.choose(true));
    world.step(1);
    assert_eq!((world.net.way(), world.failed(0)), (Some(Way::Wifi), Some(113)));
    world.connected(0, SERVER);
    assert_eq!(world.internet().peer(SERVER).phone.0, v4(PHONE));
    // Another address of the mobile network's meanwhile is nobody's business.
    world.net.configure(Bearer { ip: 0x6440_000a, ..only_four() });
    world.step(1);
    assert_eq!(world.state(0), OPEN);
    world.net.leave();
    step(&mut world, 1);
    assert_eq!((world.net.way(), world.failed(0)), (Some(Way::Cell), Some(113)));
    world.connect(0, SERVER, 80);
    step(&mut world, 4);
    assert_eq!((world.state(0), world.internet().peers.last().unwrap().phone.0), (OPEN, v4(0x6440_000a)));
    // And then it is another one while it is in use, and then none.
    world.net.configure(Bearer { ip: 0x6440_000b, ..only_four() });
    step(&mut world, 1);
    assert_eq!(world.failed(0), Some(113));
    assert!(world.net.configure(Bearer::default()));
    assert!(!world.net.configure(Bearer::default()));
    assert_eq!(world.net.way(), None);
}

#[test]
fn a_modem_that_is_not_ready() {
    let mut world = world(only_four());
    world.air.cell_ready.set(false);
    world.connect(0, SERVER, 80);
    step(&mut world, 50);
    assert!(sent(&world).is_empty());
    world.air.cell_ready.set(true);
    step(&mut world, 4);
    assert_eq!(world.state(0), OPEN);
    sent(&world);
    // One it had no room for goes a moment later, and only once.
    world.air.refuses.set(true);
    world.send(0, b"hello");
    step(&mut world, 5);
    world.air.refuses.set(false);
    step(&mut world, 2);
    assert_eq!(world.internet().peer(SERVER).received, b"hello");
    let packets = sent(&world).iter().filter(|bytes| packet(bytes).unwrap().kind == IpProtocol::Tcp && bytes.len() > 40).count();
    assert_eq!(packets, 1);

}
