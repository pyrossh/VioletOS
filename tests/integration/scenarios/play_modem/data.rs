//! The way of mobile packets (IPA): how the hardware is set up and what is agreed on with the
//! modem, the rings, the packets' headers, and the modem's filters.
use super::driver::Driver;
use super::modem::network::Wanted;
use super::outside::PACKETS;
use super::phone::{message, *};

/// The modem's ports: its data service, its ports, and the data path's driver.
const FORMATS: (u32, u32) = (0x7009, 25);
const PORTS: (u32, u32) = (0x700c, 26);
const SETUP: (u32, u32) = (0x700a, 27);

fn online() -> &'static Driver {
    let driver = start();
    driver.want(Wanted::On);
    until("the data path", || driver.data().ready());
    driver
}
/// A packet of UDP with so many bytes.
fn v4(bytes: usize) -> Vec<u8> {
    let all = (28 + bytes) as u16;
    let head = [&[0x45, 0][..], &all.to_be_bytes(), &[0, 1, 0, 0, 64, 17, 0, 0, 10, 0, 0, 2, 1, 1, 1, 1], &[0; 8]].concat();
    [head, (0..bytes).map(|i| 0xa0 + i as u8).collect()].concat()
}
fn v6(protocol: u8, body: &[u8]) -> Vec<u8> {
    let head = [&[0x60, 0, 0, 0][..], &(body.len() as u16).to_be_bytes(), &[protocol, 64], &[0xfe; 32]].concat();
    [&head, body].concat()
}
/// As it goes between the phone and the modem.
fn framed(connection: u8, packet: &[u8]) -> Vec<u8> {
    let padding = packet.len().wrapping_neg() % 4;
    let bytes = (packet.len() + padding) as u16;
    [&[padding as u8, connection][..], &bytes.to_be_bytes(), packet, &vec![0; padding]].concat()
}
fn arrive(piece: &[u8]) {
    assert!(PATH.with_borrow_mut(|path| path.arrive(piece, 0)));
    turn();
}
fn frames() -> Vec<Vec<u8>> {
    PATH.with_borrow_mut(|path| std::mem::take(&mut path.frames))
}
/// How many packets came, and how many were lost.
fn counts() -> [u32; 2] {
    turns(300);
    [page().ipa.rx_ok.get(), page().ipa.errors.get()]
}
fn asked((from, to): (u32, u32), id: u16) -> Vec<Vec<u8>> {
    let is = |m: &&[u8]| m[0] == 0 && m[3..5] == id.to_le_bytes();
    MODEM.with_borrow(|modem| modem.sent(from, to).into_iter().filter(is).map(<[u8]>::to_vec).collect())
}
fn pair(a: u32, b: u32) -> [u8; 8] {
    ((b as u64) << 32 | a as u64).to_le_bytes()
}

