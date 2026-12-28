//! Takes what the speaker plays out of what the microphone hears: SpeexDSP 1.2.1's echo canceller
//! (mdf.c, by Jean-Marc Valin; LICENSE-SPEEXDSP) in Rust, for one microphone and one speaker at
//! 16 kHz.
//!
//! It learns how the room answers the speaker, as a filter 160 ms long, and subtracts what that
//! filter makes of what is played. The filter is in `PARTS` parts, one for each 10 ms of delay,
//! and works on spectra (the "multidelay block frequency domain adaptive filter"). There are two:
//! one is learned all the time, the other makes the output and is a copy of the first from when
//! that was clearly better, so somebody who speaks while the speaker plays spoils only the first.
//! How fast it learns follows how much of what is left still is echo (Valin, "On Adjusting the
//! Learning Rate in Frequency Domain Echo Cancellation With Double-Talk", 2007).
mod fft;
#[cfg(test)]
mod tests;

use fft::Fft;

/// Samples in one go: 10 ms.
pub const FRAME: usize = 160;
const WINDOW: usize = 2 * FRAME;
const PARTS: usize = 16;
const RATE: f32 = 16_000.0;

/// 0 Hz, then the two numbers of each band, then the highest one's.
type Spectrum = [f32; WINDOW];
/// A number for each band.
type Bands = [f32; FRAME + 1];

/// How much of a sample is taken off the next: what is loud in speech is low, and hides the rest.
const EMPHASIS: f32 = 0.9;
/// The filter against a constant part in the microphone's signal.
const NOTCH: f32 = 0.982;
/// Never less of the echo is thought to be left than this.
const LEAST_LEAK: f32 = 0.005;
/// Frames in a row that were louder after than before, until it starts again.
const FRAMES_LOST: u32 = 50;

/// How much better the learning filter does than the other one, on average, and how much that varies.
#[derive(Clone, Copy, Default)]
struct Lead {
    average: f32,
    variance: f32,
}
impl Lead {
    fn add(&mut self, keep: f32, new: f32, kept_variance: f32, foreground: f32, difference: f32, apart: f32) {
        self.average = keep * self.average + new * difference;
        self.variance = kept_variance * self.variance + (new * foreground) * (new * apart);
    }
    fn surely(&self, of: f32) -> bool {
        self.average * self.average.abs() > of * self.variance
    }
    fn surely_not(&self) -> bool {
        -self.average * self.average.abs() > 4.0 * self.variance
    }
}

pub struct Canceller {
    fft: Fft,
    /// Fades one frame into the next.
    fade: [f32; WINDOW],
    frames: usize,
    /// The filter has learned enough for its own learning rate.
    adapted: bool,
    learned: f32,
    /// The microphone was at its limit: nothing to learn from that.
    clipped: bool,
    lost: u32,
    /// What was played: the samples of this frame and the last, and the spectra, the latest first.
    played: [f32; WINDOW],
    spectra: Box<[Spectrum; PARTS + 1]>,
    learning: Box<[Spectrum; PARTS]>,
    foreground: Box<[Spectrum; PARTS]>,
    /// The spectrum of what the learning filter left.
    left: Spectrum,
    leads: [Lead; 2],
    /// The power of what was played, and how fast to learn, in each band.
    power: Bands,
    rate: Bands,
    /// How the learning is shared among the parts.
    shares: [f32; PARTS],
    /// The power of what was left and of the echo in each band, on average, and how the two go together.
    left_power: Bands,
    echo_power: Bands,
    together: f32,
    alone: f32,
    // The last sample of each, for `EMPHASIS`; and the notch.
    last_played: f32,
    last_heard: f32,
    last_out: f32,
    notch: [f32; 2],
}

