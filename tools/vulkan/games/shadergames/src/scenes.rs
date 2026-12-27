//! The games' pictures in Rust, for a phone or an emulator whose GPU does not have
//! their programs. Each is the fragment shader of the same name, line for line where
//! that is fast enough on a processor.
use crate::glsl::*;

/// What a picture is drawn from: the 64 bytes of push constants of the GPU's program.
#[derive(Clone, Copy, Debug)]
pub struct Push {
    /// Width and height of the picture in pixels.
    pub size: Vec2,
    pub time: f32,
    /// The game's twelve numbers (`Game::uniforms`): `inputData`, `state` and `extra` of the shaders.
    pub game: [f32; 12],
}

impl Push {
    pub fn words(&self) -> [f32; 16] {
        let mut out = [0.0; 16];
        out[..3].copy_from_slice(&[self.size.x, self.size.y, self.time]);
        out[4..].copy_from_slice(&self.game);
        out
    }
}

/// A picture: the colour at `uv`, each part of it from 0 to 1.
pub type Scene = fn(&Push, Vec2) -> Vec3;

const WHITE: Vec3 = vec3(1.0, 1.0, 1.0);

fn grey(v: f32) -> Vec3 {
    vec3(v, v, v)
}

/// The curve every picture ends with: bright colours come near white, never past it.
fn exposed(col: Vec3, k: f32) -> Vec3 {
    col.map(|v| 1.0 - exp(-v * k))
}

fn hash(p: Vec2) -> f32 {
    fract(sin(p.dot(vec2(127.1, 311.7))) * 43758.547)
}

/// A line of light along the edge of a shape `d` away.
fn glow(d: f32, c: Vec3, scale: f32) -> Vec3 {
    c * (exp(-d.abs() * scale) * 0.9 + exp(-d.abs() * scale * 0.18) * 0.13)
}

fn halo(d: f32, c: Vec3) -> Vec3 {
    c * (exp(-d.abs() * 700.0) + 0.14 * exp(-d.abs() * 100.0))
}