#[test]
fn the_hardware_is_set_up_for_the_modem() {
    let driver = start();
    MODEM.with_borrow_mut(|modem| modem.slow = true);
    driver.want(Wanted::On);
    until("the first answer", || page().ipa.last_qmi_err.get() == 0 && !asked(SETUP, 0x21).is_empty());
    turns(500);
    // The hardware must not have the buffers before the modem is ready: the phone would restart.
    assert!(!driver.data().ready());
    PATH.with_borrow(|path| assert_eq!((path.bells, path.modem_channels), ([0, 1, 0, 0], 0xf)));
    assert!(asked(PORTS, 0x20).is_empty() && asked(FORMATS, 0x20).is_empty());

    PATH.with_borrow(|path| {
        // Each end: packets to the modem, commands, what has no way, packets from the modem.
        let end = |number: usize, register: usize| path.now(register + number * 0x70).unwrap();
        const HEADER: u32 = 4 | 1 << 6 | 2 << 20;
        assert_eq!([0x810, 0x814, 0x818, 0x824, 0x83c, 0x840].map(|at| end(1, at)), [HEADER, 0x80b, 0xff_0000, 2 | 6 << 2, 0x806, 1 | 10 << 1]);
        assert_eq!([0x810, 0x814, 0x818, 0x824, 0x840].map(|at| end(9, at)), [HEADER | 1 << 7 | 1 << 19, 0xb, 0xff00_0000, 0, 0]);
        assert_eq!([0x820, 0x834, 0x83c, 0x840].map(|at| end(6, at)), [1 | 8 << 4, 0, 0, 0]);
        assert!([1, 6, 8, 9].iter().all(|number| end(*number, 0x82c) == 0 && end(*number, 0x808) == 0));
        // What has no way, where the modem's part of its memory is, no hashes, no interrupts.
        let whole = [(0x48, 8 << 1), (0x1e8, 0x5000 + 0x5f0), (0x148, 0), (0x14c, 0), (0x300c, 0), (0x44, 3 << 28), (0x1f0, 0xf0)];
        assert!(whole.iter().all(|(at, value)| path.now(*at) == Some(*value)));
        assert_eq!(((0x400..).step_by(0x20).take(5).chain([0x500, 0x520])).map(|at| path.now(at).unwrap()).collect::<Vec<_>>(), [0x3f03, 0x303, 0xa0a, 0x101, 0x505, 0x303, 0x3f01]);
        // Its memory: zeros, with marks between the parts.
        let memory = |at: usize| path.now(0x7000 + at);
        for mark in [0x280, 0x28c, 0x288, 0x314, 0x390, 0x424, 0x4a0, 0x5ec, 0x9f4, 0xa4c, 0x1ffc] {
            assert_eq!(memory(mark), Some(0xdead_beef), "{mark:#x}");
        }
        assert!([0x290, 0x31c, 0x3a0, 0x428, 0x4a8, 0x5f0, 0x7f0, 0x9f8, 0xa50, 0xbf0, 0x1ff8].iter().all(|at| memory(*at) == Some(0)));

        // The tables: headers, routes and filters for both kinds of packets.
        let commands = &path.commands;
        assert_eq!(commands.iter().map(|command| command.0).collect::<Vec<_>>(), [9, 7, 8, 3, 4]);
        assert_eq!(commands[0].1[1], 0x140 | (0x5000 + 0x4a8) << 12);
        for (i, (bytes, to)) in [(0x78, 0x3a0), (0x78, 0x428), (48, 0x290), (48, 0x318)].into_iter().enumerate() {
            assert_eq!(commands[i + 1].1[1], bytes << 28 | (0x5000 + to) << 40);
        }
        let [routes, filters] = [1, 3].map(|i| path.words(commands[i].1[2], if i == 1 { 0x78 } else { 48 }));
        let empty = routes[0];
        assert_eq!(path.table(empty, 1), [0]);
        assert_eq!((filters[0], &filters[1..]), (0x9b << 1, &[empty; 5][..]));
        assert!(routes.iter().enumerate().all(|(i, route)| (*route == empty) == (i != 8)));
        // Everything goes to Radio's end.
        assert_eq!(path.table(routes[8], 2), [0x20 | 9 << 16 | 1 << 47, 0]);
    });
    // The modem's driver is told where all that is.
    let whole = &asked(SETUP, 0x21)[0];
    let words: [(u8, u32); 6] = [(0x10, 3), (0x14, 0x5290), (0x15, 0x5318), (0x17, 9), (0x1f, 0x5a50), (0x20, 0x60)];
    assert!(words.iter().all(|(number, v)| value(whole, *number) == Some(&v.to_le_bytes())));
    let pairs = [(0x11, 0x54a8, 0x55e7), (0x12, 0x53a0, 7), (0x13, 0x5428, 7), (0x16, 0x5bf0, 0x140c), (0x19, 0x55f0, 0x57ef), (0x24, 0x5000, 0x20a8)];
    assert!(pairs.iter().all(|(number, a, b)| value(whole, *number) == Some(&pair(*a, *b))));
    assert_eq!(value(whole, 0x18), Some(&[0][..]));
    // It wanted to hear when this side is ready, and nothing else.
    let told = MODEM.with_borrow(|modem| modem.sent(SETUP.0, peer::DRIVER).into_iter().map(|m| (m[0], m[3])).collect::<Vec<_>>());
    assert_eq!(told, [(2, 0x20), (4, 0x22)]);

    MODEM.with_borrow_mut(|modem| modem.tell(peer::DRIVER, SETUP.0, message(0, 6, 0x35, &[(1, &[1])])));
    until("the data path", || driver.data().ready());
    PATH.with_borrow(|path| assert_eq!(path.bells, [0, 1, 1, 1]));
    let port = &asked(PORTS, 0x20)[..];
    assert_eq!((port.len(), value(&port[0], 0x11)), (1, Some(&[&[1][..], &pair(4, 1), &pair(1, 9)].concat()[..])));
    let format = &asked(FORMATS, 0x20)[..];
    let words = [(0x11, 2u32), (0x12, 5), (0x13, 5), (0x15, 1), (0x16, 2048), (0x18, 0), (0x1b, 1), (0x1c, 2048)];
    assert!(format.len() == 1 && words.iter().all(|(number, v)| value(&format[0], *number) == Some(&v.to_le_bytes())));
}