fn boxed<const N: usize>() -> Box<[Spectrum; N]> {
    vec![[0.0; WINDOW]; N].try_into().unwrap()
}
fn product(a: &[f32], b: &[f32]) -> f32 {
    a.chunks_exact(2).zip(b.chunks_exact(2)).fold(0.0, |sum, (a, b)| sum + (a[0] * b[0] + a[1] * b[1]))
}
fn energy(samples: &[f32]) -> f32 {
    product(samples, samples)
}
/// Each band and where its numbers are, but for the first and the last, which have one.
fn bands() -> impl Iterator<Item = (usize, usize)> {
    (1..FRAME).map(|band| (band, 2 * band - 1))
}
fn power(of: &Spectrum) -> Bands {
    let mut power = [0.0; FRAME + 1];
    for (band, at) in bands() {
        power[band] = of[at] * of[at] + of[at + 1] * of[at + 1];
    }
    (power[0], power[FRAME]) = (of[0] * of[0], of[WINDOW - 1] * of[WINDOW - 1]);
    power
}
/// What a filter makes of what was played.
fn filtered(played: &[Spectrum], filter: &[Spectrum; PARTS]) -> Spectrum {
    let mut sum = [0.0; WINDOW];
    for (x, w) in played.iter().zip(filter) {
        sum[0] += x[0] * w[0];
        for (_, at) in bands() {
            sum[at] += x[at] * w[at] - x[at + 1] * w[at + 1];
            sum[at + 1] += x[at + 1] * w[at] + x[at] * w[at + 1];
        }
        sum[WINDOW - 1] += x[WINDOW - 1] * w[WINDOW - 1];
    }
    sum
}
fn difference(a: &[f32], b: &[f32]) -> [f32; FRAME] {
    std::array::from_fn(|at| a[at] - b[at])
}

impl Default for Canceller {
    fn default() -> Self {
        // The first part learns about ten times as fast as the last.
        let decay = f64::exp(f64::from(-(2.4 / PARTS as f32))) as f32;
        let mut shares = [0.7; PARTS];
        for part in 1..PARTS {
            shares[part] = shares[part - 1] * decay;
        }
        let sum: f32 = shares.iter().sum();
        Self {
            fft: Fft::new(),
            fade: std::array::from_fn(|at| (0.5 - 0.5 * (std::f64::consts::TAU * at as f64 / WINDOW as f64).cos()) as f32),
            frames: 0,
            adapted: false,
            learned: 0.0,
            clipped: false,
            lost: 0,
            played: [0.0; WINDOW],
            spectra: boxed(),
            learning: boxed(),
            foreground: boxed(),
            left: [0.0; WINDOW],
            leads: [Lead::default(); 2],
            power: [0.0; FRAME + 1],
            rate: [1.0; FRAME + 1],
            shares: shares.map(|share| 0.8 * share / sum),
            left_power: [0.0; FRAME + 1],
            echo_power: [0.0; FRAME + 1],
            together: 1.0,
            alone: 1.0,
            last_played: 0.0,
            last_heard: 0.0,
            last_out: 0.0,
            notch: [0.0; 2],
        }
    }
}

impl Canceller {
    /// Forget the room.
    pub fn reset(&mut self) {
        *self = Self { shares: self.shares, ..Self::default() };
    }

    /// Without a constant part, and what is high louder.
    fn heard(&mut self, microphone: &[i16; FRAME]) -> [f32; FRAME] {
        let rest = 1.0 - NOTCH;
        let damping = (f64::from(NOTCH * NOTCH) + 0.7 * f64::from(rest) * f64::from(rest)) as f32;
        microphone.map(|sample| {
            let sample = f32::from(sample);
            let sum = self.notch[0] + sample;
            self.notch = [self.notch[1] + 2.0 * (-sample + NOTCH * sum), sample - damping * sum];
            let sample = NOTCH * sum;
            let heard = sample - EMPHASIS * self.last_heard;
            self.last_heard = sample;
            heard
        })
    }
    fn take_played(&mut self, speaker: &[i16; FRAME]) {
        self.played.copy_within(FRAME.., 0);
        for (played, sample) in self.played[FRAME..].iter_mut().zip(speaker) {
            *played = f32::from(*sample) - EMPHASIS * self.last_played;
            self.last_played = f32::from(*sample);
        }
        self.spectra.copy_within(..PARTS, 1);
        self.spectra[0] = self.fft.forward(&self.played);
    }

