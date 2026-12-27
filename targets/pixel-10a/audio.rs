//! The Pixel 10a's Audio driver: the volume keys. No sound yet: the speakers' amplifiers are fed by
//! a processor of their own, whose firmware is Google's (README.md, "What is missing").

use crate::protocol::*;

#[path = "keys.rs"]
mod keys;
#[path = "mapped.rs"]
mod mapped;
#[path = "regs.rs"]
mod regs;

use mapped::Mapped;

/// Power's page of pins, for reading (pixel_supervisor.h).
static PAGES: [(u32, usize); 1] = [(keys::PINS, 0x0900_1000)];

pub const INITIAL_VOLUME: u32 = 8;
pub const GAIN: [i32; 16] = [0; 16];

pub struct Inputs {
    pub up: bool,
    pub down: bool,
    pub headphones: bool,
}

pub fn init() -> u32 {
    AUDIO_BUTTONS
}
pub fn inputs() -> Inputs {
    let r = &mut Mapped(&PAGES);
    Inputs { up: keys::held(r, keys::VOLUME_UP), down: keys::held(r, keys::VOLUME_DOWN), headphones: false }
}
pub fn full_range() -> bool {
    false
}
pub fn set_volume(_level: u32, _headphones: bool) {}
pub fn start(_headphones: bool) -> bool {
    false
}
pub fn route(_headphones: bool) -> bool {
    false
}
pub fn stop() {}
pub fn writable() -> usize {
    0
}
pub fn write(_frames: &[[i16; 2]]) {}
pub fn drained() -> bool {
    true
}
pub fn publish(_level: u32, _flags: u32, _serial: u32, _sound: u32) {}
pub fn mic_start() -> bool {
    false
}
pub fn mic_stop() {}
pub fn mic_read(_out: &mut [i16]) -> usize {
    0
}
pub fn publish_mic(_state: u32, _level: u32) {}
pub fn request() -> Option<u32> {
    None
}
pub fn debug(_command: u32, _param: u32) {}
