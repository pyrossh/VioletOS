use super::ip::page::{self, FAILED, OPEN, PEER_CLOSED};
use super::ip::packet::v4;
use super::ip::{PLAY, PURE};
use super::world::*;

const GUEST: u32 = 0x0a00_0050;

fn listen(world: &mut World, slot: usize, owner: u32, port: u16, backlog: u32) {
    world.command_for(slot, owner, page::CMD_LISTEN, backlog, port, "");
    world.step(1);
}
/// Computer `from` dials the phone.
fn dial(world: &mut World, from: u32, port: u16) -> usize {
    let peer = world.internet().dial((v4(from), 4000 + from as u16), (v4(PHONE), port));
    world.step(3);
    peer
}
fn accept(world: &mut World, slot: usize, owner: u32, listener: usize) -> u32 {
    world.command_for(slot, owner, page::CMD_ACCEPT, listener as u32, 0, "");
    world.step(1);
    world.state(slot)
}

#[test]
fn a_listener_takes_connections() {
    for board in [&PURE, &PLAY] {
        let mut world = World::joined(board);
        listen(&mut world, 0, 7, 8080, 2);
        assert_eq!((world.state(0), world.get(0, page::LOCAL_PORT), world.get(0, page::LOCAL_IP)), (OPEN, 8080, PHONE));
        assert_eq!((accept(&mut world, 1, 7, 0), world.failed(1)), (FAILED, Some(11)));
        let first = dial(&mut world, GUEST, 8080);
        world.internet().peers[first].queue.extend(b"first");
        let second = dial(&mut world, GUEST + 1, 8080);
        let third = dial(&mut world, GUEST + 2, 8080);
        assert_eq!(world.get(0, page::WAITING), 2);
        // Past the backlog nothing answers; the peer tries again later.
        assert!(world.internet().peers[first].established && world.internet().peers[second].established);
        assert!(!world.internet().peers[third].established && !world.internet().peers[third].reset);
        // Only the app that listens, and only from a slot that does.
        assert_eq!((accept(&mut world, 2, 8, 0), world.failed(2)), (FAILED, Some(22)));
        assert_eq!((accept(&mut world, 2, 7, 5), world.failed(2)), (FAILED, Some(22)));
        assert_eq!((accept(&mut world, 2, 7, 99), world.failed(2)), (FAILED, Some(22)));
        // The one that came first, with what it has said meanwhile.
        assert_eq!(accept(&mut world, 1, 7, 0), OPEN);
        assert_eq!((world.get(1, page::LOCAL_IP), world.get(1, page::LOCAL_PORT)), (GUEST, u32::from(4000 + GUEST as u16)));
        assert_eq!((world.read(1, 100), world.get(0, page::WAITING)), (b"first".to_vec(), 1));
        world.send(1, b"welcome");
        world.step(3);
        assert_eq!(world.internet().peers[first].received, b"welcome");
        // One that has ended while it waited is taken at its end.
        world.internet().peers[second].ends = true;
        world.step(3);
        assert_eq!(accept(&mut world, 2, 7, 0), PEER_CLOSED);
        // The listener goes: whoever waits is reset, whoever was taken is not.
        let last = dial(&mut world, GUEST + 3, 8080);
        world.close(0);
        world.step(2);
        assert!(world.internet().peers[last].reset && !world.internet().peers[first].reset);
        world.send(1, b"!");
        world.step(3);
        assert_eq!(world.internet().peers[first].received, b"welcome!");
        // Its port can be had again at once, and is closed until then.
        let refused = dial(&mut world, GUEST + 4, 8080);
        assert!(world.internet().peers[refused].reset);
        listen(&mut world, 0, 7, 8080, 0);
        assert_eq!(world.state(0), OPEN);
        dial(&mut world, GUEST + 5, 8080);
        assert_eq!(world.get(0, page::WAITING), 1);
    }
}

#[test]
fn limits_hold_for_an_app_and_for_the_phone() {
    let mut world = World::joined(&PURE);
    for (slot, owner, port) in [(0, 1, 8001), (1, 1, 8002), (2, 2, 8003), (3, 3, 8004)] {
        listen(&mut world, slot, owner, port, 100);
    }
    listen(&mut world, 4, 4, 8001, 1);
    listen(&mut world, 5, 4, 0, 1);
    assert_eq!((world.failed(4), world.failed(5)), (Some(98), Some(22)));
    // Four wait for one app, whatever it listens on...
    (0..4).for_each(|k| drop(dial(&mut world, GUEST + k, 8001)));
    let over = dial(&mut world, GUEST + 4, 8002);
    assert_eq!((world.get(0, page::WAITING), world.get(1, page::WAITING)), (4, 0));
    assert!(world.internet().peers[over].reset);
    // ... and eight on the phone.
    (0..4).for_each(|k| drop(dial(&mut world, GUEST + 10 + k, 8003)));
    let over = dial(&mut world, GUEST + 20, 8004);
    assert_eq!((world.get(2, page::WAITING), world.get(3, page::WAITING)), (4, 0));
    assert!(world.internet().peers[over].reset);
    // Nobody accepts: they are reset after ten seconds, and others may come.
    world.wait(10_100);
    assert_eq!((world.get(0, page::WAITING), world.get(2, page::WAITING)), (0, 0));
    assert_eq!(world.internet().peers.iter().filter(|peer| peer.reset).count(), 10);
    dial(&mut world, GUEST + 30, 8004);
    assert_eq!(world.get(3, page::WAITING), 1);
    // Eight listeners, no more.
    (4..8).for_each(|slot| listen(&mut world, slot, 5, 8100 + slot as u16, 1));
    listen(&mut world, 8, 5, 8200, 1);
    assert_eq!((world.state(7), world.failed(8)), (OPEN, Some(105)));
}

#[test]
fn half_made_connections_take_no_place_for_long() {
    let mut world = World::joined(&PURE);
    listen(&mut world, 0, 1, 8001, 4);
    // Computers that dial and say nothing more.
    let frame = |world: &World, k: u32| {
        let peer = world.internet().dial((v4(GUEST + k), 4000), (v4(PHONE), 8001));
        world.internet().peers[peer].reset = true;
    };
    (0..20).for_each(|k| frame(&world, k));
    world.step(5);
    (0..32).filter(|slot| *slot != 0).for_each(|slot| world.connect(slot, SERVER, 80));
    world.step(5);
    assert!((1..32).all(|slot| world.state(slot) == OPEN));
    world.wait(21_000);
    dial(&mut world, GUEST + 40, 8001);
    assert_eq!(world.get(0, page::WAITING), 1);
    // One that waits and goes away is forgotten.
    world.internet().peers.last_mut().unwrap().own.0 = v4(GUEST + 40);
    world.internet().resets(GUEST + 40);
    world.step(2);
    assert_eq!(world.get(0, page::WAITING), 0);
}
