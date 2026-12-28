use super::ip::packet::v4;
use super::ip::{Outside, PURE};
use super::world::*;

const GUEST: u32 = 0xc0a8_4d02;

#[test]
fn https_over_wifi() {
    let mut world = World::joined(&PURE);
    world.name("www.example", Say::Four(SERVER));
    world.air.passes.set(true);
    assert!(world.net.call(b"www.example"));
    assert_eq!(world.internet().peer(SERVER).own, (v4(SERVER), 443));
    assert_eq!(world.net.write(b"hello"), Some(5));
    world.internet().peer(SERVER).queue.extend(b"welcome");
    let mut room = [0; 4];
    assert_eq!((world.net.read(&mut room), room), (Some(4), *b"welc"));
    assert_eq!((world.net.read(&mut room), &room[..3]), (Some(3), &b"ome"[..]));
    assert_eq!(world.internet().peer(SERVER).received, b"hello");
    // More than there is room for goes in parts.
    let bytes = pattern(1, 50_000);
    let mut sent = 0;
    while sent < bytes.len() {
        sent += world.net.write(&bytes[sent..]).unwrap();
    }
    // Nothing comes: five seconds, no more.
    let began = world.air.now();
    assert_eq!(world.net.read(&mut room), None);
    // The wait counts from the last look at the clock.
    assert!((4999..5010).contains(&world.air.now().wrapping_sub(began)));
    assert!(world.internet().peer(SERVER).received[5..] == bytes);
    // Its end is an end.
    world.internet().peer(SERVER).ends = true;
    let began = world.air.now();
    assert_eq!(world.net.read(&mut room), None);
    assert!(world.air.now().wrapping_sub(began) < 10);
    world.net.hang_up();
    world.step(3);
    assert!(world.internet().peer(SERVER).phone_ended);
}

#[test]
fn https_fails_in_time() {
    let mut world = World::new(&PURE);
    assert!(!world.net.call(b"www.example"));
    world.join();
    world.air.passes.set(true);
    let mut takes = |name: &str, say: Say, manner: Manner| {
        world.name(name, say);
        world.internet().manners.insert(SERVER, manner);
        let began = world.air.now();
        assert!(!world.net.call(name.as_bytes()));
        world.air.now().wrapping_sub(began)
    };
    assert!(takes("none.example", Say::Nothing, Manner::Takes) < 10);
    assert!((5000..5010).contains(&takes("silent.example", Say::Silence, Manner::Takes)));
    assert!(takes("closed.example", Say::Four(SERVER), Manner::Refuses) < 10);
    assert!((8000..8010).contains(&takes("dead.example", Say::Four(SERVER), Manner::Silent)));
    // The network goes meanwhile.
    world.internet().manners.clear();
    assert!(world.net.call(b"closed.example"));
    world.air.gone.set(true);
    assert_eq!(world.net.read(&mut [0; 4]), None);
    assert!(!world.net.call(b"closed.example"));
}

/// A phone that is the network of another, which has its address.
fn hosting() -> World {
    let mut world = World::new(&PURE);
    world.net.set_password(b"secret");
    world.net.host(PHONE_MAC, 0);
    world.net.links.wifi.leased = true;
    // The other phone answers for its address; everything else is as on any network.
    let arp = [&[0, 1, 8, 0, 6, 4, 0, 1][..], &ROUTER_MAC, &GUEST.to_be_bytes(), &[0; 6], &0xc0a8_4d01u32.to_be_bytes()].concat();
    world.air.frames.borrow_mut().push_back(frame([0xff; 6], ROUTER_MAC, 0x806, &arp));
    world.step(1);
    world
}