    /// Give the parts that matter most the most of the learning.
    fn share(&mut self) {
        let mut largest = 1f32;
        for (share, part) in self.shares.iter_mut().zip(self.learning.iter()) {
            *share = part.iter().fold(1.0, |sum, w| sum + w * w).sqrt();
            largest = largest.max(*share);
        }
        let mut sum = 1.0;
        for share in &mut self.shares {
            *share += 0.1 * largest;
            sum += *share;
        }
        self.shares.iter_mut().for_each(|share| *share = 0.99 * *share / sum);
    }
    fn learn(&mut self) {
        let error = &self.left;
        for part in 0..PARTS {
            let (w, x, share) = (&mut self.learning[part], &self.spectra[part + 1], self.shares[part]);
            w[0] += share * self.rate[0] * (x[0] * error[0]);
            for (band, at) in bands() {
                let rate = share * self.rate[band];
                w[at] += rate * (x[at] * error[at] + x[at + 1] * error[at + 1]);
                w[at + 1] += rate * (-x[at + 1] * error[at] + x[at] * error[at + 1]);
            }
            w[WINDOW - 1] += share * self.rate[FRAME] * (x[WINDOW - 1] * error[WINDOW - 1]);
        }
    }
    /// A part answers within a frame: what learning by spectra put behind that goes. The first
    /// part each time, the others in turn.
    fn trim(&mut self) {
        for part in [0, 1 + self.frames % (PARTS - 1)] {
            let mut answer = self.fft.inverse(&self.learning[part]);
            answer[FRAME..].fill(0.0);
            self.learning[part] = self.fft.forward(&answer);
        }
    }

    /// What the microphone heard but for what the speaker played.
    pub fn process(&mut self, microphone: &[i16; FRAME], speaker: &[i16; FRAME]) -> [i16; FRAME] {
        self.frames += 1;
        let heard = self.heard(microphone);
        self.take_played(speaker);
        let mut played_energy = energy(&self.played[FRAME..]);

        // What the filter from before leaves.
        let mut answer: [f32; WINDOW] = self.fft.inverse(&filtered(&self.spectra[..], &self.foreground));
        let foreground = energy(&difference(&heard, &answer[FRAME..]));

        if self.adapted {
            self.share();
        }
        if !std::mem::take(&mut self.clipped) {
            self.learn();
        }
        self.trim();

        // And what the learning one does.
        let mut echo = self.fft.inverse(&filtered(&self.spectra[..], &self.learning));
        let apart = 10.0 + energy(&difference(&answer[FRAME..], &echo[FRAME..]));
        let mut left = difference(&heard, &echo[FRAME..]);
        let mut left_energy = energy(&left);

        let better = foreground - left_energy;
        self.leads[0].add(0.6, 0.4, 0.36, foreground, better, apart);
        self.leads[1].add(0.85, 0.15, 0.7225, foreground, better, apart);
        if better * better.abs() > foreground * apart || self.leads[0].surely(0.5) || self.leads[1].surely(0.25) {
            self.leads = Default::default();
            *self.foreground = *self.learning;
            for at in 0..FRAME {
                answer[FRAME + at] = self.fade[FRAME + at] * answer[FRAME + at] + self.fade[at] * echo[FRAME + at];
            }
        } else if -better * better.abs() > 4.0 * (foreground * apart) || self.leads.iter().any(Lead::surely_not) {
            // The learning one has lost its way.
            self.leads = Default::default();
            *self.learning = *self.foreground;
            echo[FRAME..].copy_from_slice(&answer[FRAME..]);
            left = difference(&heard, &echo[FRAME..]);
            left_energy = foreground;
        }

        let mut out = [0i16; FRAME];
        for at in 0..FRAME {
            let sample = heard[at] - answer[FRAME + at] + EMPHASIS * self.last_out;
            self.last_out = sample;
            out[at] = (0.5 + f64::from(sample)).floor() as i16;
        }
        self.clipped |= microphone.iter().any(|sample| !(-31_999..=31_999).contains(sample));

        let mut window = [0.0; WINDOW];
        window[FRAME..].copy_from_slice(&left);
        self.left = self.fft.forward(&window);
        let both = product(&left, &echo[FRAME..]);
        let echo_energy = energy(&echo[FRAME..]);
        echo[..FRAME].fill(0.0);
        let left_power = power(&self.left);
        let echo_power = power(&self.fft.forward(&echo));

        const TOO_MUCH: f32 = WINDOW as f32 * 1e9;
        let sane = echo_energy >= 0.0 && played_energy >= 0.0 && left_energy >= 0.0;
        if !(sane && foreground < TOO_MUCH && echo_energy < TOO_MUCH && played_energy < TOO_MUCH) {
            self.lost += FRAMES_LOST;
            out.fill(0);
        } else if foreground > energy(&heard) + WINDOW as f32 * 10_000.0 {
            self.lost += 1;
        } else {
            self.lost = 0;
        }
        if self.lost >= FRAMES_LOST {
            self.reset();
            return out;
        }

        left_energy = left_energy.max(WINDOW as f32 * 100.0);
        played_energy += energy(&self.played[FRAME..]);
        let leak = self.leak(&left_power, &echo_power, echo_energy, left_energy);
        self.pace(leak, &left_power, &echo_power, [both, echo_energy, left_energy, played_energy]);
        out
    }

