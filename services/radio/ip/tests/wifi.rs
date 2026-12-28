use super::ip::links::Way;
use super::ip::page::{self, CONNECTING, OPEN};
use super::ip::packet::v4;
use super::ip::{Outside, PLAY, PURE};
use super::world::*;

fn count(world: &World, kind: [u8; 2], test: impl Fn(&[u8]) -> bool) -> usize {
    world.air.seen.borrow().iter().filter(|frame| frame[12..14] == kind && test(&frame[14..])).count()
}
/// The questions for an address: discoveries, and requests.
fn questions(world: &World) -> (usize, usize) {
    let of = |kind| count(world, [8, 0], |packet| packet[9] == 17 && packet[22..24] == [0, 67] && packet[28 + 242] == kind);
    (of(1), of(3))
}

#[test]
fn the_phone_gets_an_address_and_keeps_it() {
    let mut world = World::new(&PURE);
    world.air.lease_seconds.set(600);
    world.join();
    assert_eq!(questions(&world), (1, 1));
    let lease = world.net.links.wifi.dhcp.lease.unwrap();
    assert_eq!((lease.address.ip, lease.address.network, lease.address.router, lease.names), (PHONE, 24, ROUTER, [ROUTER, 0x0a00_0002]));
    world.connected(0, SERVER);
    // Halfway it asks who gave the address to keep it, and nobody notices.
    world.wait(290_000);
    assert_eq!(questions(&world), (1, 1));
    world.wait(20_000);
    assert_eq!((questions(&world), world.state(0)), ((1, 2), OPEN));
    let renewal = world.air.seen.borrow().iter().rfind(|frame| frame[12..14] == [8, 0] && frame[36..38] == [0, 67]).cloned().unwrap();
    assert_eq!((&renewal[..6], &renewal[30..34], &renewal[42 + 12..42 + 16]), (&ROUTER_MAC[..], &ROUTER.to_be_bytes()[..], &PHONE.to_be_bytes()[..]));
    // Nobody answers any more: it asks again, then everybody, and in the end has none.
    world.air.leases.set(false);
    world.wait(310_000);
    assert!(world.net.links.wifi.joined().is_some());
    world.wait(300_000);
    assert!(world.net.links.wifi.joined().is_none());
    assert!((4..=12).contains(&questions(&world).1), "{:?}", questions(&world));
    // It goes on asking, slower and slower, until there is one again.
    let before = questions(&world).0;
    world.wait(300_000);
    assert!((4..=9).contains(&(questions(&world).0 - before)), "{}", questions(&world).0 - before);
    world.air.leases.set(true);
    world.wait(61_000);
    assert!(world.net.links.wifi.joined().is_some());
}

#[test]
fn joining_ends_when_it_should() {
    let mut world = World::new(&PURE);
    world.air.passes.set(true);
    world.air.leases.set(false);
    let began = world.air.now();
    assert!(!world.net.join(PHONE_MAC));
    assert!((30_000..30_100).contains(&world.air.now().wrapping_sub(began)));
    assert_eq!(world.net.way(), None);
    // The network goes while it asks.
    world.net.enter(PHONE_MAC, false);
    assert_eq!(world.net.joined(), Some(false));
    world.air.gone.set(true);
    assert_eq!((world.net.joined(), world.net.joined()), (None, None));
    // Another try starts anew.
    world.air.gone.set(false);
    world.air.leases.set(true);
    assert!(world.net.join(PHONE_MAC));
}

