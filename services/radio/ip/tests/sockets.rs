use super::ip::page::{self, CONNECTING, FAILED, IDLE, OPEN, PEER_CLOSED};
use super::ip::packet::v4;
use super::ip::{Board, PLAY, PURE};
use super::world::*;

const BOTH: [&Board; 2] = [&PURE, &PLAY];

#[test]
fn every_slot_talks_at_once() {
    for board in BOTH {
        let mut world = World::joined(board);
        assert_eq!((world.page.word(0), world.page.word(page::ONLINE), world.page.word(page::SERVED)), (page::MAGIC, 1, 32));
        assert_eq!((world.page.word(page::TX_BYTES) as usize, world.page.word(page::RX_BYTES) as usize), (world.layout.tx, world.layout.rx));
        (0..32).for_each(|slot| world.connect(slot, SERVER + slot as u32, 80));
        world.step(5);
        let each = world.layout.tx + 3000;
        let (up, down): (Vec<_>, Vec<_>) = (0..32).map(|slot| (pattern(slot, each), pattern(slot + 100, world.layout.rx + 5000))).unzip();
        let (mut sent, mut got) = ([0; 32], vec![Vec::new(); 32]);
        for (slot, down) in down.iter().enumerate() {
            assert_eq!(world.state(slot), OPEN);
            world.internet().peer(SERVER + slot as u32).queue.extend(down);
        }
        for _ in 0..4000 {
            for slot in 0..32 {
                sent[slot] += world.send(slot, &up[slot][sent[slot]..]);
                let more = world.read(slot, 7000);
                got[slot].extend(more);
            }
            world.step(1);
            if got.iter().zip(&down).all(|(got, down)| got.len() == down.len()) && sent.iter().all(|sent| *sent == each) {
                break;
            }
        }
        world.step(300);
        for slot in 0..32 {
            assert!(got[slot] == down[slot], "slot {slot} received something else");
            assert!(world.internet().peer(SERVER + slot as u32).received == up[slot], "slot {slot} sent something else");
            assert_eq!(world.get(slot, page::PENDING), 0);
        }
    }
}

#[test]
fn losses_cost_time_but_no_bytes() {
    for board in BOTH {
        let mut world = World::joined(board);
        world.connected(0, SERVER);
        world.internet().loses = 23;
        let (up, down) = (pattern(1, 300_000), pattern(2, 300_000));
        world.internet().peer(SERVER).queue.extend(&down);
        let (mut sent, mut got) = (0, Vec::new());
        for turn in 0..200_000 {
            sent += world.send(0, &up[sent..]);
            got.extend(world.read(0, usize::MAX));
            if turn % 200 == 0 {
                world.internet().send(true);
            }
            world.step(1);
            if got.len() == down.len() && world.internet().peer(SERVER).received.len() == up.len() {
                break;
            }
        }
        assert!(got == down, "received {} of {}", got.len(), down.len());
        assert!(world.internet().peer(SERVER).received == up);
    }
}

#[test]
fn a_computer_that_does_not_answer_delays_nobody() {
    let mut world = World::joined(&PURE);
    world.internet().manners.insert(SERVER, Manner::Silent);
    world.connect(0, SERVER, 80);
    world.pass();
    assert_eq!((world.state(0), world.get(0, page::DONE_SEQ)), (CONNECTING, 1));
    world.connected(1, SERVER + 1);
    for _ in 0..50 {
        world.send(1, b"ping");
        world.step(100);
    }
    assert_eq!(world.internet().peer(SERVER + 1).received.len(), 200);
    assert_eq!(world.state(0), CONNECTING);
    world.step(3100);
    assert_eq!((world.failed(0), world.state(1)), (Some(110), OPEN));
    // One that says no is refused at once.
    world.internet().manners.insert(SERVER, Manner::Refuses);
    world.connect(0, SERVER, 80);
    world.step(4);
    assert_eq!(world.failed(0), Some(111));
    // Nowhere to call: port 0, everybody, nobody.
    for (ip, port) in [(SERVER, 0), (u32::MAX, 80), (0, 80), (0xe000_0001, 80)] {
        world.connect(0, ip, port);
        world.step(1);
        assert_eq!(world.failed(0), Some(113));
    }
}

