//! The phone's other processors, as Radio speaks to them: the audio DSP, the power processor and the
//! modem, which has the mobile network and Wi-Fi.
use super::wlan::{self, scan, station};
use driver::Driver;

mod handoff;
mod machine;
mod outside;
mod qmi;
#[path = "../word.rs"]
mod shared;
#[path = "../queues.rs"]
mod queues;
#[path = "../report.rs"]
pub mod report;
#[path = "../rpm.rs"]
mod rpm;
#[path = "../gpu_votes.rs"]
mod gpu_votes;
#[allow(dead_code)]
#[path = "../smem.rs"]
mod smem;
#[path = "../text.rs"]
mod text;
#[path = "../wcd937x.rs"]
mod wcd937x;

#[path = "../driver/mod.rs"]
mod driver;
#[path = "../dsp/mod.rs"]
mod dsp;
#[path = "../modem/mod.rs"]
mod modem;
#[path = "../wifi/mod.rs"]
mod wifi;

pub use modem::network;
pub use outside::connect;
pub use wifi::State as Link;

static mut ROOM: driver::Room = driver::Room::NONE;
// SAFETY: nobody else has either room.
pub static DRIVER: Driver = Driver::new(unsafe { &mut *&raw mut ROOM });

static mut SOUND_ROOM: dsp::Room = dsp::Room::NONE;
static mut DSP: dsp::Dsp = dsp::Dsp::new(unsafe { &mut *&raw mut SOUND_ROOM });

fn poll_sound() {
    // SAFETY: Radio is one thread, and nothing that this calls comes back here.
    unsafe { (*&raw mut DSP).poll(report::page(), |on| DRIVER.headphones(on)) }
}
