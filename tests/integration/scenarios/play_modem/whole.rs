//! The whole driver in a phone: from the start of the modem to its end.
use super::modem::network::{State, Wanted};
use super::outside::{exchange::STATION, NETWORKS, PACKETS, SEED, SPENT};
use super::phone::chip::{beacon, OWN};
use super::phone::network::{Card, ACCESS, CARD, CONNECTIONS, DEVICE};
use super::phone::*;
use super::scan::passive_scan::AccessPoint;
use super::wifi::State as Link;
use super::{handoff, hex, machine};
use crate::radio::handshake::{access_point::RSN, authenticator::Authenticator};

const HOME: [u8; 6] = [0x10, 0x20, 0x30, 0x40, 0x50, 1];
const CAFE: [u8; 6] = [0x10, 0x20, 0x30, 0x40, 0x50, 2];
const SOMEBODY: [u8; 6] = [6, 5, 4, 3, 2, 1];
const EVERYBODY: [u8; 6] = [0xff; 6];

fn networks() {
    CHIP.with_borrow_mut(|chip| (chip.air, chip.secret) = (vec![beacon(HOME, "Home", 36, true), beacon(CAFE, "Cafe", 6, false)], [7; 32]));
}
fn network(name: &str) -> AccessPoint {
    let found = NETWORKS.with_borrow(|all| all.aps[..all.ap_count].iter().find(|ap| &ap.ssid[..ap.ssid_len] == name.as_bytes()).copied());
    found.unwrap_or_else(|| panic!("no network {name}"))
}
fn look() {
    driver().look(true);
    until("networks", || driver().look(false) == Some(true));
}
/// Every command since the last time, by its number.
fn commands() -> Vec<u32> {
    CHIP.with_borrow_mut(|chip| std::mem::take(&mut chip.commands)).into_iter().map(|command| command.0).collect()
}
/// The next packet from Wi-Fi's network.
fn take() -> Option<Vec<u8>> {
    let mut packet = [0; 1518];
    let bytes = driver().take(&mut packet)?;
    (bytes > 0).then(|| packet[..bytes].to_vec())
}
pub fn joined(name: &str) {
    start_wifi();
    networks();
    look();
    assert!(driver().join(&network(name), &[7; 32]));
    until("a link", || driver().state() == Link::Up);
}

#[test]
fn the_modem_hears_of_this_side_and_starts_wifi() {
    let driver = start_wifi();
    assert_eq!(SEED.get(), core::array::from_fn(|i| i as u8 + 1));
    assert!(page().seed.iter().all(|byte| byte.get() == 0), "the seed stays nowhere else");
    // The five services of this side, in the order in which the modem needs them.
    let services = MODEM.with_borrow(|modem| {
        let news = modem.said.iter().filter(|packet| packet.kind == 4);
        news.map(|packet| [4, 8, 12, 16].map(|i| u32::from_le_bytes(packet.body[i..i + 4].try_into().unwrap()))).collect::<Vec<_>>()
    });
    assert_eq!(services, [[64, 0x101, 1, 64], [0x31, 0x101, 1, 0x700a], [4096, 1, 1, 4096], [52, 0x101, 1, 52], [14, 1, 1, 14]]);

    // Wi-Fi's radio gets its supplies before anything else.
    let rails = [(8, 704_000), (16, 1_800_000), (17, 1_304_000), (23, 3_200_000), (4, 880_000), (18, 1_232_000)];
    POWER.with_borrow(|power| {
        let votes: Vec<_> = power.votes.iter().filter(|vote| vote.what == "ldoa").map(|vote| (vote.number, vote.value)).collect();
        assert_eq!((votes, power.opened), (rails.to_vec(), 1));
    });
    // Its program got the country's rules, then the board's numbers, each whole and in pieces.
    MODEM.with_borrow(|modem| {
        let mut files = [Vec::<u8>::new(), vec![]];
        for piece in modem.sent(0x7002, 29).into_iter().filter(|m| m[3] == 0x25) {
            let which = (value(piece, 0x15).unwrap() == [0]) as usize;
            let whole = u32::from_le_bytes(value(piece, 0x11).unwrap().try_into().unwrap());
            files[which].extend(&value(piece, 0x13).unwrap()[2..]);
            assert_eq!((files[which].len() == whole as usize) as u8, value(piece, 0x14).unwrap()[0], "the last piece");
        }
        assert!(files == [pattern(3, COUNTRY), pattern(2, BOARD)]);
    });
    assert_eq!((driver.own(), driver.available()), (OWN, true));
    assert!(machine::rings(12) > 0 && machine::rings(14) > 0);
}

