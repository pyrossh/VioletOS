//! A lit, textured cube and a translucent triangle, turning, drawn by the Moto G Play's
//! Adreno 610 through /dev/violet/gpu. It writes what the GPU offers and how long frames take
//! to the log ("gputest: ..."), and never falls back to drawing in software.
use std::time::{Duration, Instant};
use violet::device::{self, Screen};
use violet::gpu::{self, Buffer, ColorVertex, Gpu, LitVertex, Mat4, PassBuilder, Target, Texture, Uniforms};

const W: u32 = 720;
const H: u32 = 1600;
/// The checker texture's side in pixels.
const CHECKER: u32 = 64;
/// Frames in one line of the log.
const WINDOW: u32 = 60;

fn cube() -> (Vec<LitVertex>, Vec<u16>) {
    // (normal, corners, colour)
    let faces: [([f32; 3], [[f32; 3]; 4], [f32; 4]); 6] = [
        ([0.0, 0.0, 1.0], [[-1.0, -1.0, 1.0], [1.0, -1.0, 1.0], [1.0, 1.0, 1.0], [-1.0, 1.0, 1.0]], [0.40, 0.92, 1.00, 1.0]),
        ([0.0, 0.0, -1.0], [[1.0, -1.0, -1.0], [-1.0, -1.0, -1.0], [-1.0, 1.0, -1.0], [1.0, 1.0, -1.0]], [0.72, 0.44, 1.00, 1.0]),
        ([1.0, 0.0, 0.0], [[1.0, -1.0, 1.0], [1.0, -1.0, -1.0], [1.0, 1.0, -1.0], [1.0, 1.0, 1.0]], [1.00, 0.35, 0.68, 1.0]),
        ([-1.0, 0.0, 0.0], [[-1.0, -1.0, -1.0], [-1.0, -1.0, 1.0], [-1.0, 1.0, 1.0], [-1.0, 1.0, -1.0]], [0.38, 1.00, 0.62, 1.0]),
        ([0.0, 1.0, 0.0], [[-1.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, -1.0], [-1.0, 1.0, -1.0]], [1.00, 0.84, 0.32, 1.0]),
        ([0.0, -1.0, 0.0], [[-1.0, -1.0, -1.0], [1.0, -1.0, -1.0], [1.0, -1.0, 1.0], [-1.0, -1.0, 1.0]], [0.32, 0.56, 1.00, 1.0]),
    ];
    let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for (norm, corners, color) in faces {
        let first = vertices.len() as u16;
        vertices.extend(corners.iter().zip(uvs).map(|(&pos, uv)| LitVertex { pos, norm, uv, color }));
        indices.extend([0, 1, 2, 0, 2, 3].map(|k| first + k));
    }
    (vertices, indices)
}

fn checker() -> Vec<u8> {
    let mut rgba = Vec::with_capacity((CHECKER * CHECKER * 4) as usize);
    for y in 0..CHECKER {
        for x in 0..CHECKER {
            let border = x < 2 || y < 2 || x >= CHECKER - 2 || y >= CHECKER - 2;
            let v = if border { 255 } else if (x >> 3 ^ y >> 3) & 1 != 0 { 235 } else { 155 };
            rgba.extend([v, v, v, 255]);
        }
    }
    rgba
}

struct Scene {
    vertices: Buffer,
    indices: Buffer,
    triangle: Buffer,
    texture: Texture,
    camera: Mat4,
}

impl Scene {
    fn new(gpu: &mut Gpu) -> std::io::Result<Scene> {
        let (vertices, indices) = cube();
        let corner = |x, y, color| ColorVertex { pos: [x, y, 0.0], _pad: 0.0, color };
        let triangle = [
            corner(0.0, 0.55, [1.0, 0.15, 0.35, 0.85]),
            corner(-0.55, -0.45, [0.15, 1.0, 0.55, 0.85]),
            corner(0.55, -0.45, [0.25, 0.55, 1.0, 0.85]),
        ];
        Ok(Scene {
            vertices: gpu.create_buffer_with(&vertices, gpu::BUF_VERTEX)?,
            indices: gpu.create_buffer_with(&indices, gpu::BUF_INDEX)?,
            triangle: gpu.create_buffer_with(&triangle, gpu::BUF_VERTEX)?,
            texture: gpu.create_texture_rgba(CHECKER, CHECKER, &checker())?,
            camera: Mat4::perspective(1.05, W as f32 / H as f32, 0.2, 40.0).mul(Mat4::translate(0.0, 0.0, -5.2)),
        })
    }

