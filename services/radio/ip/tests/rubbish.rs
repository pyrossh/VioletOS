//! Whatever a network, the VPN's app or another app writes, Radio goes on: nothing here may
//! panic, and afterwards an ordinary connection still works.
use super::ip::cellular::Bearer;
use super::ip::clat::Prefix;
use super::ip::page;
use super::ip::{Outside, PLAY, PURE};
use super::world::*;

const OWN6: [u8; 16] = [0x20, 1, 0xd, 0xb8, 0, 0x64, 0, 1, 0, 0, 0, 0, 0, 0, 0, 5];
const KNOWN: Prefix = Prefix { bits: 96, bytes: [0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] };

fn number(world: &World) -> usize {
    let mut bytes = [0; 8];
    world.air.random(&mut bytes);
    usize::from_le_bytes(bytes)
}
/// Change a few bytes, or the length; and make the checksums good again now and then, so that it
/// gets past them.
fn spoil(world: &World, bytes: &mut Vec<u8>, head: usize) {
    for _ in 0..number(world) % 4 {
        let at = number(world) % bytes.len().min(80);
        bytes[at] = [0, 1, 0x7f, 0x80, 0xff, number(world) as u8][number(world) % 6];
    }
    if number(world) % 8 == 0 {
        bytes.truncate(1 + number(world) % bytes.len());
    }
    if number(world) % 2 == 0 && bytes.len() >= head + 20 && bytes[head] >> 4 == 4 {
        let words = usize::from(bytes[head] & 15) * 4;
        if words >= 20 && bytes.len() >= head + words {
            bytes[head + 10..head + 12].fill(0);
            let mut sum: u32 = bytes[head..head + words].chunks(2).map(|two| u32::from(two[0]) << 8 | u32::from(two[1])).sum();
            sum = (sum & 0xffff) + (sum >> 16);
            sum = (sum & 0xffff) + (sum >> 16);
            bytes[head + 10..head + 12].copy_from_slice(&(!sum as u16).to_be_bytes());
        }
    }
}
/// What apps do, right and wrong.
fn meddle(world: &mut World) {
    let slot = number(world) % 32;
    match number(world) % 12 {
        0 => world.command(slot, page::CMD_CONNECT, 0, 80, ["a.example", "b.example", "slow.example", ".", "1"][number(world) % 5]),
        1 => world.connect(slot, [SERVER, PHONE, ROUTER, 0, u32::MAX][number(world) % 5], number(world) as u16 % 3 * 40),
        2 => world.command(slot, page::CMD_UDP, 0, number(world) as u16 % 4, ""),
        3 => world.command(slot, page::CMD_LISTEN, number(world) as u32 % 9, 8000 + number(world) as u16 % 4, ""),
        4 => world.command(slot, page::CMD_ACCEPT, number(world) as u32 % 40, 0, ""),
        5 => world.close(slot),
        6 => world.set(slot, number(world) % 32, number(world) as u32),
        7 | 8 => world.set(slot, page::TX_HEAD, world.get(slot, page::TX_TAIL).wrapping_add(number(world) as u32 % 3000)),
        9 => world.set(slot, page::RX_TAIL, world.get(slot, page::RX_HEAD)),
        _ => {}
    }
}
fn rounds() -> usize {
    std::env::var("RUBBISH").map_or(4_000, |text| text.parse().unwrap())
}
/// Every slot closed, whatever was in it.
fn tidy(world: &mut World) {
    (0..32).for_each(|slot| world.close(slot));
    world.step(60);
    world.internet().back.clear();
}

#[test]
fn rubbish_on_wifi() {
    for board in [&PURE, &PLAY] {
        let mut world = World::joined(board);
        world.name("a.example", Say::Four(SERVER));
        world.name("slow.example", Say::Silence);
        for _ in 0..rounds() {
            meddle(&mut world);
            if number(&world) % 9 == 0 {
                let ip = super::ip::packet::v4(0x0a00_0050 + number(&world) as u32 % 4);
                let to = (super::ip::packet::v4(PHONE), 8000 + number(&world) as u16 % 4);
                world.internet().dial((ip, number(&world) as u16 | 1), to);
            }
            let lost = std::mem::take(&mut world.internet().back);
            let mut frames: Vec<_> = lost.into_iter().map(|packet| frame(PHONE_MAC, ROUTER_MAC, 0x800, &packet)).collect();
            frames.append(&mut world.air.frames.borrow_mut().drain(..).collect());
            for bytes in &mut frames {
                if number(&world) % 3 == 0 {
                    spoil(&world, bytes, 14);
                }
            }
            world.air.frames.borrow_mut().extend(frames);
            world.air.seen.borrow_mut().clear();
            // The peer here takes only what it understands: it has done its part by now.
            let (net, internet) = (world.internet().peers.len(), 40);
            if net > internet {
                world.internet().peers.drain(..net - internet);
            }
            world.time(number(&world) as u32 % 200);
            world.pass();
        }
        tidy(&mut world);
        world.net.leave();
        world.join();
        world.step(5);
        world.connected(3, SERVER + 9);
    }
}