/// Neon Run (tools/vulkan/play/scene.frag).
pub fn neon(pc: &Push, uv: Vec2) -> Vec3 {
    let (g, t) = (&pc.game, pc.time);
    let aspect = pc.size.x / pc.size.y;
    let wide = vec2(aspect, 1.0);
    let p = (uv - vec2(0.5, 0.5)) * wide;
    let mut col = mix(vec3(0.009, 0.013, 0.035), vec3(0.045, 0.018, 0.10), uv.y);
    // Moving stars, in two layers.
    for (layer, scale, pace) in [(0.0, 42.0, 2.0), (1.0, 75.0, 5.0)] {
        let st = uv * vec2(1.0, 2.1) * scale + vec2(0.0, -t * pace);
        let seed = hash(st.floor() + vec2(layer, layer) * 73.0);
        if seed >= 0.80 {
            let star = exp(-(st.fract() - vec2(0.5, 0.5)).length() * 70.0);
            col += mix(vec3(0.18, 0.35, 0.65), vec3(0.7, 0.9, 1.0), seed) * star;
        }
    }
    // The sun and the city above the vanishing point.
    const HORIZON: f32 = 0.24;
    if uv.y < HORIZON {
        let sky = (uv - vec2(0.5, 0.172)) * wide;
        col += vec3(0.95, 0.075, 0.3) * exp(-sky.length() * 8.0) + vec3(0.23, 0.055, 0.42) * smoothstep(0.0, 0.2, uv.y);
        let stripe = step(0.01 + smoothstep(0.13, 0.26, uv.y) * 0.49, fract(uv.y * 84.0));
        let sun = 1.0 - smoothstep(0.078, 0.080, sky.length());
        col = mix(col, mix(vec3(3.0, 1.23, 0.18), vec3(2.0, 0.02, 0.27), smoothstep(0.11, 0.22, uv.y)), sun * stripe);
        for i in 0..3 {
            let k = i as f32;
            let cell = uv.x * (20.0 + 8.0 * k) + k + t * (0.24 + 0.11 * k);
            let height = (0.025 + 0.080 * hash(vec2(cell.floor(), k))) * (0.32 + 1.65 * (uv.x - 0.5).abs()) * (1.0 - 0.2 * k);
            if uv.y > HORIZON - height {
                col = vec3(0.105, 0.025, 0.19) * (1.0 / (1.0 + k * 2.0));
                if fract(cell) < 0.08 || uv.y < HORIZON - height + 0.001 {
                    col += vec3(0.24, 0.01, 0.23);
                }
                if fract(uv.y * 126.0) < 0.24 && fract(cell * 3.0) < 0.48 && hash(vec2(cell.floor(), (uv.y * 126.0).floor())) > 0.6 {
                    col += vec3(0.18, 0.41, 0.83);
                }
            }
        }
    }
    // The runway in perspective.
    col += glow(uv.y - HORIZON, vec3(0.8, 0.05, 0.45), 500.0);
    let z = (uv.y - HORIZON).max(0.003);
    let track = (uv.x - 0.5) / z;
    let gx = (fract(track * 2.5 + 0.5) - 0.5).abs();
    let gy = (fract(1.0 / z * 0.77 + g[1] * 4.0) - 0.5).abs();
    let fade = smoothstep(0.24, 0.43, uv.y) * 0.42;
    if fade > 0.0 {
        col += vec3(0.5, 0.21, 0.98) * ((exp(-gx * 120.0) + exp(-gy * 100.0)) * fade);
    }
    col += glow((p.x.abs() - aspect * 0.45).abs(), vec3(0.05, 0.3, 0.6), 450.0) * 0.4;
    // Gates are solid slabs, their gap as wide as the game's.
    for i in 0..3 {
        let (cx, y) = (g[4 + i * 2], g[5 + i * 2]);
        // (A gate's light is gone a tenth of the picture away.)
        if !(0.10..=0.97).contains(&y) || (uv.y - y).abs() > 0.1 {
            continue;
        }
        let left = boxed((uv - vec2((cx - 0.17) * 0.5, y)) * wide, vec2((cx - 0.17) * aspect * 0.5, 0.012));
        let right = boxed((uv - vec2((cx + 0.17 + 1.0) * 0.5, y)) * wide, vec2((1.0 - cx - 0.17) * aspect * 0.5, 0.012));
        let d = left.min(right);
        let hue = mix(vec3(0.02, 0.85, 1.0), vec3(0.68, 0.20, 1.0), i as f32 * 0.5);
        col = mix(col, hue * 0.23, 1.0 - smoothstep(-0.002, 0.001, d));
        col += glow(d, hue, 650.0);
        let line = boxed((uv - vec2(cx, y)) * wide, vec2(0.17 * aspect, 0.001));
        col += hue * (exp(-line.max(0.0) * 900.0) * 0.14);
    }
    // The ship: body, wings, cockpit and exhaust.
    let s = (uv - vec2(g[0], 0.82)) * wide;
    if s.length() < 0.2 {
        let body = (s.x.abs() * 0.9 - s.y * 0.32 - 0.009).max(s.y - 0.02);
        let wing = boxed(vec2(s.x, s.y - s.x.abs() * 0.87), vec2(0.024, 0.006));
        let ship = body.min(wing);
        col += glow(ship, vec3(0.16, 0.82, 1.0), 750.0);
        col = mix(col, mix(vec3(0.17, 0.52, 0.95), vec3(0.97, 1.0, 1.0), step(0.012, s.x.abs())), 1.0 - smoothstep(-0.001, 0.001, ship));
        let cockpit = boxed(s - vec2(0.0, -0.006), vec2(0.004, 0.010));
        col = mix(col, vec3(0.02, 0.18, 0.3), 1.0 - smoothstep(0.0, 0.001, cockpit));
        if s.y >= 0.02 {
            let flame = exp(-(s.x.abs() - 0.012).abs() * 350.0) * exp(-(s.y - 0.02) * 75.0);
            col += vec3(0.5, 0.2, 1.0) * (flame * (1.0 + 0.2 * sin(t * 42.0)));
        }
    }
    // A pulse after each gate.
    col += vec3(0.03, 0.12, 0.14) * g[10];
    if g[3] > 0.5 {
        col = mix(col, vec3(0.35, 0.015, 0.08), 0.4);
    }
    let corner = ((uv - vec2(0.5, 0.5)) * vec2(1.0, 0.8)).length();
    col = col * (1.0 - 0.35 * pow(corner, 1.8));
    exposed(col, 1.35)
}

