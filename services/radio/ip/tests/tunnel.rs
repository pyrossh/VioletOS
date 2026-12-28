//! The VPN: what an app sends goes to the VPN's app and nowhere else.
use super::ip::cellular::Bearer;
use super::ip::links::Way;
use super::ip::packet::{packet, u16_at, u32_at, v4};
use super::ip::page::{self, CONNECTING, OPEN};
use super::ip::PLAY;
use super::world::*;
use std::sync::atomic::Ordering;

const LOCAL: u32 = 0xc633_640a;
const PEER: u32 = 0xc000_0202;
const INSIDE: u32 = 0xc633_6435;
// Page 0's words, as runtime/open/vpn_mailbox.rs has them.
const COMMAND: usize = 0x44;
const DONE: usize = 0x48;
const MODE: usize = 0x4c;
const STATUS: usize = 0x50;
const OUT: usize = 0x68;
const IN: usize = 0x78;
const CLAIM: usize = 0x88;
const HEARTBEAT: usize = 0x8c;
const ASKED: usize = 0x90;
// What the app wants, what there is, and what a packet is.
const START: u32 = 1;
const STOP: u32 = 2;
const LOCK: u32 = 3;
const OFF: u32 = 0;
const LOCKED: u32 = 1;
const ACTIVE: u32 = 2;
const FAILED: u32 = 3;
const REVOKED: u32 = 4;
const PLAIN: u32 = 1;
const ENCRYPTED: u32 = 2;

fn get(world: &World, at: usize) -> u32 {
    world.page.at(at).load(Ordering::SeqCst)
}
fn set(world: &World, at: usize, value: u32) {
    world.page.at(at).store(value, Ordering::SeqCst);
}
fn configure(world: &World) {
    [LOCAL, PEER, INSIDE, 51820, 1420].into_iter().enumerate().for_each(|(k, value)| set(world, 0x54 + 4 * k, value));
    (set(world, CLAIM, 1), set(world, HEARTBEAT, 1));
}
fn command(world: &mut World, mode: u32) -> u32 {
    set(world, MODE, mode);
    set(world, COMMAND, get(world, COMMAND) + 1);
    world.pass();
    assert_eq!(get(world, COMMAND), get(world, DONE));
    get(world, STATUS)
}
/// A phone on Wi-Fi with a VPN.
fn protected() -> World {
    let mut world = World::joined(&PLAY);
    configure(&world);
    assert_eq!(command(&mut world, START), ACTIVE);
    world.air.seen.borrow_mut().clear();
    world
}
/// What Radio has for the app.
fn taken(world: &World) -> Option<(u32, Vec<u8>)> {
    if get(world, OUT) == get(world, OUT + 4) {
        return None;
    }
    let mut bytes = vec![0; get(world, OUT + 12) as usize];
    world.page.read(0x100, &mut bytes);
    set(world, OUT + 4, get(world, OUT));
    Some((get(world, OUT + 8), bytes))
}
/// The app gives Radio a packet.
fn give(world: &mut World, kind: u32, bytes: &[u8]) {
    assert_eq!(get(world, IN), get(world, IN + 4), "Radio has not taken the last one");
    world.page.write(0x700, bytes);
    set(world, IN + 8, kind);
    set(world, IN + 12, bytes.len() as u32);
    set(world, IN, get(world, IN) + 1);
    world.pass();
    assert_eq!(get(world, IN), get(world, IN + 4));
}
/// The app and the server behind it: what is inside goes to the Internet and back.
fn carry(world: &mut World, passes: u32) {
    world.air.answers.set(false);
    for turn in 0..passes {
        if turn % 100 == 0 {
            set(world, HEARTBEAT, get(world, HEARTBEAT) + 1);
        }
        world.time(1);
        world.pass();
        for _ in 0..4 {
            let Some((kind, packet)) = taken(world) else { break };
            assert_eq!((kind, u32_at(&packet, 12)), (PLAIN, LOCAL));
            world.internet().take(&packet);
            world.pass();
        }
        for _ in 0..4 {
            let Some(packet) = ({ let next = world.internet().back.pop_front(); next }) else { break };
            give(world, PLAIN, &packet);
        }
    }
}
/// Nothing but questions for addresses, for a lease, and the VPN's own left the phone.
fn nothing_leaked(world: &World) -> usize {
    let mut own = 0;
    for frame in world.air.seen.borrow().iter() {
        let packet = &frame[14..];
        match u16_at(frame, 12) {
            0x806 => {}
            0x800 => {
                assert_eq!(packet[9], 17);
                let ends = (u16_at(packet, 20), u16_at(packet, 22));
                assert!(ends == (68, 67) || u32_at(packet, 16) == PEER && ends.1 == 51820, "{ends:?} leaked");
                own += usize::from(ends.1 == 51820);
            }
            _ => panic!("a leak"),
        }
    }
    own
}
fn wireguard(kind: u8, bytes: usize) -> Vec<u8> {
    let mut out = pattern(kind.into(), bytes);
    out[..4].copy_from_slice(&[kind, 0, 0, 0]);
    out
}