    /// How much of the echo is still in what is left: what goes up and down with it.
    fn leak(&mut self, left: &Bands, echo: &Bands, echo_energy: f32, left_energy: f32) -> f32 {
        const NEW: f32 = FRAME as f32 / RATE;
        let (mut together, mut alone) = (1.0f32, 1.0f32);
        for band in (0..=FRAME).rev() {
            let (l, e) = (left[band] - self.left_power[band], echo[band] - self.echo_power[band]);
            together += l * e;
            alone += e * e;
            self.left_power[band] = (1.0 - NEW) * self.left_power[band] + NEW * left[band];
            self.echo_power[band] = (1.0 - NEW) * self.echo_power[band] + NEW * echo[band];
        }
        alone = alone.sqrt();
        together /= alone;
        let new = (2.0 * NEW * echo_energy).min(0.5 * NEW * left_energy) / left_energy;
        self.alone = ((1.0 - new) * self.alone + new * alone).max(1.0);
        self.together = ((1.0 - new) * self.together + new * together).max(LEAST_LEAK * self.alone).min(self.alone);
        self.together / self.alone
    }
    /// How fast to learn from now on.
    fn pace(&mut self, leak: f32, left: &Bands, echo: &Bands, [both, echo_energy, left_energy, played_energy]: [f32; 4]) {
        const NEW: f32 = (0.35 / PARTS as f64) as f32;
        let played = power(&self.spectra[0]);
        for (power, played) in self.power.iter_mut().zip(&played) {
            *power = (1.0 - NEW) * *power + 1.0 + NEW * played;
        }
        let residual = ((0.0001 * f64::from(played_energy) + 3.0 * f64::from(leak * echo_energy)) / f64::from(left_energy)) as f32;
        let residual = residual.max(both * both / (1.0 + left_energy * echo_energy)).min(0.5);

        self.adapted |= self.learned > PARTS as f32 && leak * echo_energy > 0.03 * echo_energy;
        if self.adapted {
            for band in 0..=FRAME {
                let error = left[band] + 1.0;
                let share = (leak * echo[band]).min(0.5 * error);
                let share = (0.7 * f64::from(share) + 0.3 * f64::from(residual * error)) as f32;
                self.rate[band] = share / (error * (self.power[band] + 10.0));
            }
        } else {
            let mut rate = 0.0;
            if played_energy > WINDOW as f32 * 1000.0 {
                rate = (0.25 * played_energy).min(0.25 * left_energy) / left_energy;
            }
            self.rate = self.power.map(|power| rate / (power + 10.0));
            self.learned += rate;
        }
    }
}