#[test]
fn the_phone_looks_for_networks_and_joins_one_with_a_password() {
    let driver = start_wifi();
    networks();
    commands();
    look();
    assert_eq!(commands(), [0x3003, 0x5001, 0x3001]);
    let home = network("Home");
    assert_eq!((home.bssid, home.channel, home.rssi, home.open, network("Cafe").open), (HOME, 36, -50, false, true));
    assert_eq!((page().wifi.scan_ok.get(), page().wifi.beacons.get()), (1, 2));

    assert!(driver.join(&home, &[7; 32]) && !driver.join(&home, &[7; 32]), "one at a time");
    assert_eq!((driver.state(), driver.send(&[0; 60]), take()), (Link::Joins, false, None));
    until("a link", || driver.state() == Link::Up);
    // The channel, the access point, two questions, what was agreed, and that it is up. Then two
    // keys, and that anything may go. Then it may stay.
    until("it stays", || CHIP.with_borrow(|chip| chip.commands.last().unwrap().0 == 0x1c005));
    assert_eq!(commands(), [0x5003, 0x6001, 0x7008, 0x7008, 0x6005, 0x5005, 0x5009, 0x5009, 0x6004, 0x1c005]);
    let keys = |what: fn(&Authenticator) -> bool| CHIP.with_borrow(|chip| what(chip.agree.as_ref().unwrap()));
    assert!(keys(|agree| agree.done && agree.elements == RSN), "both have the keys");
    assert_eq!((page().wifi.eapol_ok.get(), page().wifi.keepalive_interval.get()), (1, 30));

    // A packet goes: the frame has the network's addresses, and is marked for encryption.
    let packet = [&SOMEBODY[..], &OWN, &[8, 0], b"to somebody"].concat();
    assert!(driver.send(&packet));
    turns(3);
    let frame = CHIP.with_borrow(|chip| chip.sent.last().unwrap().clone());
    assert_eq!(frame[..24], [&[8, 0x41, 0, 0][..], &HOME, &OWN, &SOMEBODY, &[0, 0]].concat());
    assert_eq!(&frame[24..], [&hex("aaaa03 000000 0800")[..], b"to somebody"].concat());
    assert_eq!((page().wifi.tx_submitted.get(), page().wifi.tx_slots.get()), (3, 0));
    // Packets come, for this phone and for everybody. What is for somebody else does not.
    CHIP.with_borrow_mut(|chip| {
        chip.arrive(OWN, SOMEBODY, 0x0800, b"for me, or so they say");
        chip.arrive(SOMEBODY, SOMEBODY, 0x0800, b"for somebody else, really");
        chip.arrive(EVERYBODY, SOMEBODY, 0x0806, b"for all who are here now");
    });
    turns(3);
    assert!(driver.ready() || page().wifi.rx_delivered.get() == 2);
    assert_eq!(take().unwrap(), [&OWN[..], &SOMEBODY, &[8, 0], b"for me, or so they say"].concat());
    assert_eq!(take().unwrap(), [&EVERYBODY[..], &SOMEBODY, &[8, 6], b"for all who are here now"].concat());
    assert_eq!(take(), None);
    assert_eq!(page().wifi.rx_wpa2_ccmp_confirmed.get(), 2);
    // One without the network's keys is not from there.
    CHIP.with_borrow_mut(|chip| chip.arrive_in_clear(OWN, SOMEBODY, 0x0800, b"from nobody that has keys"));
    turns(3);
    assert_eq!((take(), page().wifi.rx_wpa2_rejected.get()), (None, 1));

    // The access point has a new key for everybody.
    CHIP.with_borrow_mut(|chip| {
        let agree = chip.agree.as_mut().unwrap();
        (agree.group, agree.done) = ((2, [0xcc; 16]), false);
        chip.key_packet(Authenticator::new_group);
    });
    until("a new key", || page().wifi.gtk_install_seen.get() == 1 && keys(|agree| agree.done));
    assert_eq!((commands(), page().wifi_rekeys.get(), driver.state()), (vec![0x5009], 1, Link::Up));

    // The phone looks around while it has a network, and then leaves it.
    look();
    assert_eq!((commands(), driver.state(), network("Cafe").bssid), (vec![0x3001], Link::Up, CAFE));
    until("it is gone", || driver.leave());
    assert_eq!((commands(), driver.state()), (vec![0x5007, 0x6002, 0x5006], Link::Joins));
    assert!(STATION.with_borrow(|station| station.is_none()));
    assert!(driver.leave() && !driver.send(&packet));
    CHIP.with_borrow_mut(|chip| chip.secret = [8; 32]);
    assert!(driver.join(&home, &[8; 32]));
    until("a link again", || driver.state() == Link::Up);
}