/// Tide Run (tools/vulkan/app-shader/examples/tide-run): the skiff between paired buoys.
pub fn tide(pc: &Push, uv: Vec2) -> Vec3 {
    let (g, t) = (&pc.game, pc.time);
    let noise = |p: Vec2| fract(sin(p.dot(vec2(93.15, 71.7))) * 15234.4);
    let disc = |p: Vec2, r: f32| 1.0 - smoothstep(r - 0.0015, r + 0.0015, p.length());
    let y = uv.y - g[1] * 0.72;
    let x = uv.x * 0.5;
    let mut sea = mix(vec3(0.018, 0.105, 0.22), vec3(0.03, 0.51, 0.55), uv.y);
    let swell = sin(x * 26.0 + sin(y * 15.0) + t * 0.6) * 0.024 + sin(8.0 * x + y * 14.0) * 0.025;
    let w = vec2(x * 19.0, (y + swell) * 78.0);
    let h = (fract(w.y) - 0.5).abs();
    sea += vec3(0.13, 0.30, 0.30) * (smoothstep(0.70, 0.97, noise(w.floor())) * (1.0 - smoothstep(0.0, 0.17, h)));
    let shore = (x - 0.25).abs() - 0.225 + swell * 0.31;
    sea = mix(sea, vec3(0.96, 0.85, 0.63), smoothstep(0.004, 0.007, shore));
    sea += vec3(0.3, 0.5, 0.45) * exp(-shore.abs() * 280.0);
    for i in 0..3 {
        let gate = vec2(g[4 + i * 2], g[5 + i * 2]);
        if gate.y < 0.0 || (uv.y - gate.y).abs() > 0.06 {
            continue;
        }
        let d = vec2((x - gate.x * 0.5).abs() - 0.085, uv.y - gate.y);
        let line = (d.y + 0.003 * sin(x * 100.0 + t)).abs();
        if d.x > 0.0 {
            sea = mix(sea, vec3(1.0, 0.87, 0.48), 1.0 - smoothstep(0.001, 0.003, line));
        }
        sea = sea * (1.0 - 0.43 * disc(d - vec2(0.003, 0.006), 0.014));
        sea = mix(sea, vec3(1.0, 0.27, 0.09), disc(d, 0.013));
        sea = mix(sea, vec3(1.0, 0.98, 0.88), disc(d, 0.009) - disc(d, 0.004));
    }
    let p = vec2(x - g[0] * 0.5, uv.y - 0.82);
    if p.y > 0.0 {
        let wake = (p.x.abs() - 0.011 - p.y * 0.28 + 0.002 * sin(120.0 * p.y - t * 15.0)).abs();
        sea += vec3(0.55, 0.84, 0.8) * (exp(-wake * 330.0 - p.y * 13.0) * smoothstep(0.0, 0.02, p.y));
    }
    let hull = (p.y.abs() - 0.031).max(p.x.abs() - 0.014 + (-p.y - 0.005).max(0.0) * 0.51);
    sea = mix(sea, vec3(0.97, 0.99, 0.95), 1.0 - smoothstep(-0.001, 0.001, hull));
    sea = mix(sea, vec3(0.97, 0.30, 0.10), 1.0 - smoothstep(-0.005, -0.003, hull));
    sea = mix(sea, vec3(0.09, 0.16, 0.25), disc(p, 0.008));
    if g[3] > 0.5 {
        sea *= vec3(1.0, 0.65, 0.62);
    }
    sea + grey(g[10] * 0.08)
}

/// The prism nearest to `uv` that is still there: its number and where `uv` is from its middle.
fn prism_near(gone: f32, uv: Vec2, wide: Vec2) -> Option<(usize, Vec2)> {
    if !(0.15..0.47).contains(&uv.y) {
        return None;
    }
    let cx = (((uv.x - 0.17) / 0.22 + 0.5).floor() as i32).clamp(0, 3);
    let cy = (((uv.y - 0.25) / 0.12 + 0.5).floor() as i32).clamp(0, 1);
    let i = (cx + cy * 4) as usize;
    let at = vec2(0.17 + cx as f32 * 0.22, 0.25 + cy as f32 * 0.12);
    ((gone + 0.5) as u32 & 1 << i == 0).then_some((i, (uv - at) * wide))
}

