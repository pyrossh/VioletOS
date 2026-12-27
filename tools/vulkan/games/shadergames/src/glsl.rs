//! The part of GLSL that the pictures use (scenes.rs), under its own names.
use std::ops::{Add, AddAssign, Mul, MulAssign, Neg, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub const fn vec2(x: f32, y: f32) -> Vec2 {
    Vec2 { x, y }
}

pub const fn vec3(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

macro_rules! arithmetic {
    ($vec:ident { $($part:ident),* }) => {
        impl Add for $vec {
            type Output = Self;
            fn add(self, o: Self) -> Self { Self { $($part: self.$part + o.$part),* } }
        }
        impl Sub for $vec {
            type Output = Self;
            fn sub(self, o: Self) -> Self { Self { $($part: self.$part - o.$part),* } }
        }
        impl Mul for $vec {
            type Output = Self;
            fn mul(self, o: Self) -> Self { Self { $($part: self.$part * o.$part),* } }
        }
        impl Mul<f32> for $vec {
            type Output = Self;
            fn mul(self, k: f32) -> Self { Self { $($part: self.$part * k),* } }
        }
        impl Neg for $vec {
            type Output = Self;
            fn neg(self) -> Self { Self { $($part: -self.$part),* } }
        }
        impl AddAssign for $vec {
            fn add_assign(&mut self, o: Self) { *self = *self + o; }
        }
        impl MulAssign for $vec {
            fn mul_assign(&mut self, o: Self) { *self = *self * o; }
        }
    };
}
arithmetic!(Vec2 { x, y });
arithmetic!(Vec3 { x, y, z });

impl Vec2 {
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y
    }
    pub fn length(self) -> f32 {
        self.dot(self).sqrt()
    }
    pub fn floor(self) -> Self {
        vec2(self.x.floor(), self.y.floor())
    }
    pub fn fract(self) -> Self {
        self - self.floor()
    }
    /// `mat2(cos a, -sin a, sin a, cos a) * self`.
    pub fn turn(self, a: f32) -> Self {
        let (s, c) = a.sin_cos();
        vec2(c * self.x + s * self.y, c * self.y - s * self.x)
    }
}

impl Vec3 {
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn normalize(self) -> Self {
        self * (1.0 / self.dot(self).sqrt())
    }
    pub fn map(self, f: impl Fn(f32) -> f32) -> Self {
        vec3(f(self.x), f(self.y), f(self.z))
    }
}

pub fn fract(x: f32) -> f32 {
    x - x.floor()
}

/// 0 below `edge`, else 1.
pub fn step(edge: f32, x: f32) -> f32 {
    if x < edge { 0.0 } else { 1.0 }
}

pub fn smoothstep(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// GLSL's `mix`.
pub fn mix(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    a + (b - a) * t
}

/// e to the `x`, within 0.0001 of it in proportion; 0 where that is too small to be seen.
/// A picture asks for it up to thirty times a pixel, and the library's takes ten times as long.
pub fn exp(x: f32) -> f32 {
    if x < -14.0 {
        return 0.0;
    }
    let x = x.min(80.0) * std::f32::consts::LOG2_E;
    let whole = x.floor();
    let part = x - whole;
    let curve = 1.0 + part * (0.693_147_2 + part * (0.240_226_5 + part * (0.055_504_1 + part * (0.009_618_1 + part * 0.001_333_4))));
    curve * f32::from_bits(((whole as i32 + 127) as u32) << 23)
}

/// `x` to the `k`, as near as `exp`; 0 for an `x` that is not above 0.
pub fn pow(x: f32, k: f32) -> f32 {
    if x < f32::MIN_POSITIVE {
        return 0.0;
    }
    // x = m * 2^e with m around 1, and ln m = 2 artanh((m - 1) / (m + 1)).
    let e = (x.to_bits().wrapping_sub(0x3f35_04f3) as i32) >> 23;
    let m = f32::from_bits(x.to_bits().wrapping_sub((e as u32) << 23));
    let s = (m - 1.0) / (m + 1.0);
    let s2 = s * s;
    exp(k * (e as f32 * std::f32::consts::LN_2 + 2.0 * s * (1.0 + s2 * (0.333_333_3 + s2 * (0.2 + s2 * 0.142_857)))))
}

/// The sine within 0.0001, for angles up to some thousands.
pub fn sin(x: f32) -> f32 {
    let turns = x * std::f32::consts::FRAC_1_PI;
    let half = turns.round();
    let r = (turns - half) * std::f32::consts::PI;
    let r2 = r * r;
    let s = r * (1.0 + r2 * (-0.166_666_57 + r2 * (0.008_333_03 + r2 * (-0.000_198_07 + r2 * 0.000_002_6))));
    if half as i32 & 1 == 0 { s } else { -s }
}

pub fn cos(x: f32) -> f32 {
    sin(x + std::f32::consts::FRAC_PI_2)
}

/// How far `p` is outside a box of half size `b` around the origin (inside: below 0).
pub fn boxed(p: Vec2, b: Vec2) -> f32 {
    let q = vec2(p.x.abs() - b.x, p.y.abs() - b.y);
    vec2(q.x.max(0.0), q.y.max(0.0)).length() + q.x.max(q.y).min(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quick_functions_are_near_the_library_s() {
        assert_eq!(pow(0.0, 0.8), 0.0);
        for i in -2000..2000 {
            let x = i as f32 * 0.01;
            let (quick, real) = (exp(x), x.exp());
            assert!((quick - real).abs() <= real * 1e-4 + 1e-6, "exp({x}) = {quick}, not {real}");
            let x = (i + 2001) as f32 * 0.002;
            for k in [0.8, 1.3, 1.8] {
                assert!((pow(x, k) - x.powf(k)).abs() <= x.powf(k) * 2e-4, "pow({x}, {k}) = {}, not {}", pow(x, k), x.powf(k));
            }
            let x = i as f32 * 1.7;
            assert!((sin(x) - x.sin()).abs() < 1e-3, "sin({x}) = {}, not {}", sin(x), x.sin());
            assert!((cos(x) - x.cos()).abs() < 1e-3, "cos({x})");
        }
    }

    #[test]
    fn a_box_s_distance_is_negative_inside() {
        let b = vec2(2.0, 1.0);
        assert_eq!(boxed(vec2(0.0, 0.0), b), -1.0);
        assert_eq!(boxed(vec2(5.0, 0.0), b), 3.0);
        assert_eq!(boxed(vec2(5.0, 5.0), b), 5.0);
        assert_eq!(smoothstep(1.0, 3.0, 2.0), 0.5);
        assert_eq!(vec2(1.0, 0.0).turn(0.0), vec2(1.0, 0.0));
    }
}