#[test]
fn a_network_without_a_password_needs_no_keys() {
    joined("Cafe");
    assert!(STATION.with_borrow(|station| station.is_none()));
    assert_eq!(page().wifi.eapol_ok.get(), 0);
    assert!(driver().send(&[&SOMEBODY[..], &OWN, &[8, 0], &[1; 40]].concat()));
    CHIP.with_borrow_mut(|chip| chip.arrive(OWN, SOMEBODY, 0x0800, b"hello, it is all in the clear"));
    turns(3);
    assert_eq!(CHIP.with_borrow(|chip| chip.sent[0][..2].to_vec()), [8, 1], "not marked");
    assert_eq!(&take().unwrap()[14..], b"hello, it is all in the clear");
}

#[test]
fn many_packets_at_once_find_their_places_and_the_rest_is_counted() {
    joined("Home");
    // 32 wait at most. The buffers go back all the same: 40 at a time, more than there are.
    for round in 0..10u8 {
        CHIP.with_borrow_mut(|chip| (0..40u8).for_each(|i| chip.arrive(OWN, SOMEBODY, 0x0800, &[round, i].repeat(100))));
        act();
        driver().poll();
        for i in 0..32 {
            assert_eq!(take().unwrap()[14..16], [round, i]);
        }
        assert_eq!(take(), None);
    }
    assert_eq!((page().wifi.rx_queue_full.get(), page().wifi.rx_delivered.get()), (80, 320));
    // 16 frames may go. The program says when it is done with one.
    let packet = [&SOMEBODY[..], &OWN, &[8, 0], &[3; 1500]].concat();
    let before = CHIP.with_borrow(|chip| chip.sent.len());
    assert_eq!((0..20).filter(|_| driver().send(&packet)).count(), 14, "two places in the pipe stay free");
    assert_eq!(page().wifi.tx_busy.get(), 6);
    turns(20);
    assert_eq!((CHIP.with_borrow(|chip| chip.sent.len()) - before, page().wifi.tx_slots.get()), (14, 0));
    assert!(!driver().send(&[&packet[..], &[0; 5]].concat()), "longer than Ethernet's");
}

#[test]
fn a_link_ends_in_many_ways() {
    // The access point sends the phone away.
    joined("Home");
    CHIP.with_borrow_mut(|chip| chip.disconnect(5));
    until("lost", || driver().state() == Link::Lost);
    assert_eq!((page().wifi.peer_disconnect.get(), page().wifi.link_lost.get(), page().wifi_reason.get()), (1, 1, 5));
    until("left", || driver().leave());
    // It does not answer any more.
    look();
    assert!(driver().join(&network("Home"), &[7; 32]));
    until("a link", || driver().state() == Link::Up);
    CHIP.with_borrow_mut(|chip| chip.deaf = true);
    for _ in 0..16 {
        assert_eq!(driver().state(), Link::Up);
        assert!(driver().send(&[1; 60]));
        turns(3);
    }
    assert_eq!((driver().state(), page().wifi.tx_no_ack.get()), (Link::Lost, 16));
    until("left", || driver().leave());
    CHIP.with_borrow_mut(|chip| chip.deaf = false);
    // It does not let the phone in.
    CHIP.with_borrow_mut(|chip| chip.refuses = true);
    assert!(driver().join(&network("Home"), &[7; 32]));
    until("refused", || driver().state() == Link::Lost);
    assert_eq!(page().wifi.assoc_fail.get(), 1);
    until("left", || driver().leave());
    CHIP.with_borrow_mut(|chip| chip.refuses = false);
    // It never begins with the keys.
    CHIP.with_borrow_mut(|chip| chip.silent = true);
    assert!(driver().join(&network("Home"), &[7; 32]));
    until("no keys", || driver().state() == Link::NoKeys);
    assert_eq!(page().wifi.eapol_fail.get(), 1);
    // Three times the first packet, and never the third: it does not know the same password.
    until("left", || driver().leave());
    assert!(driver().join(&network("Home"), &[7; 32]));
    for _ in 0..3 {
        turns(100);
        CHIP.with_borrow_mut(|chip| chip.key_packet(Authenticator::first));
    }
    until("wrong", || driver().state() != Link::Joins);
    assert_eq!(driver().state(), Link::WrongKey);
}

