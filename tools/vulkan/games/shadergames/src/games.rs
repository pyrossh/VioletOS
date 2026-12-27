//! The rules of the three games. Each keeps its state in numbers only and hands
//! twelve of them to its picture, whichever way that is drawn (scenes.rs, or a
//! program on the GPU: tools/vulkan/README.md).
//!
//! Positions are parts of the picture, 0 to 1 from the top left.

/// The longest step of a game: a slow frame must not throw the player through a wall.
const LONGEST: f32 = 0.05;

pub trait Game {
    fn reset(&mut self);
    /// `dt` seconds later, with the finger at `x` if it is `down`.
    fn update(&mut self, dt: f32, x: f32, down: bool);
    /// The twelve numbers of the picture, `Push` words 4 to 15.
    fn uniforms(&self) -> [f32; 12];
    fn score(&self) -> i32;
    fn over(&self) -> bool;
}

/// Neon Run and Tide Run: steer through the gaps of gates that come nearer and nearer.
#[derive(Clone, Debug, Default)]
pub struct Runner {
    ship: f32,
    clock: f32,
    travel: f32,
    flash: f32,
    score: i32,
    dead: bool,
}

impl Runner {
    pub fn new() -> Self {
        let mut me = Self::default();
        me.reset();
        me
    }

    /// Where the gap of gate `n` is.
    fn center(n: i32) -> f32 {
        0.5 + 0.26 * (n as f32 * 2.399963).sin()
    }
}

impl Game for Runner {
    fn reset(&mut self) {
        *self = Self { ship: 0.5, ..Self::default() };
    }

    fn update(&mut self, dt: f32, x: f32, down: bool) {
        if self.dead {
            return;
        }
        let dt = dt.clamp(0.0, LONGEST);
        let old = self.travel;
        if down {
            self.ship += (x.clamp(0.08, 0.92) - self.ship) * (dt * 18.0).min(1.0);
        }
        self.clock += dt;
        self.travel += dt * (0.24 + (self.score as f32 * 0.003).min(0.12));
        self.flash = (self.flash - dt * 3.0).max(0.0);
        // A gate is at y = .08 + phase * .72 and the ship at .82.
        let crossing = (0.82 - 0.08) / 0.72;
        for n in old.floor() as i32 - 1..old.floor() as i32 + 3 {
            if n >= 0 && old - (n as f32) < crossing && self.travel - n as f32 >= crossing {
                if (self.ship - Self::center(n)).abs() > 0.14 {
                    self.dead = true;
                    self.flash = 1.0;
                    return;
                }
                self.score += 1;
                self.flash = 0.6;
            }
        }
    }

    fn uniforms(&self) -> [f32; 12] {
        let mut out = [0.0; 12];
        out[..4].copy_from_slice(&[self.ship, self.travel, self.score as f32, f32::from(self.dead)]);
        for i in 0..3 {
            let n = self.travel.floor() as i32 + i - 1;
            out[4 + i as usize * 2] = Self::center(n);
            out[5 + i as usize * 2] = if n < 0 { -1.0 } else { 0.08 + (self.travel - n as f32) * 0.72 };
        }
        out[10] = self.flash;
        out[11] = self.clock;
        out
    }

    fn score(&self) -> i32 {
        self.score
    }

    fn over(&self) -> bool {
        self.dead
    }
}

/// Prism, Sunset and Aurora Bounce: a ball, a paddle and eight prisms.
#[derive(Clone, Debug, Default)]
pub struct Bounce {
    paddle: f32,
    ball: [f32; 2],
    speed: [f32; 2],
    clock: f32,
    flash: f32,
    /// A bit for every prism that is gone.
    gone: u32,
    score: i32,
    dead: bool,
}

impl Bounce {
    pub fn new() -> Self {
        let mut me = Self::default();
        me.reset();
        me
    }

    /// The first prism the ball is on.
    fn hit(&self) -> Option<u32> {
        (0..8).find(|&i| {
            let at = [0.17 + (i % 4) as f32 * 0.22, 0.25 + (i / 4) as f32 * 0.12];
            self.gone & 1 << i == 0 && (self.ball[0] - at[0]).abs() < 0.078 && (self.ball[1] - at[1]).abs() < 0.038
        })
    }
}

impl Game for Bounce {
    fn reset(&mut self) {
        *self = Self { paddle: 0.5, ball: [0.5, 0.67], speed: [0.23, -0.38], ..Self::default() };
    }

