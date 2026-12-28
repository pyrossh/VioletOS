//! The Moto G Play's modem and Wi-Fi as Radio has them (targets/moto-g-play-2024/driver): the
//! whole driver in a phone made up of processors that answer (play_modem/phone), and its parts with
//! messages that a real modem sent.

#[path = "../../../targets/moto-g-play-2024/driver/mod.rs"]
mod driver;
#[path = "../../../targets/moto-g-play-2024/gpu_votes.rs"]
mod gpu_votes;
#[path = "../../../targets/moto-g-play-2024/wlan/handoff.rs"]
mod handoff;
#[path = "../../../targets/moto-g-play-2024/modem/mod.rs"]
mod modem;
#[path = "../../../targets/moto-g-play-2024/wlan/qmi.rs"]
mod qmi;
#[path = "../../../targets/moto-g-play-2024/queues.rs"]
mod queues;
#[path = "../../../targets/moto-g-play-2024/report.rs"]
mod report;
#[path = "../../../targets/moto-g-play-2024/rpm.rs"]
mod rpm;
#[path = "../../../targets/moto-g-play-2024/wlan/scan.rs"]
mod scan;
#[path = "../../../targets/moto-g-play-2024/word.rs"]
mod shared;
#[path = "../../../targets/moto-g-play-2024/smem.rs"]
mod smem;
#[path = "../../../targets/moto-g-pure/station.rs"]
mod station;
#[path = "../../../targets/moto-g-play-2024/text.rs"]
mod text;
#[path = "../../../targets/moto-g-play-2024/wifi/mod.rs"]
mod wifi;
use scan::passive_scan;
use shared::Shared;

mod machine;
mod phone;

mod data;
mod files;
mod network;
mod packets;
mod whole;
mod wireless;

/// What the driver asks of code that is not its own: the network stack takes packets, and an
/// exchange of keys goes as hostap's does.
mod outside {
    use super::scan::Results;
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub static SEED: Cell<[u8; 64]> = const { Cell::new([0; 64]) };
        /// Packets from the mobile network, each with its connection.
        pub static PACKETS: RefCell<Vec<(u8, Vec<u8>)>> = const { RefCell::new(vec![]) };
        /// The day's amount of data is used up.
        pub static SPENT: Cell<bool> = const { Cell::new(false) };
        pub static NETWORKS: RefCell<Results> = RefCell::default();
    }
    pub fn seed(seed: [u8; 64]) {
        SEED.set(seed);
    }
    pub fn admit(_: usize, _: bool) -> bool {
        !SPENT.get()
    }
    pub fn packet(connection: u8, packet: &[u8]) -> bool {
        PACKETS.with_borrow_mut(|all| all.push((connection, packet.to_vec())));
        true
    }
    pub fn sound() {}

    pub mod networks {
        use super::NETWORKS;
        pub fn heard(frame: &[u8], dbm: i32, joined: Option<[u8; 6]>) {
            NETWORKS.with_borrow_mut(|all| all.frame_with_signal(frame, dbm as i8, joined));
        }
        pub fn forget() {
            NETWORKS.with_borrow_mut(|all| all.clear());
        }
        pub fn count() -> u8 {
            NETWORKS.with_borrow(|all| all.ap_count as u8)
        }
    }
    pub mod exchange {
        use super::super::phone::{chip::key_packet, driver};
        use std::cell::RefCell;

        pub struct Begin<'a> {
            pub own: &'a [u8; 6],
            pub access_point: &'a [u8; 6],
            pub name: &'a [u8],
            pub theirs: &'a [u8],
            pub ours: &'a [u8],
            pub secret: &'a [u8; 32],
            pub more: &'a [u8],
        }
        #[derive(Clone, Copy, PartialEq)]
        pub enum Heard {
            Done,
            Nothing,
            Refused,
            GaveUp,
        }
        /// The network's name and secret, what the access point said of keys, and what the phone
        /// answered. None: there is no exchange.
        pub type Open = (Vec<u8>, [u8; 32], Vec<u8>, Vec<u8>);
        thread_local!(pub static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) });

        pub fn open(b: &Begin) -> bool {
            OPEN.set(Some((b.name.to_vec(), *b.secret, b.theirs.to_vec(), b.ours.to_vec())));
            true
        }
        pub fn hear(packet: &[u8]) -> Heard {
            let send = |about: u16| assert!(driver().mail().borrow_mut().send(&key_packet(2, about)));
            let key = |number, to_all, from: &[u8], key| assert!(driver().mail().borrow_mut().key(number, to_all, from, &[key; 16]));
            match packet[5..7] {
                [0, 0x8a] => send(0x010a),
                [0x13, 0xca] => {
                    send(0x030a);
                    key(0, false, &[], 0xaa);
                    key(1, true, &[9, 0, 0, 0, 0, 0], 0xbb);
                    return Heard::Done;
                }
                // Another key for everybody.
                [0x13, 0x82] => {
                    send(0x0302);
                    key(2, true, &[], 0xcc);
                }
                _ => return Heard::Refused,
            }
            Heard::Nothing
        }
        pub fn poll() {}
        pub fn close() {
            OPEN.set(None);
        }
    }
}

/// Bytes as they are written down, with spaces between them.
fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<_> = text.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    digits.chunks(2).map(|d| u8::from_str_radix(std::str::from_utf8(d).unwrap(), 16).unwrap()).collect()
}