    fn pass(&self, angle: f32) -> PassBuilder {
        let mut pass = PassBuilder::new(Some(0xff10_1320), Some(1.0));
        let cube = Mat4::rotate_y(angle).mul(Mat4::rotate_x(angle * 0.7));
        let mut uniforms = Uniforms {
            mvp: self.camera.mul(cube).0,
            model: cube.0,
            light_dir: [0.45, 0.78, 0.43, 0.0],
            light_color: [1.0, 0.96, 0.90, 0.0],
            ambient_color: [0.22, 0.24, 0.30, 1.0],
            fog_color: [0.0; 4],
            fog_params: [0.0; 4],
        };
        pass.viewport(0, 0, W, H)
            .scissor(0, 0, W, H)
            .pipeline(gpu::PIPE_LIT_MESH, gpu::STATE_DEPTH_TEST | gpu::STATE_DEPTH_WRITE | gpu::STATE_CULL_BACK)
            .uniforms(&uniforms)
            .bind_texture(self.texture, gpu::SAMPLER_LINEAR | gpu::SAMPLER_REPEAT)
            .bind_vertex_buffer(self.vertices, 0, size_of::<LitVertex>() as u32)
            .bind_index_buffer(self.indices, 0, gpu::INDEX_U16)
            .draw_indexed(0, 36, 0);
        // The triangle below it, turning the other way.
        let triangle = Mat4::translate(0.0, -2.1, 0.0).mul(Mat4::rotate_y(-angle * 1.4));
        uniforms.mvp = self.camera.mul(triangle).0;
        uniforms.model = triangle.0;
        pass.pipeline(gpu::PIPE_UNLIT_COLOR, gpu::STATE_DEPTH_TEST | gpu::STATE_BLEND_ALPHA)
            .uniforms(&uniforms)
            .bind_vertex_buffer(self.triangle, 0, size_of::<ColorVertex>() as u32)
            .draw(0, 3);
        pass
    }
}

fn run() -> std::io::Result<()> {
    let mut gpu = Gpu::open_hardware()?;
    let caps = gpu.caps();
    println!(
        "gputest: abi_ver={} chip_id=0x{:08x} max_tex={} pool={} KiB features=0x{:x}",
        caps.abi_ver, caps.chip_id, caps.max_tex_dim, caps.pool_total_bytes / 1024, caps.features
    );
    if caps.abi_ver != gpu::ABI_VERSION {
        return Err(std::io::Error::other(format!("unexpected ABI version {}", caps.abi_ver)));
    }
    let mut screen = Screen::open()?;
    let events = device::events()?;
    let scene = Scene::new(&mut gpu)?;
    let mut target: Option<Target> = Some(gpu.create_target(W, H, true)?);
    let (mut focused, mut angle, mut frame) = (true, 0.0f32, 0u64);
    let (mut since, mut frames, mut gpu_us, mut present_us) = (Instant::now(), 0u32, 0u64, 0u64);
    loop {
        for e in events.try_iter() {
            match (e.kind, e.value) {
                (device::TOUCH_DOWN, _) if e.y < 160 => device::home(),
                (device::LIFECYCLE, device::QUIT) => {
                    if let Some(t) = target.take() {
                        gpu.destroy_target(t)?;
                    }
                    return Ok(());
                }
                // Behind another app, or short of memory: the render target is the large thing to give back.
                (device::LIFECYCLE, v @ (device::FOCUS_LOST | device::LOW_MEMORY)) => {
                    focused &= v != device::FOCUS_LOST;
                    if let Some(t) = target.take() {
                        gpu.destroy_target(t)?;
                    }
                }
                (device::LIFECYCLE, device::FOCUS_GAINED) => focused = true,
                _ => {}
            }
        }
        if !focused {
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        let Some(to) = target.or_else(|| gpu.create_target(W, H, true).ok()) else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        target = Some(to);
        let began = Instant::now();
        let done = gpu.submit_pass(to, &mut scene.pass(angle))?;
        let presenting = Instant::now();
        gpu.present(to, 0, H)?;
        frames += 1;
        gpu_us += u64::from(done.gpu_us);
        present_us += presenting.elapsed().as_micros() as u64;
        if matches!(frame, 0 | 1 | 10) || frames >= WINDOW {
            let stats = gpu.stats()?;
            println!(
                "gputest: frame={frame} fence={} gpu_us={} pres_us={} frame_ms={:.1} fps={:.1} passes={} resets={} faults={}",
                done.fence, gpu_us / u64::from(frames), present_us / u64::from(frames), began.elapsed().as_secs_f64() * 1e3,
                f64::from(frames) / since.elapsed().as_secs_f64(), stats.passes, stats.resets, stats.faults
            );
            if frames >= WINDOW {
                (since, frames, gpu_us, present_us) = (Instant::now(), 0, 0, 0);
            }
        }
        screen.wait_vsync();
        frame += 1;
        angle = (angle + 0.03) % std::f32::consts::TAU;
    }
}

fn main() {
    if let Err(e) = run() {
        println!("gputest: {e}");
        std::process::exit(1);
    }
}