/// Prism Bounce (tools/vulkan/sunset/scene.frag without its evening colours).
pub fn prism(pc: &Push, uv: Vec2) -> Vec3 {
    let g = &pc.game;
    let a = pc.size.x / pc.size.y;
    let wide = vec2(a, 1.0);
    let p = (uv - vec2(0.5, 0.5)) * wide;
    let mut col = mix(vec3(0.015, 0.016, 0.045), vec3(0.025, 0.055, 0.10), uv.y);
    let off = uv - vec2(0.5, 0.5);
    let vignette = 1.0 - 0.55 * off.dot(off);
    // Fine diagonal lines behind the field.
    let grid = (vec2(p.x + p.y * 0.3, p.y) * 24.0).fract() - vec2(0.5, 0.5);
    col += vec3(0.018, 0.045, 0.075) * exp(-grid.x.abs().min(grid.y.abs()) * 100.0);
    col += halo(boxed(p - vec2(0.0, 0.01), vec2(a * 0.475, 0.40)), vec3(0.05, 0.2, 0.4)) * 0.5;
    // The prisms: a chamfered silhouette, lit from above.
    if let Some((i, q)) = prism_near(g[4], uv, wide) {
        let d = boxed(q, vec2(0.068 * a - 0.006, 0.022)) - 0.006;
        let turn = i as f32 * 0.6;
        let hue = grey(0.55) + vec3(cos(turn), cos(2.0 + turn), cos(4.0 + turn)) * 0.45;
        col += halo(d, hue) * 0.6;
        let facet = 0.55 + 0.5 * (-q.y / 0.028).clamp(0.0, 1.0) + 0.13 * sin(q.x * 95.0 + i as f32);
        col = mix(col, hue * facet, 1.0 - smoothstep(-0.001, 0.001, d));
        // A thin line inside makes it read as cut glass.
        col += hue * (exp(-(d + 0.004).abs() * 1200.0) * 0.35);
        col += grey(1.4 * exp(-(q - vec2(-0.019, -0.016)).length() * 550.0));
    }
    let d = boxed((uv - vec2(g[0], 0.87)) * wide, vec2(0.13 * a - 0.005, 0.005)) - 0.005;
    col += halo(d, vec3(0.09, 0.72, 1.0));
    col = mix(col, vec3(0.3, 0.85, 1.0), 1.0 - smoothstep(-0.001, 0.001, d));
    col += vec3(0.5, 0.8, 1.0) * exp(-(d + 0.003).abs() * 1500.0);
    // The ball, and its trail along its way.
    let b = (uv - vec2(g[1], g[2])) * wide;
    let velocity = vec2(g[8], g[9]) * wide;
    let k = (b.dot(-velocity) / velocity.dot(velocity).max(0.001)).clamp(0.0, 0.13);
    col += vec3(0.6, 0.15, 1.0) * (exp(-(b + velocity * k).length() * 380.0) * exp(-k * 18.0) * 0.65);
    let sphere = b.length() - 0.014;
    col += halo(sphere, vec3(0.7, 0.4, 1.0));
    if sphere < 0.001 {
        let normal = b * (1.0 / 0.014);
        let shine = (1.0 - (normal - vec2(-0.3, -0.35)).length()).max(0.0);
        let ball = mix(vec3(0.35, 0.12, 0.65), vec3(0.8, 0.65, 1.0), (1.0 - normal.y * 0.5).clamp(0.0, 1.0)) + grey(shine * shine * shine);
        col = mix(col, ball, 1.0 - smoothstep(-0.001, 0.001, sphere));
    }
    col += vec3(0.05, 0.075, 0.10) * g[6];
    if g[3] > 0.5 {
        col = mix(col, vec3(0.25, 0.02, 0.09), 0.4);
    }
    exposed(col * vignette, 1.5)
}

/// Sunset Prism (tools/vulkan/sunset/scene.frag): Prism Bounce in warm colours.
pub fn sunset(pc: &Push, uv: Vec2) -> Vec3 {
    let c = prism(pc, uv);
    vec3(pow(c.z, 0.85) * 1.15, pow(c.y, 1.05) * 0.90, pow(c.x, 1.3) * 0.65)
}

