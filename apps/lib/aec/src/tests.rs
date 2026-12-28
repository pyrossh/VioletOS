//! Made-up rooms: an echo of what is played, somebody who speaks, and what has to come out.
use super::*;

/// The same numbers each time, from -1 to 1.
struct Noise(u64);
impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % 2_000_001) as f32 / 1e6 - 1.0
    }
}
struct Room {
    noise: Noise,
    /// What the microphone hears of a sample that is played, now and later.
    answer: Vec<f32>,
    played: Vec<f32>,
    ours: Canceller,
    /// The energies: of what the microphone heard, of what came out, and of how that is not the speaker's.
    heard: f64,
    out: f64,
    wrong: f64,
}
impl Room {
    fn new() -> Self {
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        let answer: Vec<f32> = (0..1000).map(|at| if at < 60 { 0.0 } else { 0.3 * noise.next() * (-(at as f32) / 250.0).exp() }).collect();
        Self { noise, played: vec![0.0; answer.len()], answer, ours: Canceller::default(), heard: 0.0, out: 0.0, wrong: 0.0 }
    }
    /// So many frames of noise as loud as `play`, while somebody speaks as loud as `speak`.
    fn run(&mut self, frames: usize, play: f32, speak: f32) -> &mut Self {
        (self.heard, self.out, self.wrong) = (0.0, 0.0, 0.0);
        for _ in 0..frames {
            let (mut speaker, mut speech, mut microphone) = ([0i16; FRAME], [0f32; FRAME], [0i16; FRAME]);
            for at in 0..FRAME {
                speaker[at] = (play * self.noise.next()) as i16;
                self.played.rotate_right(1);
                self.played[0] = f32::from(speaker[at]);
                speech[at] = speak * self.noise.next();
                let echo: f32 = self.played.iter().zip(&self.answer).map(|(played, part)| played * part).sum();
                microphone[at] = (echo + speech[at] + self.noise.next()) as i16;
            }
            let out = self.ours.process(&microphone, &speaker);
            for at in 0..FRAME {
                self.heard += f64::from(microphone[at]).powi(2);
                self.out += f64::from(out[at]).powi(2);
                self.wrong += (f64::from(out[at]) - f64::from(speech[at])).powi(2);
            }
        }
        self
    }
    /// How much less came out than was heard, in dB.
    fn less(&self) -> f64 {
        10.0 * (self.heard / self.out).log10()
    }
}

#[test]
fn the_echo_goes_and_comes_back_only_for_a_moment_when_the_room_changes() {
    let mut room = Room::new();
    assert!(room.run(300, 8000.0, 0.0).less() > 6.0, "{}", room.less());
    assert!(room.run(200, 8000.0, 0.0).less() > 25.0, "{}", room.less());
    room.answer.iter_mut().for_each(|part| *part = -*part);
    room.run(400, 8000.0, 0.0);
    assert!(room.run(200, 8000.0, 0.0).less() > 20.0, "{}", room.less());
}

#[test]
fn who_speaks_is_heard_with_and_without_something_playing() {
    let mut room = Room::new();
    room.run(100, 0.0, 3000.0);
    assert!(room.less().abs() < 1.0, "{}", room.less());
    room.run(500, 8000.0, 0.0).run(100, 8000.0, 3000.0);
    // Most of it: the notch turns the lowest tones a little.
    let kept = 10.0 * (room.out / room.wrong).log10();
    assert!(kept > 10.0, "{kept}");
    // And what was learned before is still there.
    assert!(room.run(100, 8000.0, 0.0).less() > 20.0, "{}", room.less());
}

#[test]
fn a_reset_forgets_the_room() {
    let mut room = Room::new();
    room.run(500, 8000.0, 0.0);
    room.ours.reset();
    assert!(room.run(5, 8000.0, 0.0).less() < 3.0, "{}", room.less());
    room.run(400, 8000.0, 0.0);
    assert!(room.run(100, 8000.0, 0.0).less() > 20.0, "{}", room.less());
}

#[test]
fn it_survives_the_loudest_noise_there_is() {
    let (mut ours, mut noise) = (Canceller::default(), Noise(7));
    for _ in 0..500 {
        let mut loud = || std::array::from_fn(|_| if noise.next() > 0.0 { i16::MAX } else { i16::MIN });
        ours.process(&loud(), &loud());
    }
    // Silence stays silence.
    for _ in 0..100 {
        ours.process(&[0; FRAME], &[0; FRAME]);
    }
    assert_eq!(ours.process(&[0; FRAME], &[0; FRAME]), [0; FRAME]);
}
