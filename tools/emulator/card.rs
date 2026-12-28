//! The emulated sound card, in memory shared with the guest's Audio service (targets/qemu/audio.rs):
//! a page of words, a ring of what it plays, and one for what a microphone hears.
use std::sync::atomic::{AtomicI16, AtomicU32, Ordering::*};

pub const BYTES: usize = 11 * 4096;
const THERE: u32 = 0x3144_5541;
const PLAYED: usize = 4096;
const HEARD: usize = 9 * 4096;
const HEARD_SAMPLES: u32 = 4096;

// The words.
/// Volume buttons that are held.
pub const BUTTONS: usize = 0;
/// Bit 0: headphones are plugged in.
pub const PLUGS: usize = 1;
const MAGIC: usize = 2;
const PLAY_WRITTEN: usize = 5;
const PLAY_SIZE: usize = 7;
const MICROPHONE: usize = 12;
const HEARD_WRITTEN: usize = 13;

pub struct Card {
    words: *const AtomicU32,
    /// Frames that were played.
    played: AtomicU32,
}
impl Card {
    /// # Safety
    /// `at` is `BYTES` of shared memory that stay.
    pub unsafe fn new(at: *mut u8) -> Card {
        let card = Card { words: at.cast(), played: AtomicU32::new(0) };
        card.word(BUTTONS).store(0, Relaxed);
        card.played.store(card.word(PLAY_WRITTEN).load(Relaxed), Relaxed);
        card
    }
    pub fn word(&self, i: usize) -> &AtomicU32 {
        assert!(i < 1024);
        // SAFETY: within the first page.
        unsafe { &*self.words.add(i) }
    }
    fn sample(&self, ring: usize, i: u32) -> &AtomicI16 {
        let at = ring + i as usize * 2;
        assert!(at + 2 <= BYTES);
        // SAFETY: within the card.
        unsafe { &*self.words.cast::<u8>().add(at).cast() }
    }
    /// The next stereo frames; silence where the guest has none.
    pub fn play(&self, out: &mut [i16]) {
        let (size, written) = (self.word(PLAY_SIZE).load(Relaxed), self.word(PLAY_WRITTEN).load(Acquire));
        let there = self.word(MAGIC).load(Relaxed) == THERE && (1..=8192).contains(&size);
        let mut at = self.played.load(Relaxed);
        // Rejoin the guest after a pause rather than play what is old.
        if there && written.wrapping_sub(at) > size {
            at = written.wrapping_sub(size / 4);
        }
        for frame in out.chunks_exact_mut(2) {
            if there && at != written {
                let i = at % size * 2;
                frame.copy_from_slice(&[self.sample(PLAYED, i).load(Relaxed), self.sample(PLAYED, i + 1).load(Relaxed)]);
                at = at.wrapping_add(1);
            } else {
                frame.fill(0);
            }
        }
        self.played.store(at, Relaxed);
    }
    pub fn hear(&self, samples: impl Iterator<Item = i16>) {
        let mut written = self.word(HEARD_WRITTEN).load(Relaxed);
        for sample in samples {
            self.sample(HEARD, written % HEARD_SAMPLES).store(sample, Relaxed);
            written = written.wrapping_add(1);
        }
        self.word(HEARD_WRITTEN).store(written, Release);
    }
    /// An app records.
    pub fn listens(&self) -> bool {
        self.word(MAGIC).load(Relaxed) == THERE && self.word(MICROPHONE).load(Relaxed) & 1 != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A card at the start of a page of its own, as the guest leaves it: `size` frames of room, of
    /// which `written` are.
    fn card(size: u32, written: u32) -> Card {
        let page = Box::leak(Box::new([0u64; BYTES / 8]));
        // SAFETY: so many bytes, which stay.
        let card = unsafe { Card::new(page.as_mut_ptr().cast()) };
        for (word, value) in [(MAGIC, THERE), (PLAY_SIZE, size), (PLAY_WRITTEN, written)] {
            card.word(word).store(value, Relaxed);
        }
        for i in 0..size.min(8192) * 2 {
            card.sample(PLAYED, i).store(i as i16 + 1, Relaxed);
        }
        card
    }
    fn played(card: &Card, frames: usize) -> Vec<i16> {
        let mut out = vec![99; frames * 2];
        card.play(&mut out);
        out
    }

    #[test]
    fn it_plays_what_the_guest_wrote_then_silence() {
        let card = card(4, 3);
        assert_eq!(played(&card, 2), [1, 2, 3, 4]);
        assert_eq!(played(&card, 2), [5, 6, 0, 0]);
        // Around the end of the ring.
        card.word(PLAY_WRITTEN).store(6, Relaxed);
        assert_eq!(played(&card, 4), [7, 8, 1, 2, 3, 4, 0, 0]);
    }
    #[test]
    fn it_rejoins_a_guest_that_is_far_ahead() {
        let card = card(8, 100);
        assert_eq!(played(&card, 3), [5, 6, 7, 8, 0, 0]);
    }
    #[test]
    fn a_guest_without_a_card_is_silent() {
        for (size, magic) in [(0, THERE), (8193, THERE), (4, 1)] {
            let card = card(size, 3);
            card.word(MAGIC).store(magic, Relaxed);
            assert_eq!(played(&card, 2), [0; 4]);
        }
    }
    #[test]
    fn the_microphone_writes_round_its_ring() {
        let card = card(4, 0);
        assert!(!card.listens());
        card.word(MICROPHONE).store(1, Relaxed);
        assert!(card.listens());
        card.hear((0..HEARD_SAMPLES as i32 + 2).map(|i| i as i16));
        assert_eq!(card.word(HEARD_WRITTEN).load(Relaxed), HEARD_SAMPLES + 2);
        assert_eq!([0, 1, 2].map(|i| card.sample(HEARD, i).load(Relaxed)), [4096, 4097, 2]);
    }
}