#[test]
fn names_are_resolved_without_waiting() {
    let mut world = World::joined(&PLAY);
    world.name("slow.example", Say::Silence);
    world.name("quick.example", Say::Four(SERVER));
    world.name("busy.example", Say::Unable);
    world.command(0, page::CMD_CONNECT, 0, 80, "slow.example");
    world.command(1, page::CMD_CONNECT, 0, 80, "quick.example");
    world.command(2, page::CMD_CONNECT, 0, 80, "none.example");
    world.command(3, page::CMD_CONNECT, 0, 80, "busy.example");
    world.command(4, page::CMD_CONNECT, 0, 80, "two..dots");
    world.step(8);
    assert_eq!([0, 1, 2, 4].map(|slot| world.state(slot)), [CONNECTING, OPEN, FAILED, FAILED]);
    assert_eq!((world.failed(2), world.failed(3), world.failed(4)), (Some(2), Some(2), Some(2)));
    assert_eq!(world.internet().peer(SERVER).own.1, 80);
    world.wait(4950);
    assert_eq!(world.state(0), CONNECTING);
    world.wait(100);
    assert_eq!(world.failed(0), Some(2));
    // Both resolvers were asked, more than once.
    let asked: Vec<_> = world.internet().unanswered.iter().map(|(_, to, _)| *to).collect();
    assert!(asked.len() >= 3 && asked[0] == v4(ROUTER) && asked[1] == v4(0x0a00_0002) && asked[2] == v4(ROUTER));
    // The answer is remembered, in any letters; the longest name goes whole.
    let before = world.internet().asked.len();
    world.command(0, page::CMD_CONNECT, 0, 443, "Quick.Example.");
    world.step(4);
    assert_eq!((world.state(0), world.internet().asked.len()), (OPEN, before));
    let long = ["a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(61)].join(".");
    assert_eq!(long.len(), 253);
    world.name(&long, Say::Four(SERVER));
    world.internet().shouts = true;
    world.command(5, page::CMD_CONNECT, 0, 80, &long);
    world.step(6);
    assert_eq!(world.state(5), OPEN);
}

#[test]
fn a_late_answer_is_nobody_elses() {
    let mut world = World::joined(&PURE);
    world.name("late.example", Say::Silence);
    world.name("next.example", Say::Silence);
    world.command(0, page::CMD_CONNECT, 0, 80, "late.example");
    world.step(3);
    world.command(0, page::CMD_CONNECT, 0, 80, "next.example");
    world.step(3);
    let (to, from, question) = world.internet().unanswered[0].clone();
    let good = answer(&question, &Say::Four(SERVER), false, false);
    // Not from the one that was asked, not with its number, not to its port: nothing.
    let mut wrong = good.clone();
    wrong[0] ^= 1;
    let strangers = [((v4(0x0a00_0009), 53), to, good.clone()), ((from, 53), to, wrong), ((from, 53), (to.0, to.1 ^ 1), good.clone()), ((from, 54), to, good.clone())];
    for (from, to, data) in strangers {
        world.internet().back.push_back(datagram(from, to, &data));
    }
    world.step(2);
    assert_eq!(world.net.way(), Some(super::ip::links::Way::Wifi));
    world.internet().back.push_back(datagram((from, 53), to, &good));
    world.step(3);
    assert_eq!(world.state(0), CONNECTING);
    assert!(world.internet().peers.is_empty());
    // It is remembered for whoever asks for that name next.
    let before = world.internet().asked.len();
    world.command(1, page::CMD_CONNECT, 0, 80, "late.example");
    world.step(4);
    assert_eq!((world.state(1), world.internet().asked.len()), (OPEN, before));
}

#[test]
fn a_name_that_is_an_address_is_nobodys() {
    let mut world = World::joined(&PURE);
    for name in ["10.0.0.9", "167772169", "0x0a000009", "10.9", "10.0.0.9.", "012.0.0.9", "::1", "fe80::1", "0xA.0.0.9"] {
        world.command(0, page::CMD_CONNECT, 0, 80, name);
        world.step(3);
        assert_eq!(world.failed(0), Some(2), "{name}");
    }
    world.command(1, page::CMD_UDP, 0, 0, "");
    world.step(1);
    world.say(1, 0, 9, "10.0.0.9", b"x");
    world.step(3);
    assert!(world.internet().asked.is_empty() && world.internet().peers.is_empty() && world.internet().datagrams.is_empty());
    for name in ["1.example", "10.0.0.x", "0x.example"] {
        world.name(name, Say::Four(SERVER));
        world.command(0, page::CMD_CONNECT, 0, 80, name);
        world.step(4);
        assert_eq!(world.state(0), OPEN, "{name}");
    }
}

#[test]
fn one_app_cannot_take_all_the_questions() {
    let mut world = World::joined(&PURE);
    world.name("other.example", Say::Four(SERVER));
    world.name("own.example", Say::Four(SERVER));
    let ask = |world: &mut World, slot, owner, name: &str| {
        world.name(name, Say::Silence);
        world.command_for(slot, owner, page::CMD_CONNECT, 0, 80, name);
    };
    for turn in 0..20 {
        (0..15).for_each(|slot| ask(&mut world, slot, 1, &format!("n{turn}-{slot}.example")));
        world.step(1);
    }
    let asked: std::collections::HashSet<_> = world.internet().asked.iter().map(|(name, _)| name.clone()).collect();
    assert_eq!(asked.len(), 3);
    world.command_for(20, 2, page::CMD_CONNECT, 0, 80, "other.example");
    world.command_for(21, 0, page::CMD_CONNECT, 0, 80, "own.example");
    world.step(6);
    assert_eq!((world.state(20), world.state(21)), (OPEN, OPEN));
    // Many apps together leave the runtime its own, and Radio's.
    for owner in 0..12 {
        (0..2).for_each(|k| ask(&mut world, owner * 2 + k, 10 + owner as u32, &format!("m{owner}-{k}.example")));
    }
    world.step(2);
    for owner in 0..12 {
        ask(&mut world, owner, 10 + owner as u32, &format!("l{owner}.example"));
    }
    world.step(2);
    world.name("last.example", Say::Four(SERVER));
    world.command_for(30, 0, page::CMD_CONNECT, 0, 80, "last.example");
    world.step(6);
    assert_eq!(world.state(30), OPEN);
}

#[test]
fn the_window_follows_the_reader() {
    for board in BOTH {
        let mut world = World::joined(board);
        world.connected(4, SERVER);
        let bytes = pattern(3, 4 * world.layout.rx);
        world.internet().peer(SERVER).queue.extend(&bytes);
        world.step(3000);
        // The ring is full, and as much again waits with the connection; then the window is shut.
        let ring = world.get(4, page::RX_HEAD) as usize;
        assert_eq!(ring, world.layout.rx);
        assert_eq!(world.internet().peer(SERVER).window, 0);
        let mut got = Vec::new();
        for _ in 0..2000 {
            got.extend(world.read(4, 5000));
            world.step(1);
        }
        assert!(got == bytes, "{} of {}", got.len(), bytes.len());
        // The peer's end comes after its bytes.
        world.internet().peer(SERVER).queue.extend(b"the end");
        world.internet().peer(SERVER).ends = true;
        world.step(3);
        assert_eq!((world.state(4), world.read(4, 100)), (PEER_CLOSED, b"the end".to_vec()));
        // The app may go on sending, and close when it likes.
        world.send(4, b"still here");
        world.step(3);
        assert_eq!(world.internet().peer(SERVER).received, b"still here");
        world.set(4, page::SHUT, 1);
        world.step(3);
        assert!(world.internet().peer(SERVER).phone_ended);
        assert_eq!((world.state(4), world.get(4, page::PENDING)), (PEER_CLOSED, 0));
        world.wait(30_000);
        assert_eq!(world.state(4), PEER_CLOSED);
    }
}

#[test]
fn what_is_not_confirmed_is_pending() {
    let mut world = World::joined(&PURE);
    world.connected(0, SERVER);
    world.internet().peer(SERVER).mute = true;
    world.send(0, b"hello");
    world.step(3);
    assert_eq!((world.get(0, page::TX_TAIL), world.get(0, page::PENDING)), (5, 1));
    world.internet().peer(SERVER).mute = false;
    world.step(1500);
    assert_eq!((world.internet().peer(SERVER).received.clone(), world.get(0, page::PENDING)), (b"hello".to_vec(), 0));
    // The app's end goes after all it sent, and is pending once both have ended.
    world.internet().peer(SERVER).ends = true;
    world.step(3);
    world.internet().peer(SERVER).mute = true;
    let bytes = pattern(9, 8000);
    world.send(0, &bytes);
    world.set(0, page::SHUT, 1);
    world.step(10);
    assert_eq!(world.get(0, page::PENDING), 1);
    world.internet().peer(SERVER).mute = false;
    world.step(4000);
    assert_eq!((world.internet().peer(SERVER).phone_ended, world.get(0, page::PENDING)), (true, 0));
    assert_eq!(world.internet().peer(SERVER).received.len(), 8005);
}

#[test]
fn a_reset_comes_after_what_arrived() {
    let mut world = World::joined(&PURE);
    world.connected(0, SERVER);
    let bytes = pattern(5, 100_000);
    world.internet().peer(SERVER).queue.extend(&bytes);
    world.step(500);
    world.internet().resets(SERVER);
    world.step(2);
    let mut got = Vec::new();
    while world.state(0) == OPEN {
        got.extend(world.read(0, 9999));
        world.step(1);
        assert!(got.len() <= bytes.len());
    }
    got.extend(world.read(0, usize::MAX));
    assert_eq!((world.failed(0), got == bytes), (Some(104), true));
}

#[test]
fn a_silent_peer_is_given_up_only_while_it_owes_an_answer() {
    let mut world = World::joined(&PURE);
    world.connected(0, SERVER);
    world.connected(1, SERVER + 1);
    world.wait(600_000);
    assert_eq!((world.state(0), world.state(1)), (OPEN, OPEN));
    world.internet().peer(SERVER).mute = true;
    world.send(0, b"anybody?");
    world.wait(100_000);
    assert_eq!(world.state(0), OPEN);
    world.wait(60_000);
    assert_eq!((world.failed(0), world.state(1)), (Some(104), OPEN));
}

#[test]
fn closed_connections_give_way() {
    let mut world = World::joined(&PURE);
    // An app that opens and closes, against a server that never closes.
    for _ in 0..30 {
        (0..10).for_each(|slot| world.connect(slot, SERVER, 80));
        world.step(4);
        (0..10).for_each(|slot| assert_eq!(world.state(slot), OPEN));
        (0..10).for_each(|slot| world.close(slot));
        world.step(1);
        assert_eq!(world.state(0), IDLE);
    }
    (0..32).for_each(|slot| world.connect(slot, SERVER + 1, 80));
    world.step(5);
    (0..32).for_each(|slot| assert_eq!(world.state(slot), OPEN, "slot {slot}"));
    // Those that gave way ended with a reset, the others as they should.
    let ends = world.internet().peers.iter().filter(|peer| peer.own.0 == v4(SERVER)).map(|peer| (peer.phone_ended, peer.reset)).collect::<Vec<_>>();
    assert!(ends.iter().all(|end| end.0 || end.1));
    // One closed with bytes nobody confirmed ends at once.
    world.internet().peer(SERVER + 1).mute = true;
    world.send(31, b"lost");
    world.step(2);
    world.close(31);
    world.step(2);
    assert!(world.internet().peer(SERVER + 1).reset);
}

#[test]
fn a_slot_used_again_starts_empty() {
    let mut world = World::joined(&PURE);
    world.connected(3, SERVER);
    world.internet().peer(SERVER).queue.extend(b"for the first app");
    world.step(2);
    // The first app closes, and another gets the slot, before Radio has seen either.
    world.internet().peer(SERVER).queue.extend(b"and more of that");
    world.close(3);
    world.command_for(3, 8, page::CMD_CONNECT, SERVER + 1, 80, "");
    world.send(3, b"from the second");
    assert_eq!(world.read(3, 100), b"");
    world.step(4);
    assert_eq!((world.state(3), world.read(3, 100)), (OPEN, Vec::new()));
    assert_eq!(world.internet().peer(SERVER).received, b"");
    assert_eq!(world.internet().peer(SERVER + 1).received, b"from the second");
    world.internet().peer(SERVER + 1).queue.extend(b"hello");
    world.step(2);
    assert_eq!(world.read(3, 100), b"hello");
}

#[test]
fn datagrams_go_and_come() {
    for board in BOTH {
        let mut world = World::joined(board);
        world.command(0, page::CMD_UDP, 0, 0, "");
        world.command(1, page::CMD_UDP, 0, 5353, "");
        world.command(2, page::CMD_UDP, 0, 5353, "");
        world.command(3, page::CMD_UDP, 0, 68, "");
        world.step(1);
        let port = world.get(0, page::LOCAL_PORT) as u16;
        assert!((0xc000..=0xdfff).contains(&port));
        assert_eq!((world.state(0), world.get(0, page::LOCAL_IP), world.get(1, page::LOCAL_PORT)), (OPEN, PHONE, 5353));
        assert_eq!((world.failed(2), world.failed(3)), (Some(98), Some(98)));
        world.name("time.example", Say::Four(SERVER));
        world.name("silent.example", Say::Silence);
        world.say(0, SERVER, 123, "", b"now?");
        world.say(0, 0, 124, "time.example", b"by name");
        world.say(0, 0, 125, "silent.example", b"never");
        world.say(0, 0, 126, "none.example", b"never either");
        world.say(0, SERVER, 127, "", &pattern(1, 1472));
        world.say(1, 0x0a00_00ff, 5353, "", b"all here");
        world.step(4);
        let sent = |world: &World| std::mem::take(&mut world.internet().datagrams);
        let first = sent(&world);
        assert_eq!(first.len(), 3);
        assert_eq!(first[0], ((v4(PHONE), port), (v4(SERVER), 123), b"now?".to_vec()));
        assert!(first.contains(&((v4(PHONE), port), (v4(SERVER), 124), b"by name".to_vec())));
        assert!(first.contains(&((v4(PHONE), 5353), (v4(0x0a00_00ff), 5353), b"all here".to_vec())));
        // The one to a name nobody answers for holds up the rest for five seconds, no longer.
        world.wait(4900);
        assert!(sent(&world).is_empty());
        world.wait(200);
        world.step(3);
        let last = sent(&world);
        assert_eq!(last.len(), 1);
        assert_eq!((last[0].1 .1, last[0].2.len()), (127, 1472));
        // Answers: from anybody, whole; what the ring has no room for is lost.
        let back = |from: u32, to: u16, data: &[u8]| world.internet().back.push_back(datagram((v4(from), 123), (v4(PHONE), to), data));
        back(SERVER, port, b"noon");
        back(SERVER + 1, port, b"");
        back(SERVER, 9, b"nobody's");
        world.step(2);
        assert_eq!(world.hear(0), Some((SERVER, 123, b"noon".to_vec())));
        assert_eq!(world.hear(0), Some((SERVER + 1, 123, Vec::new())));
        assert_eq!(world.hear(0), None);
        // Nobody's: the sender hears of it.
        assert_eq!(world.internet().others.iter().filter(|packet| packet[9] == 1 && packet[20..22] == [3, 3]).count(), 1);
        let each = pattern(2, 1400);
        for _ in 0..world.layout.rx / 1400 + 20 {
            world.internet().back.push_back(datagram((v4(SERVER), 1), (v4(PHONE), port), &each));
        }
        world.step(60);
        let mut heard = 0;
        while let Some(one) = world.hear(0) {
            assert!(one.2 == each);
            heard += 1;
        }
        assert_eq!(heard, world.layout.rx / 1409);
        // Rubbish in the ring is dropped, not followed.
        world.send(0, &[1, 0, 5, 5, 5]);
        world.step(2);
        assert_eq!(world.get(0, page::TX_TAIL), world.get(0, page::TX_HEAD));
        world.say(0, SERVER, 128, "", b"good again");
        world.step(2);
        assert_eq!(sent(&world).len(), 1);
    }
}

#[test]
fn offline_and_begun_again() {
    let mut world = World::joined(&PURE);
    world.connected(0, SERVER);
    world.command(1, page::CMD_UDP, 0, 0, "");
    world.step(1);
    world.online = 0;
    world.step(1);
    assert_eq!((world.failed(0), world.failed(1), world.state(2)), (Some(113), Some(113), IDLE));
    world.connect(2, SERVER, 80);
    world.step(1);
    assert_eq!(world.failed(2), Some(113));
    world.online = 1;
    world.connected(2, SERVER);
    // Radio starts again: what it does not know is reset, and the rest goes on.
    world.net.leave();
    world.restart(&PURE);
    world.online = 0;
    world.join();
    world.step(1);
    assert_eq!(world.failed(2), Some(104));
    world.connected(2, SERVER);
    // A page that is not this layout begins anew.
    world.page.set_word(page::SERVED, 9);
    world.step(1);
    assert_eq!((world.page.word(page::SERVED), world.state(2)), (32, IDLE));
    world.connected(5, SERVER);
}

#[test]
fn only_mapped_slots_are_served() {
    // A supervisor that says nothing, or nonsense, mapped 49 pages.
    for (board, slots) in [(&PURE, 2), (&PLAY, 0)] {
        for said in [0, 0x31_0001, 0x1000, usize::MAX >> 33] {
            let mut world = World::with(board, 0x3_1000, said);
            world.join();
            assert_eq!(world.page.word(page::SERVED), slots);
        }
    }
    let mut world = World::with(&PURE, 0x7_9000, 0x7_9000);
    world.join();
    assert_eq!(world.page.word(page::SERVED), 6);
    world.connected(5, SERVER);
    world.connect(6, SERVER, 80);
    world.step(5);
    assert_eq!(world.get(6, page::DONE_SEQ), 0);
}

#[test]
fn a_full_driver_loses_nothing() {
    let mut world = World::joined(&PURE);
    world.connected(0, SERVER);
    world.air.refuses.set(true);
    let bytes = pattern(8, 6000);
    world.send(0, &bytes);
    world.step(120);
    // It is asked less and less often: 32 refusals in a row would cost the network.
    assert!((4..=9).contains(&world.air.refused.get()), "{}", world.air.refused.get());
    world.air.refuses.set(false);
    world.step(60);
    assert!(world.internet().peer(SERVER).received == bytes);
    world.air.refused.set(0);
    world.air.refuses.set(true);
    world.send(0, b"x");
    world.step(1000);
    assert!(world.air.refused.get() < 32);
}

#[test]
fn without_random_numbers_nothing_begins_and_nothing_ends() {
    // The Moto G Pure's come from a chip that may have none: Radio once stopped there, and with it
    // the phone started again.
    for board in BOTH {
        let mut world = World::new(board);
        world.air.dry.set(true);
        // A phone that has just started looks after its sockets before it has a network. It gets
        // none without them, and one as soon as they are back.
        world.step(3);
        world.air.passes.set(true);
        assert!(!world.net.join(PHONE_MAC));
        world.air.passes.set(false);
        world.air.dry.set(false);
        world.join();

        // An open connection goes on. No other begins, no name is asked for, and only a port of
        // the app's own choice can be had.
        world.name("later.example", Say::Four(SERVER + 1));
        world.connect(2, SERVER, 80);
        world.step(5);
        assert_eq!(world.state(2), OPEN);
        world.air.dry.set(true);
        world.connect(3, SERVER + 2, 80);
        world.command(4, page::CMD_CONNECT, 0, 80, "later.example");
        world.command(0, page::CMD_UDP, 0, 0, "");
        world.command(1, page::CMD_UDP, 0, 5353, "");
        assert_eq!(world.send(2, b"still here"), 10);
        world.step(5);
        assert_eq!((world.failed(0), world.state(1)), (Some(101), OPEN));
        assert_eq!(world.internet().peer(SERVER).received, b"still here");
        assert!(world.failed(3).is_some());
        assert_eq!(world.state(4), CONNECTING);
        // The name's turn comes when there are numbers again.
        world.air.dry.set(false);
        world.connect(3, SERVER + 2, 80);
        world.wait(1100);
        world.step(5);
        assert_eq!((world.state(3), world.state(4)), (OPEN, OPEN));
        // Without them for long it fails, as one nobody answers for, and nobody was asked.
        world.air.dry.set(true);
        world.command(5, page::CMD_CONNECT, 0, 80, "never.example");
        world.wait(4900);
        assert_eq!(world.state(5), CONNECTING);
        world.wait(200);
        assert_eq!(world.failed(5), Some(2));
        assert!(!world.internet().unanswered.iter().any(|(_, to, _)| [ROUTER, 0x0a00_0002].map(v4).contains(to)));
    }
}