#[test]
fn apps_talk_through_the_vpn() {
    let mut world = protected();
    assert_eq!(world.net.way(), Some(Way::Tunnel));
    world.name("a.example", Say::Four(SERVER));
    world.command(0, page::CMD_CONNECT, 0, 443, "a.example");
    world.command(1, page::CMD_UDP, 0, 0, "");
    carry(&mut world, 10);
    assert_eq!((world.state(0), world.state(1), world.get(1, page::LOCAL_IP)), (OPEN, OPEN, LOCAL));
    assert_eq!(world.internet().peer(SERVER).phone.0, v4(LOCAL));
    let bytes = pattern(1, 60_000);
    world.internet().peer(SERVER).queue.extend(&bytes);
    let (mut sent, mut got) = (0, Vec::new());
    for _ in 0..600 {
        sent += world.send(0, &bytes[sent..]);
        got.extend(world.read(0, usize::MAX));
        carry(&mut world, 1);
    }
    assert!(got == bytes && world.internet().peer(SERVER).received == bytes);
    assert_eq!(world.internet().peer(SERVER).largest, 1420 - 40);
    world.say(1, SERVER, 7777, "", b"inside");
    carry(&mut world, 3);
    let datagram_ = world.internet().datagrams.pop().unwrap();
    assert_eq!((datagram_.1, &datagram_.2[..]), ((v4(SERVER), 7777), &b"inside"[..]));
    world.internet().back.push_back(datagram(datagram_.1, datagram_.0, b"and back"));
    carry(&mut world, 2);
    assert_eq!(world.hear(1), Some((SERVER, 7777, b"and back".to_vec())));
    assert_eq!(nothing_leaked(&world), 0);
}

#[test]
fn the_mailbox_holds_one() {
    let mut world = protected();
    world.command(0, page::CMD_UDP, 0, 5555, "");
    world.pass();
    // Two at once: the second waits until the app has taken the first.
    world.say(0, SERVER, 7777, "", b"one");
    world.say(0, SERVER, 7777, "", b"two");
    world.step(20);
    for text in [&b"one"[..], b"two"] {
        let (kind, bytes) = taken(&world).unwrap();
        let about = packet(&bytes).unwrap().datagram().unwrap();
        assert_eq!((kind, about.from, about.to, about.data), (PLAIN, v4(LOCAL), v4(SERVER), text));
        assert_eq!(taken(&world), None);
        world.step(1);
    }
    // One for this phone inside is delivered; one for its Wi-Fi address is not.
    for (to, heard) in [(LOCAL, true), (PHONE, false)] {
        give(&mut world, PLAIN, &datagram((v4(0xc633_640b), 6789), (v4(to), 5555), b"hello"));
        assert_eq!(world.hear(0).is_some(), heard);
    }
    // Neither what is no packet, nor of no kind, nor of no length.
    for (kind, bytes) in [(PLAIN, vec![0x45; 30]), (7, datagram((v4(0xc633_640b), 6789), (v4(LOCAL), 5555), b"hello")), (ENCRYPTED, vec![9; 60]), (PLAIN, Vec::new())] {
        give(&mut world, kind, &bytes);
        assert_eq!(world.hear(0), None);
    }
    set(&world, IN + 12, 99_999);
    set(&world, IN, get(&world, IN) + 1);
    world.pass();
    assert_eq!((get(&world, IN), nothing_leaked(&world)), (get(&world, IN + 4), 0));
}