/// The hardware's supplies are refused: its registers must not be touched, or the phone stops.
#[test]
fn a_data_path_without_its_clock_is_left_alone() {
    let driver = start();
    POWER.with_borrow_mut(|power| power.refuses = vec!["ipa"]);
    driver.want(Wanted::On);
    turns(6000);
    assert!(!driver.data().ready() && !driver.send_mobile(1, &v4(5)));
    assert!(PATH.with_borrow(|path| path.puts.is_empty() && path.bells == [0; 4]));
    assert!(asked(SETUP, 0x21).is_empty() && asked(FORMATS, 0x20).is_empty());
    POWER.with_borrow_mut(|power| power.refuses.clear());
    until("the data path", || driver.data().ready());
}

/// The modem may know the data path by another name than this side does.
#[test]
fn the_modem_is_asked_for_the_end_that_it_knows() {
    let ends = |refused: u32| {
        let driver = start();
        MODEM.with_borrow_mut(|modem| modem.refused_formats = refused);
        driver.want(Wanted::On);
        until("the data path", || driver.data().ready());
        let end = |m: &Vec<u8>| value(m, 0x17).map(|value| (value[0], value[4]));
        (asked(FORMATS, 0x20).iter().map(end).collect::<Vec<_>>(), asked(FORMATS, 0x21).len())
    };
    let all = [Some((4, 1)), Some((4, 0)), Some((5, 1)), Some((5, 0)), None];
    // The last question has none, and is answered.
    assert_eq!(ends(4), (all.to_vec(), 0));
}
#[test]
fn the_modem_is_asked_for_what_it_has() {
    let driver = start();
    MODEM.with_borrow_mut(|modem| modem.refused_formats = 5);
    driver.want(Wanted::On);
    until("the data path", || driver.data().ready());
    assert_eq!((asked(FORMATS, 0x20).len(), asked(FORMATS, 0x21).len()), (5, 1));
    assert_eq!(value(&asked(FORMATS, 0x21)[0], 0x10), Some(&pair(4, 1)[..]));
}
#[test]
fn the_modem_is_asked_again_a_little_later() {
    let driver = start();
    MODEM.with_borrow_mut(|modem| modem.refused_formats = 6);
    driver.want(Wanted::On);
    until("the last question", || !asked(FORMATS, 0x21).is_empty());
    turns(40);
    assert_eq!(asked(FORMATS, 0x20).len(), 5);
    turns(40);
    assert!(driver.data().ready());
    let formats = asked(FORMATS, 0x20);
    assert_eq!((formats.len(), asked(FORMATS, 0x21).len()), (6, 1));
    assert_eq!(value(&formats[5], 0x17), Some(&pair(4, 1)[..]));
    assert_eq!(page().ipa.last_qmi_err.get(), 0x46 << 16);
}