/// Aurora Bounce (tools/vulkan/app-shader/examples/prism-aurora).
pub fn aurora(pc: &Push, uv: Vec2) -> Vec3 {
    let (g, t) = (&pc.game, pc.time);
    let a = pc.size.x / pc.size.y;
    let wide = vec2(a, 1.0);
    let mut col = mix(vec3(0.006, 0.025, 0.035), vec3(0.02, 0.045, 0.10), uv.y);
    let ribbon = uv.x - 0.5 - 0.18 * sin(uv.y * 4.0 + t * 0.13) - 0.08 * sin(uv.y * 13.0 - t * 0.1);
    col += vec3(0.02, 0.12, 0.10) * (exp(-ribbon.abs() * 16.0) * (0.55 + 0.45 * sin(uv.y * 60.0 + t)));
    col += vec3(0.10, 0.035, 0.16) * exp(-(ribbon - 0.13).abs() * 30.0);
    let star = uv * vec2(39.0, 80.0);
    if hash(star.floor()) >= 0.85 {
        let q = star.fract() - vec2(0.5, 0.5);
        col += vec3(0.35, 0.6, 0.65) * exp(-q.dot(q) * 800.0);
    }
    let rim = boxed((uv - vec2(0.5, 0.50)) * wide, vec2(a * 0.47, 0.38));
    col += vec3(0.1, 0.23, 0.27) * exp(-rim.abs() * 600.0);
    if let Some((i, p)) = prism_near(g[4], uv, wide) {
        let dist = boxed(p, vec2(0.068 * a - 0.007, 0.021)) - 0.007;
        let hue = mix(vec3(0.10, 0.7, 0.56), vec3(0.40, 0.18, 0.67), i as f32 / 7.0);
        col += hue * (exp(-dist.max(0.0) * 230.0) * 0.10);
        if dist < 0.001 {
            let n = vec3(p.x / 0.04, p.y / 0.03, (1.0 - p.dot(p) * 225.0).max(0.1).sqrt()).normalize();
            let shine = n.dot(vec3(-0.379049, -0.530669, 0.758098)).max(0.0);
            let body = hue * (0.22 + 0.65 * n.z.max(0.0)) + vec3(1.0, 0.9, 0.7) * shine.powi(20);
            col = mix(col, body, 1.0 - smoothstep(-0.001, 0.001, dist));
        }
        col += vec3(0.5, 0.75, 0.6) * (exp(-(dist + 0.003).abs() * 1500.0) * 0.3);
    }
    let paddle = boxed((uv - vec2(g[0], 0.87)) * wide, vec2(0.13 * a - 0.005, 0.006)) - 0.005;
    col = mix(col, vec3(0.65, 0.40, 0.17), 1.0 - smoothstep(0.0, 0.001, paddle));
    col += vec3(0.8, 0.52, 0.22) * (exp(-paddle.abs() * 800.0) * 0.4);
    let b = (uv - vec2(g[1], g[2])) * wide;
    let radius = b.length();
    let velocity = vec2(g[8], g[9]) * wide;
    let tail = (-b.dot(velocity) / velocity.dot(velocity).max(0.01)).clamp(0.0, 0.12);
    col += vec3(0.2, 0.8, 0.6) * (exp(-(b + velocity * tail).length() * 350.0) * exp(-tail * 22.0) * 0.4);
    if radius < 0.015 {
        let shine = (1.0 - (b * (1.0 / 0.014) - vec2(-0.3, -0.3)).length()).max(0.0);
        let ball = vec3(0.35, 0.9, 0.7) * (1.0 - radius * 15.0) + grey(shine.powi(5));
        col = mix(col, ball, 1.0 - smoothstep(0.013, 0.014, radius));
    }
    col += vec3(0.15, 0.8, 0.6) * (exp(-(radius - 0.014).abs() * 550.0) * 0.6);
    // A dashed orbit round the ball, and a glow round the paddle.
    if radius < 0.055 {
        let orbit = (b * vec2(1.0, 0.85)).length() - 0.027 - 0.004 * sin(t * 3.0);
        let dash = step(0.3, fract(b.y.atan2(b.x) * 2.55 + t));
        col += vec3(0.3, 0.65, 1.0) * (exp(-orbit.abs() * 1400.0) * dash * 0.8);
    }
    col += vec3(0.035, 0.08, 0.12) * (exp(-(uv.x - g[0]).abs() * 18.0) * exp(-(uv.y - 0.86).abs() * 45.0));
    col += vec3(0.02, 0.06, 0.04) * g[6];
    if g[3] > 0.5 {
        col *= vec3(0.7, 0.4, 0.6);
    }
    exposed(col, 1.6)
}