#[test]
fn rubbish_from_the_modem() {
    for network in [64, 128] {
        let mut world = World::new(&PLAY);
        let bearer = Bearer { up: 3, mux: 1, has_v6: 1, v6_network: network, ip6: OWN6, has_prefix: 1, prefix_bits: 96, prefix: KNOWN.bytes, ..Bearer::default() };
        world.net.configure(bearer);
        world.online = 1;
        world.step(1);
        world.name("a.example", Say::Both(SERVER, OWN6));
        world.command(9, page::CMD_UDP, 0, 7000, "");
        for round in 0..rounds() {
            meddle(&mut world);
            let sent = std::mem::take(&mut *world.air.cell.borrow_mut());
            for (_, packet) in sent {
                assert!(packet.len() <= 1420);
                // What it sent comes back turned round, and spoilt.
                let mut turned = [&packet[..8], &packet[24..40], &packet[8..24], &packet[40..]].concat();
                if number(&world) % 3 == 0 {
                    turned[6] = [44, 58, 6, 17, 0, 43][number(&world) % 6];
                }
                spoil(&world, &mut turned, 0);
                world.net.from_cell(1, &turned);
            }
            let mut any = pattern(round, 1 + number(&world) % 1600);
            any[0] = [0x45, 0x60, 0x4f, 0x60][number(&world) % 4];
            if any.len() > 60 {
                any[6] = [44, 58, 6, 17][number(&world) % 4];
                any[8..24].copy_from_slice(&KNOWN.embed(SERVER.to_be_bytes()).unwrap());
                any[24..40].copy_from_slice(&OWN6);
                let bytes = (any.len() - 40) as u16;
                any[4..6].copy_from_slice(&bytes.to_be_bytes());
                any[40] = [6, 17, 58, 44][number(&world) % 4];
                any[42..44].copy_from_slice(&((number(&world) % 200 * 8) as u16 | number(&world) as u16 & 1).to_be_bytes());
                any[44..48].fill(1);
            }
            world.net.from_cell(1, &any);
            world.time(number(&world) as u32 % 100);
            world.pass();
        }
    }
}

#[test]
fn rubbish_from_the_vpn() {
    let mut world = World::joined(&PLAY);
    let word = |world: &World, at: usize, value: u32| world.page.at(at).store(value, std::sync::atomic::Ordering::SeqCst);
    for _ in 0..rounds() {
        meddle(&mut world);
        let any = number(&world) as u32;
        // Mostly a VPN that could be; its words change one at a time.
        for (k, value) in [0xc633_640a, 0xc000_0202, 0xc633_6435, 51820, 1420].into_iter().enumerate() {
            word(&world, 0x54 + 4 * k, value);
        }
        word(&world, 0x88, 1);
        match number(&world) % 6 {
            0 => {
                word(&world, 0x4c, any % 5);
                word(&world, 0x44, any);
            }
            1 => word(&world, 0x40 + 4 * (number(&world) % 25), any),
            2 | 3 => {
                let mut packet = datagram((super::ip::packet::v4(SERVER), 1), (super::ip::packet::v4(0xc633_640a), 2), &pattern(1, 40));
                spoil(&world, &mut packet, 0);
                world.page.write(0x700, &packet);
                (word(&world, 0x80, 1 + any % 2), word(&world, 0x84, packet.len() as u32), word(&world, 0x78, any));
            }
            4 => word(&world, 0x9c, any % 300),
            _ => word(&world, 0x6c, world.page.at(0x68).load(std::sync::atomic::Ordering::SeqCst)),
        }
        word(&world, 0x8c, any);
        world.air.seen.borrow_mut().clear();
        world.internet().back.clear();
        world.time(number(&world) as u32 % 300);
        world.pass();
    }
}