    fn update(&mut self, dt: f32, x: f32, down: bool) {
        if self.dead {
            return;
        }
        let dt = dt.clamp(0.0, LONGEST);
        if down {
            self.paddle = x.clamp(0.14, 0.86);
        }
        self.clock += dt;
        self.flash = (self.flash - dt * 3.0).max(0.0);
        // In small steps, so the ball cannot pass through the thin paddle or a prism.
        let steps = ((dt / 0.005).ceil() as i32).max(1);
        let h = dt / steps as f32;
        for _ in 0..steps {
            let before = self.ball[1];
            self.ball[0] += self.speed[0] * h;
            self.ball[1] += self.speed[1] * h;
            if self.ball[0] < 0.035 {
                self.ball[0] = 0.035;
                self.speed[0] = self.speed[0].abs();
            }
            if self.ball[0] > 0.965 {
                self.ball[0] = 0.965;
                self.speed[0] = -self.speed[0].abs();
            }
            if self.ball[1] < 0.13 {
                self.ball[1] = 0.13;
                self.speed[1] = self.speed[1].abs();
            }
            let off = self.ball[0] - self.paddle;
            if self.speed[1] > 0.0 && before < 0.843 && self.ball[1] >= 0.843 && off.abs() < 0.15 {
                self.ball[1] = 0.842;
                self.speed = [off * 3.1, -(0.40 + self.score as f32 * 0.012).min(0.75)];
                self.flash = 0.6;
            }
            if self.ball[1] > 1.02 {
                self.dead = true;
                return;
            }
            if let Some(i) = self.hit() {
                self.gone |= 1 << i;
                self.speed[1] = -self.speed[1];
                self.score += 1;
                self.flash = 1.0;
            }
            if self.gone == 0xff {
                self.gone = 0;
                self.ball[1] = 0.56;
                self.speed[1] = self.speed[1].abs();
            }
        }
    }

    fn uniforms(&self) -> [f32; 12] {
        [
            self.paddle, self.ball[0], self.ball[1], f32::from(self.dead),
            self.gone as f32, self.score as f32, self.flash, self.clock,
            self.speed[0], self.speed[1], 0.0, 0.0,
        ]
    }

    fn score(&self) -> i32 {
        self.score
    }

    fn over(&self) -> bool {
        self.dead
    }
}

/// The Moon Landers: hold a side to lean and burn, and land slowly on the deck.
///
/// Adapted from wonderdawg's MIT-licensed VioletOS Moon Lander (LICENSE-MOON-LANDER):
/// its attitude controller, thrust, burn rate and landing limits. In pixels of 720 x 1600.
#[derive(Clone, Debug, Default)]
pub struct Lander {
    at: [f32; 2],
    speed: [f32; 2],
    angle: f32,
    omega: f32,
    fuel: f32,
    clock: f32,
    firing: bool,
    ended: bool,
    landed: bool,
    points: i32,
}

impl Lander {
    pub fn new() -> Self {
        let mut me = Self::default();
        me.reset();
        me
    }

    pub fn ground(x: f32) -> f32 {
        if x > 250.0 && x < 470.0 {
            return 1280.0;
        }
        1310.0 + 38.0 * (x * 0.018).sin() + 22.0 * (x * 0.041).sin()
    }
}

impl Game for Lander {
    fn reset(&mut self) {
        *self = Self { at: [360.0, 310.0], speed: [0.0, 8.0], fuel: 100.0, ..Self::default() };
    }

    fn update(&mut self, dt: f32, x: f32, down: bool) {
        const GRAVITY: f32 = 58.0;
        if self.ended {
            return;
        }
        let dt = dt.clamp(0.0, LONGEST);
        self.clock += dt;
        let target = if down { ((x - 0.5) * 2.0).clamp(-1.0, 1.0) * 0.68 } else { 0.0 };
        let error = target - self.angle;
        self.omega = (self.omega + (error * 16.0 - self.omega * 6.4) * dt).clamp(-3.8, 3.8);
        self.angle = (self.angle + self.omega * dt).clamp(-0.78, 0.78);
        self.speed[1] += GRAVITY * dt;
        self.firing = down && self.fuel > 0.0;
        if self.firing {
            self.speed[0] += self.angle.sin() * GRAVITY * 2.48 * dt;
            self.speed[1] -= self.angle.cos() * GRAVITY * 2.48 * dt;
            self.fuel = (self.fuel - 8.6 * dt).max(0.0);
        }
        self.at[0] += self.speed[0] * dt;
        self.at[1] += self.speed[1] * dt;
        if self.at[0] < 20.0 {
            self.at[0] = 20.0;
            self.speed[0] = self.speed[0].abs() * 0.25;
        }
        if self.at[0] > 700.0 {
            self.at[0] = 700.0;
            self.speed[0] = -self.speed[0].abs() * 0.25;
        }
        if self.at[1] < 170.0 {
            self.at[1] = 170.0;
            self.speed[1] = self.speed[1].max(0.0);
        }
        let ground = Self::ground(self.at[0]);
        if self.at[1] + 23.0 >= ground {
            self.at[1] = ground - 23.0;
            self.ended = true;
            self.landed = self.at[0] > 270.0 && self.at[0] < 450.0
                && self.speed[1] <= 48.0 && self.speed[0].abs() <= 28.0
                && self.angle.abs() * 57.29578 <= 20.0;
            self.points = if self.landed { 1000 + (self.fuel * 10.0) as i32 } else { 0 };
            self.firing = false;
        }
    }