#[test]
fn another_offer_or_a_refusal() {
    let mut world = World::new(&PURE);
    world.net.enter(PHONE_MAC, false);
    world.air.leases.set(false);
    world.step(1);
    let question = world.air.seen.borrow()[0].clone();
    let say = |world: &World, kind: u8, number_off: u8, ip: u32| {
        let mut out = vec![0; 240];
        out[..3].copy_from_slice(&[2, 1, 6]);
        let last = world.air.seen.borrow().iter().rfind(|frame| frame.len() > 200).cloned().unwrap();
        out[4..8].copy_from_slice(&last[46..50]);
        out[4] ^= number_off;
        out[16..20].copy_from_slice(&ip.to_be_bytes());
        out[28..34].copy_from_slice(&PHONE_MAC);
        out[236..240].copy_from_slice(&[99, 130, 83, 99]);
        out.extend_from_slice(&[0, 0, 53, 1, kind, 54, 4, 10, 0, 0, 1, 255]);
        world.internet().back.push_back(datagram((v4(ROUTER), 67), (v4(u32::MAX), 68), &out));
    };
    assert_eq!(question[..6], [0xff; 6]);
    say(&world, 2, 1, PHONE); // Somebody else's.
    say(&world, 5, 0, PHONE); // Nothing was asked for yet.
    world.step(2);
    assert_eq!(questions(&world), (1, 0));
    say(&world, 2, 0, PHONE);
    world.step(2);
    assert_eq!(questions(&world), (1, 1));
    say(&world, 6, 0, 0);
    world.step(2);
    assert_eq!((questions(&world).0, world.net.links.wifi.joined()), (2, None));
    // An offer nobody confirms: four requests, then another search.
    say(&world, 2, 0, PHONE + 1);
    world.step(1);
    world.wait(40_000);
    assert!(questions(&world).1 >= 5 && questions(&world).0 >= 3);
}

#[test]
fn neighbours_are_asked_for_and_remembered() {
    let mut world = World::joined(&PURE);
    let near = 0x0a00_0042;
    let asked = |world: &World, ip: u32| count(world, [8, 6], |arp| arp[7] == 1 && arp[24..28] == ip.to_be_bytes() && arp[14..18] == PHONE.to_be_bytes());
    assert_eq!(asked(&world, ROUTER), 1);
    world.connected(0, near);
    assert_eq!(asked(&world, near), 1);
    world.connected(1, SERVER);
    // Known for five minutes; asked again a little before, and nothing waits for that.
    world.wait(260_000);
    assert_eq!((asked(&world, near), asked(&world, ROUTER)), (1, 1));
    world.wait(20_000);
    for (slot, ip) in [(0, near), (1, SERVER)] {
        world.send(slot, b"hello");
        world.step(3);
        assert_eq!(world.internet().peer(ip).received, b"hello");
    }
    assert_eq!((asked(&world, near), asked(&world, ROUTER)), (2, 2));
    // One that is not there is asked for five times, and holds up nobody.
    world.air.absent.borrow_mut().insert(near + 1);
    world.connect(2, near + 1, 80);
    world.step(100);
    world.connected(3, SERVER + 1);
    world.step(7950);
    assert_eq!((world.failed(2), world.state(3)), (Some(110), OPEN));
    assert!((5..=8).contains(&asked(&world, near + 1)), "{}", asked(&world, near + 1));
    // The phone answers for its own address, and only for that.
    let ask = |ip: u32| {
        let arp = [&[0, 1, 8, 0, 6, 4, 0, 1][..], &[2, 0, 0, 0, 0, 7], &0x0a00_0077u32.to_be_bytes(), &[0; 6], &ip.to_be_bytes()].concat();
        frame([0xff; 6], [2, 0, 0, 0, 0, 7], 0x806, &arp)
    };
    let answers = |world: &World| count(world, [8, 6], |arp| arp[7] == 2 && arp[18..24] == [2, 0, 0, 0, 0, 7]);
    world.air.frames.borrow_mut().extend([ask(PHONE), ask(PHONE + 1)]);
    world.step(2);
    assert_eq!(answers(&world), 1);
    // Frames too short, of no kind, or for somebody else.
    let stranger = frame([2, 0, 0, 0, 0, 8], ROUTER_MAC, 0x800, &datagram((v4(SERVER), 1), (v4(PHONE), 9), b"x"));
    world.air.frames.borrow_mut().extend([vec![1; 5], frame(PHONE_MAC, ROUTER_MAC, 0x86dd, &[0; 60]), stranger, frame(PHONE_MAC, ROUTER_MAC, 0x800, &[0x45; 7])]);
    world.step(5);
    assert_eq!(world.state(3), OPEN);
}

