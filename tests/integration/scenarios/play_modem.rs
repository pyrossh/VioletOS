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

/// What the driver asks of code that is not its own: the network stack takes packets, and
/// services/radio/handshake exchanges keys.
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
    /// As wlan/outside/exchange.rs, for a phone on each thread.
    pub mod exchange {
        use super::super::phone::driver;
        pub use crate::radio::handshake::{Begin, Heard, Way};
        use crate::radio::handshake::{Link, Station};
        use std::cell::RefCell;

        thread_local!(pub static STATION: RefCell<Option<Station>> = const { RefCell::new(None) });
        struct Driver;
        impl Link for Driver {
            fn random(&mut self, out: &mut [u8]) -> bool {
                out.fill(0x33);
                true
            }
            fn send(&mut self, packet: &[u8]) -> bool {
                driver().mail().borrow_mut().send(packet)
            }
            fn pairwise(&mut self, key: &[u8; 16]) -> bool {
                driver().mail().borrow_mut().key(0, false, &[], key)
            }
            fn group(&mut self, number: u8, key: &[u8; 16], from: &[u8; 6]) -> bool {
                driver().mail().borrow_mut().key(number, true, from, key)
            }
            fn integrity(&mut self, _: u8, _: &[u8; 16], _: &[u8; 6]) -> bool {
                false
            }
        }

        pub fn open(begin: &Begin) -> bool {
            STATION.set(Station::new(begin));
            STATION.with_borrow(|station| station.is_some())
        }
        pub fn hear(packet: &mut [u8]) -> Heard {
            STATION.with_borrow_mut(|station| station.as_mut().map_or(Heard::GaveUp, |station| station.hear(packet, &mut Driver)))
        }
        pub fn close() {
            STATION.set(None);
        }
    }
}

/// Bytes as they are written down, with spaces between them.
fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<_> = text.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    digits.chunks(2).map(|d| u8::from_str_radix(std::str::from_utf8(d).unwrap(), 16).unwrap()).collect()
}