    fn uniforms(&self) -> [f32; 12] {
        [
            self.at[0] / 720.0, self.at[1] / 1600.0, self.angle, f32::from(self.firing),
            self.fuel / 100.0, f32::from(self.ended), f32::from(self.landed), self.speed[1],
            self.speed[0], self.clock, self.points as f32, 0.0,
        ]
    }

    fn score(&self) -> i32 {
        self.points
    }

    fn over(&self) -> bool {
        self.ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    /// Plays until the game ends or for `seconds`; `finger` steers by the picture's numbers.
    fn play(game: &mut dyn Game, seconds: f32, finger: impl Fn([f32; 12]) -> (f32, bool)) -> f32 {
        let mut t = 0.0;
        while t < seconds && !game.over() {
            let (x, down) = finger(game.uniforms());
            game.update(DT, x, down);
            t += DT;
        }
        t
    }

    #[test]
    fn the_runner_ends_at_a_gate_it_misses_and_scores_those_it_passes() {
        let mut game = Runner::new();
        // Held at the edge: the first gate's gap is in the middle.
        play(&mut game, 60.0, |_| (0.0, true));
        assert!(game.over() && game.score() == 0);
        game.reset();
        assert!(!game.over() && game.uniforms()[1] == 0.0);
        // Steered to the gap of the nearest gate ahead of the ship.
        play(&mut game, 30.0, |u| {
            let ahead = (0..3).filter(|i| u[5 + i * 2] >= 0.0 && u[5 + i * 2] < 0.82).max_by(|&a, &b| u[5 + a * 2].total_cmp(&u[5 + b * 2]));
            (ahead.map_or(0.5, |i| u[4 + i * 2]), true)
        });
        assert!(!game.over() && game.score() >= 6, "{} gates", game.score());
    }

    #[test]
    fn the_ball_breaks_prisms_and_all_eight_come_back() {
        let mut game = Bounce::new();
        play(&mut game, 60.0, |_| (0.14, true));
        assert!(game.over(), "the ball is lost when the paddle stays away");
        game.reset();
        // Off the paddle's middle, now to one side and now to the other: all of them are reached.
        play(&mut game, 300.0, |u| (u[1] + if u[7] % 7.0 < 3.5 { 0.07 } else { -0.05 }, true));
        assert!(!game.over() && game.score() > 8, "{} prisms", game.score());
        assert_eq!(game.uniforms()[4] as u32, game.gone);
        assert_eq!(game.gone.count_ones(), game.score() as u32 % 8);
    }

    #[test]
    fn a_slow_landing_counts_and_a_fall_does_not() {
        let mut game = Lander::new();
        play(&mut game, 60.0, |_| (0.5, false));
        assert!(game.over() && game.score() == 0 && game.uniforms()[6] == 0.0);
        game.reset();
        play(&mut game, 60.0, |u| (0.5, u[7] > 42.0));
        assert!(game.over() && game.uniforms()[6] == 1.0, "{:?}", game.uniforms());
        assert!(game.score() > 1000 && game.score() < 2000);
        // Over the hills beside the deck it is no landing, however slow.
        game.reset();
        play(&mut game, 60.0, |u| (0.5 + (0.75 - u[0]) - u[8] * 0.01, u[7] > 42.0 || u[0] < 0.7));
        assert!(game.over() && game.score() == 0);
    }

    #[test]
    fn a_long_frame_is_cut_and_time_never_runs_back() {
        let (mut long, mut cut, mut back) = (Runner::new(), Runner::new(), Runner::new());
        long.update(9.0, 0.5, false);
        cut.update(LONGEST, 0.5, false);
        back.update(-1.0, 0.5, false);
        assert_eq!(long.uniforms(), cut.uniforms());
        assert_eq!(back.uniforms(), Runner::new().uniforms());
    }
}