#[test]
fn encrypted_datagrams_go_to_the_server_only() {
    let mut world = protected();
    let hello = wireguard(1, 148);
    give(&mut world, ENCRYPTED, &hello);
    world.step(2);
    assert_eq!(nothing_leaked(&world), 1);
    let ((from, port), to, data) = world.internet().datagrams.pop().unwrap();
    assert_eq!((from, to, data), (v4(PHONE), (v4(PEER), 51820), hello));
    // No app gets that port.
    world.command(0, page::CMD_UDP, 0, port, "");
    world.step(1);
    assert_eq!(world.failed(0), Some(98));
    // What comes from there goes to the app; from anywhere else, or anything else, does not.
    let answer = wireguard(2, 92);
    let arrive = |world: &mut World, packet: Vec<u8>| {
        world.internet().back.push_back(packet);
        world.step(1);
        taken(world)
    };
    let good = datagram((v4(PEER), 51820), (v4(PHONE), port), &answer);
    assert_eq!(arrive(&mut world, good.clone()), Some((ENCRYPTED, answer.clone())));
    for packet in [
        datagram((v4(PEER), 51821), (v4(PHONE), port), &answer), datagram((v4(PEER + 1), 51820), (v4(PHONE), port), &answer),
        datagram((v4(PEER), 51820), (v4(PHONE), port ^ 1), &answer), datagram((v4(PEER), 51820), (v4(PHONE), port), &answer[1..]),
        { let mut piece = good.clone(); piece[6] = 0x20; piece }, { let mut options = good.clone(); options[0] = 0x46; options },
    ] {
        assert_eq!(arrive(&mut world, packet), None);
    }
    assert!(arrive(&mut world, good).is_some());
    // The longest there is.
    give(&mut world, ENCRYPTED, &wireguard(4, 1420 + 48));
    world.step(1);
    assert_eq!(world.internet().datagrams.pop().unwrap().2.len(), 1468);
    // Wi-Fi with no room: it stays with the app and is not lost.
    world.air.refuses.set(true);
    give(&mut world, ENCRYPTED, &wireguard(1, 148));
    world.air.refuses.set(false);
    world.step(5);
    assert_eq!(world.internet().datagrams.len(), 1);
}

#[test]
fn what_may_pass_on_wifi() {
    let mut world = protected();
    let port = world.net.links.tunnel.outer.unwrap().port;
    let passes = |world: &World, kind: u16, data: &[u8], out: bool| world.net.links.tunnel.allows(&frame([0; 6], [0; 6], kind, data), out);
    let ours = datagram((v4(PHONE), port), (v4(PEER), 51820), &wireguard(3, 64));
    let mut lease = vec![0; 300];
    (lease[0], lease[1], lease[2]) = (1, 1, 6);
    lease[236..240].copy_from_slice(&[99, 130, 83, 99]);
    let question = datagram((v4(0), 68), (v4(u32::MAX), 67), &lease);
    assert!(passes(&world, 0x800, &ours, true) && passes(&world, 0x800, &question, true));
    assert!(passes(&world, 0x800, &[&ours[..], &[0; 9]].concat(), true), "Ethernet's filling");
    // Not the wrong way round, not a changed one, not another protocol.
    assert!(!passes(&world, 0x800, &ours, false) && !passes(&world, 0x86dd, &ours, true) && !passes(&world, 0x800, &ours[..40], true));
    lease[236] = 0;
    assert!(!passes(&world, 0x800, &datagram((v4(0), 68), (v4(u32::MAX), 67), &lease), true));
    assert!(!passes(&world, 0x800, &datagram((v4(PHONE), 9), (v4(SERVER), 53), b"a question"), true));
    let arp = [&[0, 1, 8, 0, 6, 4, 0, 1][..], &[0; 20]].concat();
    assert!(passes(&world, 0x806, &arp, true) && !passes(&world, 0x806, &arp[1..], true) && !passes(&world, 0x86dd, &arp, true));
    // While it is locked only the first two kinds.
    command(&mut world, LOCK);
    assert!(!passes(&world, 0x800, &ours, true) && passes(&world, 0x800, &question, true) && passes(&world, 0x806, &arp, false));
    command(&mut world, STOP);
    assert!(passes(&world, 0x86dd, b"anything", true));
}