#[test]
fn the_other_phone_relays() {
    let mut world = hosting();
    world.air.passes.set(true);
    // Its app is not there yet: a few tries.
    world.internet().manners.insert(GUEST, Manner::Refuses);
    assert!(!world.net.call(b"www.example"));
    world.internet().manners.clear();
    let answers = [&[5, 2, 1, 0][..], &[5, 0, 0, 3, 3, b'a', b'b', b'c', 0, 80], &1_800_000_000u32.to_be_bytes()].concat();
    world.internet().greets.insert(GUEST, answers);
    assert_eq!(world.net.relayed_time(), Some(1_800_000_000));
    let said = [&[5, 1, 2][..], &[1, 6], b"violet", &[6], b"secret", &[5, 1, 0, 3, 11], b"time.violet", &[0, 1]].concat();
    assert_eq!(world.internet().peer(GUEST).received, said);
    assert_eq!(world.internet().peer(GUEST).own, (v4(GUEST), 1081));
    // Wrong password; a computer it cannot reach.
    for answer in [&[5, 2, 1, 1][..], &[5, 2, 1, 0, 5, 4, 0, 1, 0, 0, 0, 0, 0, 0], &[5, 0]] {
        world.internet().greets.insert(GUEST, answer.to_vec());
        assert_eq!(world.net.relayed_time(), None);
    }
    world.internet().greets.insert(GUEST, [&[5, 2, 1, 0][..], &[5, 0, 0, 1, 1, 2, 3, 4, 0, 80], b"TLS"].concat());
    assert!(world.net.call(b"www.example"));
    let mut room = [0; 9];
    assert_eq!((world.net.read(&mut room), &room[..3]), (Some(3), &b"TLS"[..]));
}

#[test]
fn apps_go_through_the_relay() {
    use super::ip::page::{self, CONNECTING, OPEN};
    let mut world = hosting();
    world.online = 2;
    // Its answers come a byte at a time, and the server's first words with the last of them.
    world.command(0, page::CMD_CONNECT, 0, 443, "www.example");
    world.step(3);
    assert_eq!(world.state(0), CONNECTING);
    let answers = [&[5, 2, 1, 0][..], &[5, 0, 0, 1, 1, 2, 3, 4, 0, 80], b"hi"].concat();
    for (at, byte) in answers.iter().enumerate() {
        assert_eq!(world.state(0), if at < 14 { CONNECTING } else { OPEN }, "{at}");
        assert_eq!(world.read(0, 9), if at == 15 { b"h".to_vec() } else { Vec::new() });
        world.internet().peer(GUEST).queue.push_back(*byte);
        world.step(2);
    }
    assert_eq!(world.read(0, 9), b"i");
    let said = [&[5, 1, 2][..], &[1, 6], b"violet", &[6], b"secret", &[5, 1, 0, 3, 11], b"www.example", &443u16.to_be_bytes()].concat();
    assert_eq!(world.internet().peer(GUEST).received, said);
    world.send(0, b"GET");
    world.step(3);
    assert_eq!(world.internet().peer(GUEST).received, [&said[..], b"GET"].concat());
    // By address; every way it can fail, each at its step.
    let good = [5, 2, 1, 0];
    let failures: [(&[u8], u32); 8] = [
        (&[5, 255], 111), (&[4, 2], 111), (&[5, 2, 1, 9], 13), (&[5, 2, 1, 0, 5, 3, 0, 1], 101), (&[5, 2, 1, 0, 5, 4, 0, 1], 113),
        (&[5, 2, 1, 0, 5, 6, 0, 1], 110), (&[5, 2, 1, 0, 5, 77, 0, 1], 111), (&[5, 2, 1, 0, 5, 0, 0, 9], 111),
    ];
    for (answers, error) in failures {
        world.internet().greets.insert(GUEST, answers.to_vec());
        world.connect(1, SERVER, 80);
        world.step(12);
        assert_eq!(world.failed(1), Some(error), "{answers:?}");
    }
    world.internet().greets.insert(GUEST, [&good[..], &[5, 0, 0, 4], &[0; 18]].concat());
    world.connect(2, SERVER, 80);
    world.step(6);
    let last = world.internet().peer(GUEST).received.clone();
    assert_eq!(world.state(2), OPEN);
    assert_eq!(last[last.len() - 10..], [&[5, 1, 0, 1][..], &SERVER.to_be_bytes(), &80u16.to_be_bytes()].concat());
    // It stops answering at some step: five seconds.
    for cut in 0..4 {
        world.internet().greets.insert(GUEST, good[..cut].to_vec());
        world.connect(1, SERVER, 80);
        world.wait(4900);
        assert_eq!(world.state(1), CONNECTING, "{cut}");
        world.wait(400);
        assert_eq!(world.failed(1), Some(110));
    }
    // Or it hangs up.
    world.internet().greets.insert(GUEST, vec![5, 2]);
    world.connect(1, SERVER, 80);
    world.step(5);
    world.internet().peer(GUEST).ends = true;
    world.step(3);
    assert_eq!(world.failed(1), Some(111));
}