#[test]
fn an_echo_is_answered() {
    let mut world = World::joined(&PURE);
    let mut echo = vec![0x45, 0, 0, 32, 0, 0, 0, 0, 64, 1, 0, 0, 10, 0, 0, 1, 10, 0, 0, 0x17, 8, 0, 0, 0, 0, 9, 0, 1, 1, 2, 3, 4];
    let sum = |bytes: &[u8]| {
        let mut sum: u32 = bytes.chunks(2).map(|two| u32::from(two[0]) << 8 | u32::from(two[1])).sum();
        sum = (sum & 0xffff) + (sum >> 16);
        (!((sum & 0xffff) + (sum >> 16)) as u16).to_be_bytes()
    };
    let head = sum(&echo[..20]);
    echo[10..12].copy_from_slice(&head);
    let body = sum(&echo[20..]);
    echo[22..24].copy_from_slice(&body);
    world.internet().back.push_back(echo.clone());
    world.step(2);
    let answers = std::mem::take(&mut world.internet().others);
    assert_eq!((answers.len(), answers[0][20], &answers[0][24..]), (1, 0, &echo[24..]));
    // Not the pieces of one.
    echo[6] = 0x20;
    echo[10..12].copy_from_slice(&[0, 0]);
    let head = sum(&echo[..20]);
    echo[10..12].copy_from_slice(&head);
    world.internet().back.push_back(echo);
    world.step(2);
    assert!(world.internet().others.is_empty());
}

#[test]
fn another_network_ends_everything() {
    let mut world = World::joined(&PLAY);
    world.name("a.example", Say::Four(SERVER));
    world.command(0, page::CMD_CONNECT, 0, 80, "a.example");
    world.command(1, page::CMD_UDP, 0, 0, "");
    world.step(5);
    assert_eq!(world.state(0), OPEN);
    world.net.leave();
    world.join();
    world.step(1);
    assert_eq!((world.failed(0), world.failed(1)), (Some(113), Some(113)));
    // What the last one's resolver said is not asked again of it but of this one's.
    world.name("a.example", Say::Four(SERVER + 1));
    world.command(0, page::CMD_CONNECT, 0, 80, "a.example");
    world.step(5);
    assert_eq!((world.state(0), world.internet().peers.last().unwrap().own.0), (OPEN, v4(SERVER + 1)));
}

#[test]
fn without_a_resolver_names_fail_at_once() {
    let mut world = World::new(&PURE);
    world.air.names_at.set([0, 0]);
    world.join();
    world.command(0, page::CMD_CONNECT, 0, 80, "a.example");
    world.step(2);
    assert_eq!(world.failed(0), Some(2));
    world.connected(0, SERVER);
}

#[test]
fn the_phone_is_the_network() {
    let mut world = World::new(&PURE);
    world.net.set_password(b"secret");
    assert!(world.net.host(PHONE_MAC, 0));
    assert_eq!((world.net.way(), world.net.links.wifi.leased, world.net.links.wifi.joined()), (Some(Way::Wifi), false, None));
    // The other phone asks for an address.
    let guest = [2, 0, 0, 0, 0, 5];
    let ask = |kind: u8| {
        let mut out = vec![0; 240];
        out[..3].copy_from_slice(&[1, 1, 6]);
        out[4..8].copy_from_slice(&[9, 8, 7, 6]);
        out[28..34].copy_from_slice(&guest);
        out[236..240].copy_from_slice(&[99, 130, 83, 99]);
        out.extend_from_slice(&[0, 53, 1, kind, 255]);
        frame([0xff; 6], guest, 0x800, &datagram((v4(0), 68), (v4(u32::MAX), 67), &out))
    };
    for (kind, answer, leased) in [(1, 2, false), (3, 5, true)] {
        world.air.frames.borrow_mut().push_back(ask(kind));
        world.step(1);
        let last = world.air.seen.borrow().last().cloned().unwrap();
        assert_eq!((&last[..6], &last[26..30], &last[34..38]), (&guest[..], &[192, 168, 77, 1][..], &[0, 67, 0, 68][..]));
        assert_eq!((&last[46..50], &last[58..62], last[42 + 242]), (&[9, 8, 7, 6][..], &[192, 168, 77, 2][..], answer));
        assert_eq!(world.net.links.wifi.leased, leased);
    }
    // Through its relay there are connections, but no datagrams and no listeners.
    world.online = 2;
    world.command(0, page::CMD_UDP, 0, 0, "");
    world.command(1, page::CMD_LISTEN, 1, 80, "");
    world.connect(2, SERVER, 443);
    world.step(1);
    assert_eq!((world.failed(0), world.failed(1), world.state(2)), (Some(101), Some(95), CONNECTING));
}