/// A program that does not say when it stopped may still read the phone's frames: they stay as
/// they are until it does.
#[test]
fn leaving_waits_for_the_program() {
    joined("Home");
    CHIP.with_borrow_mut(|chip| chip.ignores = vec![0x5006]);
    (0..3000).for_each(|_| {
        assert!(!driver().leave());
        turn();
    });
    assert_eq!(page().wifi_stop_failures.get(), 1);
    CHIP.with_borrow_mut(|chip| chip.happened(0x5002, &[vec![4, 0, 41, 0, 0, 0, 0, 0]]));
    until("left", || driver().leave());
}

#[test]
fn mobile_data_goes_on_and_off() {
    let driver = start();
    // As long as nobody says anything it only looks, and changes nothing.
    until("the card", || driver.status().imsi.get() == b"310260123456789");
    turns(5000);
    MODEM.with_borrow(|modem| {
        let never = [(DEVICE, 0x2e), (ACCESS, 0x33), (CONNECTIONS[0], 0x20), (CONNECTIONS[1], 0x20)];
        assert!(never.iter().all(|(port, id)| modem.network.count(*port, *id, None) == 0));
    });
    assert_eq!((driver.status().state, page().cell.state.get()), (State::Looking, State::Looking as u32));
    assert!(!POWER.with_borrow(|power| power.data_path()));

    driver.want(Wanted::On);
    until("both families", || driver.status().v4.address != 0 && driver.status().v6.prefix == 64);
    until("the data path", || driver.data().ready());
    let status = driver.status();
    assert_eq!((status.state, status.mode, status.up, status.mtu, status.v4.address), (State::Online, 0, 3, 1420, 0x0a2b_0c01));
    // Its supplies, and the modem hears that it runs.
    POWER.with_borrow(|power| {
        assert_eq!((power.now("ipa", 0), power.now("clk2", 0), power.now("bslv", 24)), (Some(100_000), Some(200_000), Some(100_000_000)));
    });
    assert_eq!(peer::signal_of_radio(1), 3);
    PATH.with_borrow(|path| assert_eq!(path.modem_channels, 0xf));
    let shown = &page().ipa;
    assert_eq!((shown.magic.get(), shown.state.get(), shown.gsi_ready.get()), (handoff::IPA, 4, 1));

    // Packets go to the modem with its header, and come from it.
    let packet = [&hex("45000019 0001 0000 40 11 0000 0a2b0c01 08080808")[..], b"hello"].concat();
    assert!(driver.send_mobile(1, &packet));
    assert!(driver.data().busy());
    turns(3);
    assert!(!driver.data().busy());
    assert_eq!(PATH.with_borrow(|path| path.frames.clone()), [[&[3, 1, 0, 28][..], &packet, &[0; 3]].concat()]);
    let frame = [&[0, 1, 0, 28][..], &hex("4500001c 0001 0000 40 11 0000 08080808 0a2b0c01"), b"answers!"].concat();
    assert!(PATH.with_borrow_mut(|path| path.arrive(&frame, 0)));
    turns(2);
    assert_eq!(PACKETS.take(), [(1, frame[4..].to_vec())]);
    assert_eq!((shown.tx_ok.get(), page().cell.wds_up.get()), (1, 3));
    // Nothing goes once the day's data is used up.
    SPENT.set(true);
    assert!(!driver.send_mobile(1, &packet));
    SPENT.set(false);

    // Off: the modem hears it, and the data path's clock goes.
    driver.want(Wanted::Off);
    until("it is off", || driver.status().up == 0 && !POWER.with_borrow(|power| power.data_path()));
    assert_eq!((peer::signal_of_radio(1), driver.status().state, driver.send_mobile(1, &packet)), (1, State::Idle, false));
    driver.want(Wanted::On);
    until("both again", || driver.status().up == 3 && driver.data().ready());
    assert!(driver.send_mobile(2, &packet));
}

