//! The computer's speaker and microphone, at the emulated sound card (card.rs).
use super::card::Card;
use super::sdl::{Device, Sdl};
use std::ffi::{c_int, c_void};

/// SDL's threads come here, with a `Card`.
unsafe extern "C" fn play(card: *mut c_void, out: *mut u8, bytes: c_int) {
    // SAFETY: `out` has so many bytes, of 16-bit samples, and the card outlives the device.
    unsafe { (*card.cast::<Card>()).play(std::slice::from_raw_parts_mut(out.cast(), bytes as usize / 2)) }
}
unsafe extern "C" fn hear(card: *mut c_void, heard: *mut u8, bytes: c_int) {
    // SAFETY: as in `play`.
    unsafe { (*card.cast::<Card>()).hear(std::slice::from_raw_parts(heard.cast::<i16>(), bytes as usize / 2).iter().copied()) }
}

/// The computer's own speaker, which there may not be: the guest runs on without it.
pub fn speaker(sdl: &Sdl, card: &'static Card) -> Option<Device> {
    // SAFETY: `play` takes a card, and this one stays.
    let speaker = sdl.with_sound().ok().and_then(|_| unsafe { sdl.sound(false, 48000, 2, 512, play, (&raw const *card).cast_mut().cast()) });
    if speaker.is_none() {
        eprintln!("VioletOS display: no sound output ({})", super::sdl::error());
    }
    speaker
}
/// The computer's microphone. It is open only while the guest listens, so macOS asks for
/// permission the first time an app records. Without one the guest hears silence.
#[derive(Default)]
pub struct Microphone {
    device: Option<Device>,
    /// Since when the guest listens; the silence reaches to there.
    since: Option<u32>,
}
impl Microphone {
    pub fn turn(&mut self, sdl: &Sdl, card: &'static Card) {
        if !card.listens() {
            *self = Microphone::default();
            return;
        }
        let since = *self.since.get_or_insert_with(|| {
            // SAFETY: `hear` takes a card, and this one stays.
            self.device = unsafe { sdl.sound(true, 16000, 1, 256, hear, (&raw const *card).cast_mut().cast()) };
            if self.device.is_none() {
                eprintln!("VioletOS display: no microphone ({})", super::sdl::error());
            }
            sdl.now()
        });
        if self.device.is_none() {
            let now = sdl.now();
            card.hear((0..now.wrapping_sub(since) * 16).map(|_| 0));
            self.since = Some(now);
        }
    }
}
