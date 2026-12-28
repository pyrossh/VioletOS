//! The Fourier transform of a window of real samples: one of half as many complex ones, in steps
//! of a small radix, then taken apart.
use crate::{Spectrum, WINDOW};
use std::f64::consts::TAU;

const HALF: usize = WINDOW / 2;
const RADIXES: [usize; 4] = [4, 4, 2, 5];
const _: () = assert!(RADIXES[0] * RADIXES[1] * RADIXES[2] * RADIXES[3] == HALF);

#[derive(Clone, Copy, Default)]
struct Complex(f32, f32);
impl Complex {
    fn times(self, by: Self) -> Self {
        Self(self.0 * by.0 - self.1 * by.1, self.0 * by.1 + self.1 * by.0)
    }
    fn conjugate(self) -> Self {
        Self(self.0, -self.1)
    }
    fn plus(self, by: Self) -> Self {
        Self(self.0 + by.0, self.1 + by.1)
    }
    fn minus(self, by: Self) -> Self {
        Self(self.0 - by.0, self.1 - by.1)
    }
}

pub struct Fft {
    /// e^(-2πi k / WINDOW)
    turns: [Complex; WINDOW],
}

impl Fft {
    pub fn new() -> Self {
        let turn = |k: usize| (k as f64 * TAU / WINDOW as f64).sin_cos();
        Self { turns: std::array::from_fn(|k| Complex(turn(k).1 as f32, -turn(k).0 as f32)) }
    }

    fn complex(&self, mut from: [Complex; HALF]) -> [Complex; HALF] {
        // `stride` transforms that still have `length` samples each lie side by side.
        let (mut length, mut stride) = (HALF, 1);
        for radix in RADIXES {
            let part = length / radix;
            let mut to = [Complex::default(); HALF];
            for j in 0..part {
                for band in 0..radix {
                    let sums = &mut to[stride * (radix * j + band)..][..stride];
                    for r in 0..radix {
                        let turn = self.turns[2 * band * (j * stride + r * (HALF / radix)) % WINDOW];
                        for (sum, value) in sums.iter_mut().zip(&from[stride * (j + part * r)..]) {
                            *sum = sum.plus(value.times(turn));
                        }
                    }
                }
            }
            (from, length, stride) = (to, part, stride * radix);
        }
        from
    }

    /// The spectrum of some samples, divided by how many they are.
    pub fn forward(&self, samples: &[f32; WINDOW]) -> Spectrum {
        const SCALE: f32 = 0.5 / WINDOW as f32;
        let bands = self.complex(std::array::from_fn(|k| Complex(SCALE * samples[2 * k], SCALE * samples[2 * k + 1])));
        let mut spectrum = [0.0; WINDOW];
        spectrum[0] = 2.0 * (bands[0].0 + bands[0].1);
        spectrum[WINDOW - 1] = 2.0 * (bands[0].0 - bands[0].1);
        for k in 1..HALF {
            let (one, other) = (bands[k], bands[HALF - k].conjugate());
            let (even, odd) = (one.plus(other), one.minus(other).times(self.turns[k]));
            // The odd samples were the imaginary part.
            (spectrum[2 * k - 1], spectrum[2 * k]) = (even.0 + odd.1, even.1 - odd.0);
        }
        spectrum
    }
    /// The samples whose `forward` this is.
    pub fn inverse(&self, spectrum: &Spectrum) -> [f32; WINDOW] {
        let band = |k: usize| match k {
            0 => Complex(spectrum[0], 0.0),
            HALF => Complex(spectrum[WINDOW - 1], 0.0),
            _ => Complex(spectrum[2 * k - 1], spectrum[2 * k]),
        };
        let bands = self.complex(std::array::from_fn(|k| {
            let (one, other) = (band(k), band(HALF - k).conjugate());
            let (even, odd) = (one.plus(other), one.minus(other).times(self.turns[k].conjugate()));
            // Turned the other way round before, and after.
            Complex(even.0 - odd.1, -even.1 - odd.0)
        }));
        std::array::from_fn(|at| if at % 2 == 0 { bands[at / 2].0 } else { -bands[at / 2].1 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_the_transform_and_goes_back() {
        let samples: [f32; WINDOW] = std::array::from_fn(|k| ((k * k * 7 + k * 31) % 1999) as f32 - 999.0);
        let fft = Fft::new();
        let spectrum = fft.forward(&samples);
        for band in 0..=HALF {
            let (mut re, mut im) = (0f64, 0f64);
            for (k, sample) in samples.iter().enumerate() {
                let (sin, cos) = ((k * band % WINDOW) as f64 * TAU / WINDOW as f64).sin_cos();
                re += f64::from(*sample) * cos / WINDOW as f64;
                im -= f64::from(*sample) * sin / WINDOW as f64;
            }
            let (ours, theirs) = match band {
                0 => (spectrum[0], 0.0),
                HALF => (spectrum[WINDOW - 1], 0.0),
                _ => (spectrum[2 * band - 1], spectrum[2 * band]),
            };
            assert!((f64::from(ours) - re).abs() < 1e-4 && (f64::from(theirs) - im).abs() < 1e-4, "{band}: {ours} {theirs}, not {re} {im}");
        }
        for (ours, sample) in fft.inverse(&spectrum).iter().zip(&samples) {
            assert!((ours - sample).abs() < 1e-2, "{ours}, not {sample}");
        }
    }
}