#[test]
fn a_card_with_a_pin_waits_for_it() {
    let driver = start();
    MODEM.with_borrow_mut(|modem| modem.network.card = Card::Locked);
    driver.want(Wanted::On);
    until("the question", || driver.status().state == State::Pin);
    turns(5000);
    assert_eq!(MODEM.with_borrow(|modem| modem.network.count(CARD, 0x26, None)), 0);
    driver.pin(b"1234");
    until("a connection", || driver.status().state == State::Online);
    assert_eq!(MODEM.with_borrow(|modem| modem.network.count(CARD, 0x26, None)), 1);
}

#[test]
fn the_modem_stops_and_says_why() {
    joined("Home");
    driver().want(Wanted::On);
    until("mobile data", || driver().status().up == 3 && driver().data().ready());
    let line = "dog_hb.c:266:Task starvation: diag, triage with owner(s) CNPDMS";
    let report = "Header\r\nEF: err_fatal   in\tdog_hb.c\n Registers:\n R0  0x1234\nStackDump\n 0x1 0x2";
    peer::last_words(line, report);
    peer::signal(0, 1);
    MODEM.with_borrow_mut(|modem| modem.dead = true);
    until("it is heard", || !driver().available());
    // From now on nobody touches the registers of the data path, nor speaks to the modem.
    let said = MODEM.with_borrow(|modem| modem.said.len());
    assert_eq!((driver().state(), driver().status().state, driver().data().ready()), (Link::Lost, State::Failed, false));
    assert!(!driver().send_mobile(1, &[0x45; 20]) && !driver().send(&[0; 60]) && !driver().join(&network("Home"), &[7; 32]));
    turns(1000);
    assert_eq!(MODEM.with_borrow(|modem| modem.said.len()), said);
    assert!(!PATH.with_borrow(|path| path.clock));

    let crash = &page().crash;
    assert_eq!((crash.magic.get(), crash.smem611_len.get()), (handoff::CRASH, report.len() as u32 + 1));
    assert_eq!(text(&crash.smem421), line);
    assert_eq!(text(&crash.smem611), "EF: err_fatal in dog_hb.c | Registers: R0 0x1234 | StackDump 0x1 0x2");
    assert_eq!(text(&page().cell.crash_reason), line);
    // It is the last note, whatever happens after it.
    assert_eq!(last(), (format!("CRASH: {line}")[..63].to_string(), 0x421));
    until("left", || driver().leave());
    assert_eq!(driver().look(true), None);
    assert_eq!(page().wifi.transport_lost.get(), 1);
}

/// Radio alone started again: the power processor still has the channel of the Radio before, and
/// opening it a second time stops the whole phone.
#[test]
fn a_radio_that_started_again_leaves_the_others_alone() {
    load();
    page().ready.set(handoff::LEFT);
    let driver = driver();
    assert!(!driver.prepare() && !driver.start());
    driver.want(Wanted::On);
    turns(3000);
    assert!(!driver.available() && !driver.headphones(true) && !driver.join(&AccessPoint::default(), &[0; 32]));
    assert_eq!((driver.look(true), driver.take(&mut [0; 1518])), (None, None));
    assert!(driver.leave());
    POWER.with_borrow(|power| assert_eq!((power.opened, power.votes.len()), (0, 0)));
    assert!(MODEM.with_borrow(|modem| modem.said.is_empty()));
    assert_eq!([0, 4, 8, 12].map(|i| machine::rings(i)), [0; 4]);
}

#[test]
fn a_modem_that_says_nothing_is_no_modem() {
    load();
    MODEM.with_borrow_mut(|modem| modem.dead = true);
    let begin = machine::ticks();
    assert!(driver().prepare() && !driver().start());
    assert!((machine::ticks() - begin) / machine::frequency() < 10);
    turns(100);
    assert!(!driver().available());
}

/// The files that the loader did not leave, and a list of them that makes no sense.
#[test]
fn a_radio_without_its_firmware_does_not_start() {
    for (blob, at, bytes) in [(0, 0, 0), (1, 0x80_0000, 4), (2, 4, 0x80_0000), (3, u32::MAX, 1)] {
        load();
        page().blobs[blob][0].set(at);
        page().blobs[blob][1].set(bytes);
        assert!(!driver().prepare(), "{blob}");
    }
    for (file, bytes) in [(0, 0), (1, 0x28_0001), (2, 0x2_0001)] {
        load();
        page().efs_bytes[file].set(bytes);
        assert!(!driver().prepare(), "{file}");
    }
}