#[test]
fn packets_and_their_headers() {
    let driver = online();
    // 33 bytes need three more, 52 none. Connection 0 is the usual one.
    let (short, long) = (v4(5), v6(17, &[7; 12]));
    assert!(driver.send_mobile(7, &short) && driver.send_mobile(0, &long));
    turns(3);
    assert_eq!(frames(), [[&[3, 7, 0, 36], &short[..], &[0; 3]].concat(), [&[0, 1, 0, 52], &long[..]].concat()]);
    // Not a packet, or not there to its end.
    let mut wrong = vec![vec![], short[..19].to_vec(), short[..32].to_vec(), long[..51].to_vec(), long[..39].to_vec()];
    for (at, byte) in [(0, 5), (0, 0x44), (0, 0x4f), (3, 19)] {
        let mut packet = short.clone();
        packet[at] = byte;
        wrong.push(packet);
    }
    assert!(wrong.iter().all(|packet| !driver.send_mobile(1, packet)));
    assert!(!driver.send_mobile(1, &v4(2048 - 28)), "longer than a buffer");
    assert!(driver.send_mobile(1, &v4(2048 - 28 - 4)));

    arrive(&framed(5, &short));
    arrive(&framed(6, &long));
    assert_eq!(PACKETS.take(), [(5, short.clone()), (6, long.clone())]);
    assert_eq!(counts(), [2, 0]);
    // One packet to a piece was agreed on. The others are broken.
    let change = |at: usize, byte: u8| {
        let mut frame = framed(5, &short);
        frame[at] = byte;
        frame
    };
    let two = [framed(5, &short), framed(6, &long)].concat();
    let broken = [two, change(0, 40), change(0, 0x43), change(3, 0), change(3, 37), change(4, 0), vec![0; 3], vec![], vec![0; 2049]];
    broken.iter().for_each(|piece| arrive(piece));
    assert_eq!((PACKETS.take(), counts()), (vec![], [2, broken.len() as u32]));
    arrive(&framed(5, &short));
    assert_eq!(PACKETS.take().len(), 1);
}
#[test]
fn several_packets_in_one_piece() {
    let driver = start();
    MODEM.with_borrow_mut(|modem| modem.together = 4);
    driver.want(Wanted::On);
    until("the data path", || driver.data().ready());
    let packets = [v4(5), v6(17, &[7; 12]), v4(1), v4(2)];
    let four = (1..).zip(&packets).map(|(i, packet)| framed(i, packet)).collect::<Vec<_>>().concat();
    arrive(&four);
    let came: Vec<(u8, Vec<u8>)> = (1..).zip(packets).collect();
    assert_eq!((PACKETS.take(), counts()), (came.clone(), [4, 0]));
    // A fifth, and one that breaks off after the first.
    arrive(&[&four[..], &framed(5, &v4(9))].concat());
    assert_eq!((PACKETS.take(), counts()), (came.clone(), [8, 1]));
    arrive(&four[..70]);
    assert_eq!((PACKETS.take(), counts()), (came[..1].to_vec(), [9, 2]));
}

/// The modem has no room for more packets, and later has some again. It hears that that was heard.
#[test]
fn the_modem_stops_the_packets() {
    let driver = online();
    let command = |what: u8, kind: u8| [&[0x80, 4, 0, 16, what, kind, 2, 0, 0, 0, 0, 99, 0, 0], &[0, 1, 0xde, 0xad, 0xbe, 0xef][..]].concat();
    arrive(&command(1, 0));
    assert!(!driver.send_mobile(4, &v4(5)));
    turns(3);
    assert_eq!(frames(), [[&[0x80, 4, 0, 16, 1, 1, 0, 0, 0, 0, 0, 99, 0, 0], &[0, 1, 0xde, 0xad, 0xbe, 0xef][..]].concat()]);
    // An answer to something, and a question that this side does not know.
    arrive(&command(2, 1));
    assert!(!driver.send_mobile(4, &v4(5)) && frames().is_empty());
    arrive(&command(9, 0));
    assert!(!driver.send_mobile(4, &v4(5)));
    arrive(&command(2, 0));
    assert!(driver.send_mobile(4, &v4(5)));
    turns(3);
    assert_eq!(frames().iter().map(|frame| (frame[0], frame[4])).collect::<Vec<_>>(), [(0x80, 9), (0x80, 2), (3, 0x45)]);
    // One that is too short.
    let [came, lost] = counts();
    arrive(&[0x80, 4, 0, 12, 1, 0, 2, 0, 0, 0, 0, 99, 0, 0, 0, 1]);
    assert_eq!((counts(), driver.send_mobile(4, &v4(5))), ([came, lost + 1], true));
}