#[test]
fn protected_from_the_first_word() {
    let mut world = World::joined(&PLAY);
    world.connected(0, SERVER);
    world.command(1, page::CMD_UDP, 0, 0, "");
    world.step(1);
    world.air.seen.borrow_mut().clear();
    configure(&world);
    // The app has only written what it wants, and old packets are in the mailboxes.
    set(&world, MODE, START);
    [(OUT, 9), (OUT + 4, 8), (IN, 3), (IN + 4, 2)].into_iter().for_each(|(at, value)| set(&world, at, value));
    world.send(0, b"secret");
    world.say(1, SERVER, 9, "", b"secret too");
    world.net.poll();
    world.net.poll();
    assert_eq!((nothing_leaked(&world), world.net.way()), (0, None));
    world.pass();
    assert_eq!(get(&world, STATUS), LOCKED);
    // The connections of before are gone: they had the other address.
    world.step(3);
    assert_eq!((world.failed(0), world.failed(1)), (Some(113), Some(113)));
    assert_eq!(command(&mut world, START), ACTIVE);
    assert_eq!((get(&world, OUT), get(&world, IN)), (get(&world, OUT + 4), get(&world, IN + 4)));
    world.step(20);
    assert_eq!(nothing_leaked(&world), 0);
    assert!(world.internet().peer(SERVER).received.is_empty() && world.internet().datagrams.is_empty());
}

#[test]
fn a_radio_that_begins_again_stays_shut() {
    let mut world = protected();
    world.restart(&PLAY);
    assert_eq!(world.net.way(), None);
    world.join();
    world.connect(0, SERVER, 80);
    world.step(20);
    assert_eq!((get(&world, STATUS), nothing_leaked(&world)), (REVOKED, 0));
    assert_ne!(world.state(0), OPEN);
    // Its page says so even if the app is gone, until an app says that it is over.
    set(&world, CLAIM, 0);
    world.step(2);
    assert_eq!((command(&mut world, LOCK), world.net.way()), (LOCKED, None));
    assert_eq!((command(&mut world, STOP), world.net.way()), (OFF, Some(Way::Wifi)));
    world.connected(0, SERVER);
}

#[test]
fn it_locks_whenever_something_is_wrong() {
    let mut world = protected();
    let check = |world: &mut World, status: u32| {
        world.connect(0, SERVER, 80);
        world.step(30);
        assert_eq!((get(world, STATUS), world.net.way()), (status, None));
        assert!(world.internet().peers.is_empty());
        nothing_leaked(world);
    };
    // Wi-Fi goes, and comes back; an app that lives has its VPN again.
    world.net.leave();
    check(&mut world, FAILED);
    world.online = 0;
    check(&mut world, LOCKED);
    set(&world, HEARTBEAT, 2);
    world.join();
    world.pass();
    assert_eq!((get(&world, STATUS), world.net.way()), (ACTIVE, Some(Way::Tunnel)));
    // The app is silent for ten seconds: it is not taken back when it speaks again.
    world.wait(9_000);
    assert_eq!(get(&world, STATUS), ACTIVE);
    world.wait(1_100);
    check(&mut world, REVOKED);
    set(&world, HEARTBEAT, 3);
    check(&mut world, REVOKED);
    // Another app's claim; a configuration that cannot be.
    assert_eq!(command(&mut world, START), ACTIVE);
    set(&world, CLAIM, 2);
    check(&mut world, REVOKED);
    for (at, bad, good) in [(0x64, 1500, 1420), (0x60, 0, 51820), (0x54, 0, LOCAL), (0x58, 0xc612_0001, PEER), (0x5c, u32::MAX, INSIDE), (CLAIM, 0, 2)] {
        set(&world, at, bad);
        assert_eq!(command(&mut world, START), FAILED);
        check(&mut world, FAILED);
        set(&world, at, good);
    }
    assert_eq!(command(&mut world, 9), FAILED);
    check(&mut world, FAILED);
    assert_eq!(command(&mut world, START), ACTIVE);
    assert_eq!(command(&mut world, STOP), OFF);
    world.connected(0, SERVER);
    assert_eq!(world.internet().peer(SERVER).phone.0, v4(PHONE));
}