/// Lacuna Lander (tools/vulkan/app-shader/examples/moon-lacuna): dusk under a ringed planet.
pub fn lacuna(pc: &Push, uv: Vec2) -> Vec3 {
    let g = &pc.game;
    let px = uv * vec2(720.0, 1600.0);
    let mut col = mix(vec3(0.025, 0.055, 0.10), vec3(0.17, 0.16, 0.24), uv.y);
    let stars = uv * vec2(37.0, 70.0);
    if hash(stars.floor()) >= 0.75 {
        let f = stars.fract() - vec2(0.5, 0.5);
        col += vec3(0.7, 0.8, 1.0) * (exp(-f.dot(f) * 650.0) * 0.6);
    }
    let moon = (uv - vec2(0.78, 0.28)) * vec2(0.5, 1.0);
    let radial = moon.length();
    let bands = 0.8 + 0.12 * sin(moon.y * 140.0 + sin(moon.x * 50.0) * 0.6);
    let gas = vec3(0.82, 0.47, 0.24) * (bands * (0.5 + 0.5 * (1.0 - radial * radial / 0.0169).max(0.0).sqrt()));
    col = mix(col, gas, 1.0 - smoothstep(0.128, 0.130, radial));
    if moon.y >= 0.0 {
        let ring = ((moon * vec2(1.0, 3.0)).length() - 0.165).abs() - 0.008;
        col += vec3(0.35, 0.22, 0.14) * exp(-ring.max(0.0) * 600.0);
    }
    let far = 0.66 + 0.036 * sin(uv.x * 15.0) + 0.01 * sin(uv.x * 31.0);
    col = mix(col, vec3(0.10, 0.12, 0.19), smoothstep(far, far + 0.002, uv.y));
    let near = 0.74 + 0.032 * cos(uv.x * 20.0) + 0.01 * sin(uv.x * 43.0);
    col = mix(col, vec3(0.07, 0.09, 0.14), smoothstep(near, near + 0.002, uv.y));
    let ground = crate::games::Lander::ground(px.x) / 1600.0;
    if uv.y > ground {
        col = vec3(0.16, 0.17, 0.21) * (1.0 - 0.3 * (uv.y - ground));
    }
    col += vec3(0.40, 0.43, 0.5) * exp(-(uv.y - ground).abs() * 1100.0);
    let deck = boxed((px - vec2(360.0, 1280.0)) * (1.0 / 720.0), vec2(0.15, 0.005));
    col += vec3(0.15, 0.9, 0.78) * exp(-deck.abs() * 950.0);
    let s = (px - vec2(g[0], g[1]) * vec2(720.0, 1600.0)).turn(g[2]);
    let hull = boxed(s, vec2(15.0, 16.0));
    let legs = boxed(s - vec2(-23.0, 18.0), vec2(4.0, 7.0)).min(boxed(s - vec2(23.0, 18.0), vec2(4.0, 7.0)));
    col = mix(col, vec3(0.8, 0.77, 0.65), 1.0 - smoothstep(0.0, 1.0, hull.min(legs)));
    let window = boxed(s - vec2(0.0, -4.0), vec2(7.0, 6.0));
    col = mix(col, vec3(0.08, 0.3, 0.39), 1.0 - smoothstep(0.0, 0.8, window));
    if s.y >= 18.0 && g[3] > 0.0 {
        col += vec3(0.25, 0.65, 1.2) * (exp(-s.x.abs() * 0.18) * exp(-(s.y - 18.0) * 0.05) * g[3]);
    }
    if uv.x > 0.04 && uv.x < 0.048 && uv.y > 0.67 - 0.3 * g[4] && uv.y < 0.67 {
        col += vec3(0.15, 0.8, 0.7);
    }
    if g[5] > 0.5 {
        col += mix(vec3(0.08, 0.0, 0.025), vec3(0.0, 0.12, 0.07), g[6]);
    }
    exposed(col, 1.6)
}