#[test]
fn the_rings_go_round() {
    let driver = online();
    let numbered = |i: u16| v6(17, &[&[0; 8][..], &i.to_be_bytes()].concat());
    PATH.with_borrow_mut(|path| path.holds = true);
    // One buffer stays free.
    assert!((0..87).all(|i| driver.send_mobile(1, &numbered(i))) && driver.data().busy());
    assert!(!driver.send_mobile(1, &numbered(87)));
    turns(3);
    assert!(!driver.send_mobile(1, &numbered(87)));
    PATH.with_borrow_mut(|path| path.holds = false);
    turns(3);
    assert!(!driver.data().busy());
    for i in 87..400 {
        assert!(driver.send_mobile(1, &numbered(i)));
        if i % 30 == 0 {
            turns(2);
        }
    }
    turns(2);
    assert!(frames() == (0..400).map(|i| framed(1, &numbered(i))).collect::<Vec<_>>());

    // One after another, and then as many at once as there are buffers.
    for i in 0..200 {
        arrive(&framed(1, &numbered(i)));
    }
    for i in 200..500 {
        while !PATH.with_borrow_mut(|path| path.arrive(&framed(1, &numbered(i)), 0)) {
            turn();
        }
    }
    turns(3);
    assert!(PACKETS.take() == (0..500).map(|i| (1, numbered(i))).collect::<Vec<_>>());
    assert_eq!(counts(), [500, 0]);
    // The hardware went past two buffers.
    assert!(PATH.with_borrow_mut(|path| path.arrive(&framed(1, &numbered(7)), 2)));
    turns(2);
    assert_eq!((PACKETS.take(), counts()), (vec![(1, numbered(7))], [501, 2]));
    // What has no way goes nowhere, and its buffers go back.
    for _ in 0..50 {
        assert!(PATH.with_borrow_mut(|path| path.stray(&[9; 16])));
        turn();
    }
    assert_eq!((PACKETS.take(), counts(), page().ipa.gsi_rx_diag.get() >> 16 & 0xff), (vec![], [501, 2], 50));
}

/// The hardware is told once of many packets that follow each other.
#[test]
fn packets_that_go_together() {
    let driver = online();
    let data = driver.data();
    let bells = || PATH.with_borrow(|path| path.bells[0]);
    let before = bells();
    data.together(true);
    assert!((0..15).all(|_| driver.send_mobile(1, &v4(9))));
    assert_eq!(bells(), before);
    assert!(driver.send_mobile(1, &v4(9)));
    assert_eq!(bells(), before + 1);
    assert!((0..4).all(|_| driver.send_mobile(1, &v4(9))));
    assert_eq!(bells(), before + 1);
    data.together(false);
    assert_eq!(bells(), before + 2);
    turns(2);
    assert!(!data.busy());

    // Its clock goes in between: it is not told before it is back.
    data.together(true);
    assert!(driver.send_mobile(1, &v4(9)));
    driver.want(Wanted::Off);
    until("no clock", || !PATH.with_borrow(|path| path.clock));
    let before = bells();
    data.together(false);
    turns(100);
    assert_eq!(bells(), before);
    driver.want(Wanted::On);
    until("the clock", || data.ready());
    turns(3);
    assert!(!data.busy() && frames().len() == 21);
}