#[test]
fn the_mobile_network_is_shut_too() {
    let mut world = protected();
    let bearer = Bearer { up: 3, mux: 1, has_v4: 1, ip: 0xcb00_710a, has_v6: 1, v6_network: 64, ip6: [0x20, 1, 0xd, 0xb8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1], mtu: 1500, ..Bearer::default() };
    world.net.configure(bearer);
    world.step(5);
    world.net.leave();
    world.net.choose(false);
    world.connect(0, SERVER, 80);
    world.step(50);
    assert!(!world.net.from_cell(1, &datagram((v4(SERVER), 1), (v4(0xcb00_710a), 2), b"x")));
    assert_eq!((world.air.cell.borrow().len(), world.net.way(), get(&world, STATUS)), (0, None, FAILED));
    assert_eq!(command(&mut world, STOP), OFF);
    assert_eq!(world.net.way(), Some(Way::Cell));
    world.connect(0, SERVER, 80);
    world.step(2);
    assert_eq!((world.state(0), world.air.cell.borrow().len()), (CONNECTING, 1));
}

#[test]
fn the_servers_name_is_asked_for_before() {
    let mut world = World::joined(&PLAY);
    world.name("vpn.example", Say::Four(PEER));
    world.name("stand-in.example", Say::Four(0xc612_0005));
    world.name("slow.example", Say::Silence);
    set(&world, CLAIM, 1);
    let ask = |world: &mut World, name: &str, claim: u32| {
        world.page.write(0xd00, name.as_bytes());
        set(world, ASKED + 12, name.len() as u32);
        set(world, ASKED + 8, claim);
        set(world, ASKED, get(world, ASKED) + 1);
        world.step(5);
        (get(world, ASKED) == get(world, ASKED + 4)).then(|| get(world, ASKED + 16))
    };
    assert_eq!(ask(&mut world, "vpn.example", 1), Some(PEER));
    for (name, claim) in [("none.example", 1), ("stand-in.example", 1), ("vpn.example", 2), ("vpn.example", 0), ("a b.example", 1), ("", 1)] {
        assert_eq!(ask(&mut world, name, claim), Some(0), "{name}");
    }
    // One given up: its late answer is not the next one's.
    assert_eq!(ask(&mut world, "slow.example", 1), None);
    set(&world, ASKED + 8, 0);
    world.step(1);
    assert_eq!((get(&world, ASKED), get(&world, ASKED + 16)), (get(&world, ASKED + 4), 0));
    set(&world, CLAIM, 2);
    assert_eq!(ask(&mut world, "vpn.example", 2), Some(PEER));
    // With a VPN no name is asked for past it.
    configure(&world);
    command(&mut world, START);
    let before = world.internet().asked.len();
    assert_eq!(ask(&mut world, "other.example", 1), Some(0));
    assert_eq!(world.internet().asked.len(), before);
}

#[test]
fn a_board_without_one() {
    let mut world = World::joined(&super::ip::PURE);
    set(&world, MODE, START);
    set(&world, COMMAND, 1);
    world.connected(0, SERVER);
    assert_eq!((get(&world, STATUS), get(&world, DONE)), (0, 0));
}