/// Eclipse Lander (tools/vulkan/app-shader/examples/moon-eclipse): before dawn, under a cratered globe.
pub fn eclipse(pc: &Push, uv: Vec2) -> Vec3 {
    fn hash(p: Vec2) -> f32 {
        let a = vec3(p.x * 0.1031, p.y * 0.11369, p.x * 0.13787).map(fract);
        let k = a.dot(vec3(a.y, a.z, a.x) + WHITE * 19.19);
        let a = a + grey(k);
        fract((a.x + a.y) * a.z)
    }
    fn noise(p: Vec2) -> f32 {
        let (i, f) = (p.floor(), p.fract());
        let f = vec2(f.x * f.x * (3.0 - 2.0 * f.x), f.y * f.y * (3.0 - 2.0 * f.y));
        let above = lerp(hash(i), hash(i + vec2(1.0, 0.0)), f.x);
        let below = lerp(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), f.x);
        lerp(above, below, f.y)
    }
    fn line(p: Vec2, a: Vec2, b: Vec2, w: f32) -> f32 {
        let v = b - a;
        (p - a - v * ((p - a).dot(v) / v.dot(v)).clamp(0.0, 1.0)).length() - w
    }
    let (g, t) = (&pc.game, pc.time);
    let px = uv * vec2(720.0, 1600.0);
    let par = (g[0] - 0.5) * 0.022;
    let mut col = Vec3::default();
    if uv.y < 0.65 {
        // Indigo and rose clouds, and two layers of stars.
        col = mix(vec3(0.016, 0.023, 0.065), vec3(0.19, 0.055, 0.15), pow(uv.y, 0.8));
        let clouds = noise(vec2(uv.x * 3.0 + uv.y * 2.0, uv.y * 5.0));
        col += vec3(0.035, 0.04, 0.10) * (clouds * clouds * clouds);
        col += vec3(0.035, 0.075, 0.11) * exp(-((uv - vec2(0.22, 0.44)) * vec2(1.0, 2.0)).length() * 4.0);
        for layer in [0.0, 1.0] {
            let st = (uv + vec2(par * 0.2, 0.0)) * vec2(37.0, 80.0) * (1.0 + layer * 0.65);
            let q = st.fract() - vec2(0.5, 0.5);
            let point = 1.0 - q.dot(q) * 360.0;
            if point > 0.0 {
                let h = hash(st.floor() + vec2(layer, layer) * 7.0);
                col += mix(vec3(0.40, 0.65, 1.0), vec3(1.0, 0.7, 0.4), h) * (point * step(0.55, h) * (1.0 + 0.16 * sin(t * 0.8 + h * 25.0)));
            }
        }
        // The globe: a lit crescent and a soft edge.
        const RADIUS: f32 = 0.082;
        let mp = (uv - vec2(0.76 + par * 0.3, 0.26)) * vec2(0.45, 1.0);
        let md = mp.length() - RADIUS;
        if md < 0.008 {
            let q = mp * (1.0 / RADIUS);
            let n = vec3(q.x, q.y, (1.0 - q.dot(q)).max(0.0).sqrt());
            let lit = n.dot(vec3(-0.7, -0.4, 0.65).normalize()).max(0.0);
            let texture = noise(q * 12.0) * 0.6 + noise(q * 34.0) * 0.25;
            let cells = q * 9.0;
            let edge = ((cells.fract() - vec2(0.5, 0.5)).length() - 0.21 - hash(cells.floor()) * 0.12) * 16.0;
            let rock = vec3(0.36, 0.43, 0.53) * (0.5 + texture - exp(-edge * edge) * 0.16);
            col = mix(col, rock * (0.09 + lit * 1.4), 1.0 - smoothstep(-0.0005, 0.0008, md));
            col += vec3(0.12, 0.23, 0.4) * (exp(-md.abs() * 850.0) * 0.35);
        }
    }
    if uv.y > 0.55 {
        // Three ranges of mountains, moving a little with the flight.
        for k in [0.0, 1.0, 2.0] {
            let x = uv.x + par * (0.4 + k * 0.3);
            let ridge = 0.60 + k * 0.065 + 0.024 * sin(x * (12.0 + k * 5.0) + k * 2.0) + 0.012 * sin(x * (39.0 + k * 7.0));
            let grain = hash(vec2(x * 145.0, uv.y * 290.0).floor()) * 0.012;
            let rock = mix(vec3(0.16, 0.13, 0.26), vec3(0.085, 0.075, 0.16), k * 0.4) + grey(grain);
            col = mix(col, rock, smoothstep(ridge, ridge + 0.0015, uv.y));
            col += vec3(0.28, 0.17, 0.36) * (exp(-(uv.y - ridge).abs() * 1300.0) * 0.28);
        }
        let ground = crate::games::Lander::ground(px.x) / 1600.0;
        if uv.y > ground {
            let grain = noise(px * 0.065) * 0.55 + noise(px * 0.19) * 0.25;
            col = (vec3(0.12, 0.10, 0.19) + vec3(0.12, 0.085, 0.12) * grain) * (0.6 + 0.4 * exp(-(uv.y - ground) * 10.0));
        }
        col += vec3(0.52, 0.32, 0.48) * exp(-(uv.y - ground).abs() * 1500.0);
        // The deck and its lights.
        let pad = boxed((px - vec2(360.0, 1280.0)) * (1.0 / 720.0), vec2(0.145, 0.006));
        col = mix(col, vec3(0.11, 0.28, 0.32), 1.0 - smoothstep(0.0, 0.001, pad));
        col += vec3(0.1, 0.7, 0.9) * (exp(-pad.abs() * 900.0) * 0.7);
        let i = ((px.x - 270.0) / 45.0).round().clamp(0.0, 4.0);
        let beacon = (px - vec2(270.0 + i * 45.0, 1276.0)) * (1.0 / 720.0);
        col += vec3(0.22, 1.0, 0.65) * (exp(-beacon.length() * 1000.0) * 2.0);
    }
    col += vec3(0.025, 0.08, 0.085) * (exp(-(uv.x - 0.5).abs() * 30.0) * exp(-(uv.y - 0.76).abs() * 28.0));
    // The lander, in the pixels of the game.
    let s = px - vec2(g[0], g[1]) * vec2(720.0, 1600.0);
    if s.dot(s) < 170.0 * 170.0 {
        let s = s.turn(g[2]);
        let cabin = (s.x.abs() * 0.75 + s.y * 0.26 - 15.0).max(-s.y - 18.0);
        let tank = boxed(s - vec2(0.0, 8.0), vec2(19.0, 7.0));
        let struts = line(s, vec2(-13.0, 10.0), vec2(-28.0, 23.0), 2.0).min(line(s, vec2(13.0, 10.0), vec2(28.0, 23.0), 2.0));
        let feet = boxed(s - vec2(-28.0, 23.0), vec2(7.0, 2.0)).min(boxed(s - vec2(28.0, 23.0), vec2(7.0, 2.0)));
        let shell = vec3(0.58, 0.65, 0.75) + grey(0.24 * (-s.y / 25.0).clamp(0.0, 1.0));
        col = mix(col, shell, 1.0 - smoothstep(-0.4, 0.6, cabin.min(tank)));
        col = mix(col, vec3(0.94, 0.65, 0.29), 1.0 - smoothstep(-0.4, 0.6, struts.min(feet)));
        let window = boxed(s - vec2(0.0, -7.0), vec2(6.0, 6.0));
        col = mix(col, vec3(0.025, 0.15, 0.25), 1.0 - smoothstep(-0.3, 0.5, window));
        col += vec3(0.05, 0.3, 0.4) * (exp(-window.abs() * 1.5) * 0.4);
        col = mix(col, vec3(0.16, 0.17, 0.25), 1.0 - smoothstep(-0.4, 0.6, boxed(s - vec2(0.0, 18.0), vec2(6.0, 4.0))));
        if g[3] > 0.0 {
            if s.y >= 21.0 {
                let flame = exp(-s.x.abs() / (4.0 + (s.y - 21.0) * 0.14)) * exp(-(s.y - 21.0) * 0.055) * g[3];
                col += vec3(0.65, 0.32, 1.2) * (flame * (1.0 + 0.1 * sin(t * 62.0)));
            }
            col += vec3(0.02, 0.015, 0.05) * (exp(-s.length() * 0.025) * g[3]);
        }
    }
    // The fuel, outside the field of play.
    let fuel = boxed((uv - vec2(0.045, 0.5)) * vec2(0.45, 1.0), vec2(0.003, 0.15));
    col += vec3(0.1, 0.25, 0.4) * exp(-fuel.abs() * 1300.0);
    if uv.x > 0.040 && uv.x < 0.050 && uv.y > 0.65 - 0.30 * g[4] && uv.y < 0.65 {
        col += vec3(0.12, 0.7, 0.85) * step(0.18, fract(uv.y * 90.0));
    }
    if g[5] > 0.5 {
        col += vec3(0.10, 0.015, 0.035) * (1.0 - g[6]) + vec3(0.01, 0.12, 0.08) * g[6];
    }
    exposed(col, 1.5)
}