/// The modem says which packets go which way.
#[test]
fn the_modems_filters() {
    let _ = online();
    let filter = |version: u32, id: u32, routes: u8, tests: &[(usize, &[u8])]| {
        let mut all = [0; 150 + 14];
        tests.iter().for_each(|(at, bytes)| all[*at..at + bytes.len()].copy_from_slice(bytes));
        // The routes of this number.
        (all[154], all[155]) = (1, routes);
        [&version.to_le_bytes()[..], &all, &id.to_le_bytes(), &[1]].concat()
    };
    // Every packet; and those of UDP, of a class, to an address, on a connection.
    let word = |at: u8, value: u32, mask: u32| [&[at][..], &value.to_le_bytes(), &mask.to_le_bytes()].concat();
    let [address, connection] = [word(12, 0x0a00_0002, !0), word(0, 0x1_0000, 0xff_0000)];
    let tests: [(usize, &[u8]); 5] = [(0, &[3, 0]), (2, &[1, 0x10, 1, 17]), (17, &[1]), (18, &address), (139, &[1])];
    let tests = [&tests[..], &[(140, &connection[..])]].concat();
    let list = [vec![2], filter(0, 17, 2, &[]), filter(1, 18, 4, &tests)].concat();
    let before = PATH.with_borrow(|path| path.commands.len());
    let ask = |list: &[u8]| {
        MODEM.with_borrow_mut(|modem| modem.tell(peer::DRIVER, SETUP.0, message(0, 21, 0x23, &[(0x15, list), (0x11, &1u32.to_le_bytes())])));
        turns(5);
    };
    ask(&list);
    PATH.with_borrow(|path| {
        // The place of each table, and then the hardware reads them again.
        let commands = &path.commands[before..];
        assert_eq!(commands.iter().map(|command| command.0).collect::<Vec<_>>(), [0x13, 0x13, 0xc]);
        assert_eq!([0, 1].map(|i| commands[i].1[0]), [0x290 + 16, 0x318 + 16].map(|to| 8 << 16 | (0x5000 + to) << 32));
        assert_eq!(commands[2].1[..2], [0x14c << 16 | 0x11 << 32, 0x11]);
        let [first, second] = [0, 1].map(|i| path.table(path.words(commands[i].1[1], 8)[0], 7));
        assert_eq!(first, [0x20 | 2 << 21 | 1 << 26 | 17 << 32, 0, 0, 0, 0, 0, 0]);
        let looks = u64::from_le_bytes([0x10, 17, 12, 0, 0, 0, 0, 0]);
        let head = 0x63 | 4 << 21 | 1 << 26 | 18 << 32;
        assert_eq!(second, [head, looks, 0x0a00_0002_ffff_ffff, 0x0001_0000_00ff_0000, 0, 0, 0]);
    });
    // The modem hears the numbers they have here, as an answer and by itself.
    let [handles, ids] = [[&[2][..], &pair(0, 1), &pair(0, 2)].concat(), [&[2][..], &pair(17, 18)].concat()];
    let answer = MODEM.with_borrow(|modem| modem.sent(SETUP.0, peer::DRIVER).last().unwrap().to_vec());
    assert_eq!((answer[0], answer[3], value(&answer, 0x10), value(&answer, 0x11)), (2, 0x23, Some(&handles[..]), Some(&ids[..])));
    let notice = &asked(SETUP, 0x24)[0];
    assert_eq!([1, 2, 3, 0x17].map(|number| value(notice, number).unwrap()), [&[1, 0, 0, 0], &[0; 2][..], &handles, &ids]);
    // More of them than the list has: none are taken.
    ask(&[&[3], &list[1..]].concat());
    PATH.with_borrow(|path| assert_eq!(path.commands.len(), before + 3));
    // Those of the next message have the next numbers, and nothing stays behind a shorter list.
    ask(&[vec![2], filter(0, 19, 3, &[]), filter(0, 20, 3, &[])].concat());
    ask(&[vec![1], filter(0, 21, 3, &[])].concat());
    assert_eq!(value(&asked(SETUP, 0x24)[2], 3), Some(&[&[1][..], &pair(0, 5)].concat()[..]));
    PATH.with_borrow(|path| {
        let last = &path.commands[path.commands.len() - 2];
        assert_eq!(path.table(path.words(last.1[1], 8)[0], 6), [0x20 | 3 << 21 | 1 << 26 | 21 << 32, 0, 0, 0, 0, 0]);
    });
}

/// USB shows how long packets take, and how many came twice.
#[test]
fn how_long_packets_take() {
    let driver = online();
    PATH.with_borrow_mut(|path| path.holds = true);
    assert!(driver.send_mobile(1, &v4(9)));
    turns(46);
    PATH.with_borrow_mut(|path| path.holds = false);
    turn();
    assert_eq!(last(), ("ipa: c=47000u r=0m g=1m n=1 rt=0/0 p0".into(), 47000 << 48 | 1));
    let segment = |ports: [u16; 2], flags: u8, bytes: &[u8]| {
        let ports = ports.map(u16::to_be_bytes).concat();
        v6(6, &[&ports[..], &[0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0, 0x50, flags, 0, 0, 0, 0, 0, 0], bytes].concat())
    };
    // An answer without anything in it does not count, the same four bytes twice do.
    let [ack, data] = [segment([51000, 443], 0x10, &[]), segment([51000, 443], 0x18, &[1; 4])];
    assert!([&ack, &ack, &data, &data].iter().all(|packet| driver.send_mobile(1, packet)));
    turn();
    arrive(&framed(1, &segment([443, 51000], 0x18, &[2; 4])));
    assert_eq!(last(), ("ipa: c=1000u r=49m g=1m n=5 rt=1/0 p443".into(), 1000 << 48 | 1 << 32 | 49 << 16 | 1));
    arrive(&framed(1, &segment([443, 51000], 0x18, &[2; 4])));
    assert!(driver.send_mobile(1, &ack));
    arrive(&framed(1, &segment([443, 51000], 0x10, &[])));
    assert_eq!(last().0, "ipa: c=1000u r=1m g=1m n=1 rt=1/1 p443");
}
