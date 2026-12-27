//! A game on the phone: its header, the finger, and its picture, drawn by the GPU's
//! program where the image has it and by the processor (paint.rs) where not.
use crate::games::Game;
use crate::glsl::vec2;
use crate::paint::Painter;
use crate::scenes::{Push, Scene};
use std::io;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};
use violet::device::{self, Events, FOCUS_GAINED, FOCUS_LOST, LIFECYCLE, LOW_MEMORY, QUIT, TOUCH_DOWN, TOUCH_MOVE, TOUCH_UP};
use violet::gpu::{Gpu, Target};
use violet::{home, rgb, Canvas, Fonts, Rect, Screen, H, W};

/// The program that draws a game on the GPU. All of them draw pictures of 192 x 384.
#[derive(Clone, Copy)]
pub enum Program {
    /// One of the image's own (services/gpu, `VIOLET_TURNIP_PLAY`): 1 to 4.
    Own(u32),
    /// One that comes with the app, signed for this phone's image (tools/vulkan/app-trust).
    Signed(&'static [u8]),
}

const PROGRAM_SIZE: (u32, u32) = (192, 384);
/// The number of an app's signed program among the pipelines.
const SIGNED: u32 = 5;

pub struct Entry {
    pub name: &'static str,
    pub hint: &'static str,
    pub game: fn() -> Box<dyn Game>,
    pub program: Option<Program>,
    pub scene: Option<Scene>,
}

/// The rows of the game's picture; above them are the status bar and the header.
const FIELD: Rect = Rect::new(0, 150, W as i32, H as i32);
const HEADER: Rect = Rect::new(0, 72, W as i32, FIELD.y0);
const BACK: Rect = Rect::new(0, HEADER.y0, 220, HEADER.y1);
const INK: violet::Color = rgb(232, 236, 255);
const FAINT: violet::Color = rgb(140, 148, 184);
const GROUND: violet::Color = rgb(10, 11, 22);

pub struct Front {
    pub screen: Screen,
    pub canvas: Canvas,
    pub events: Events,
    pub fonts: Fonts,
}

pub enum End {
    Back,
    Quit,
}

enum Drawer {
    Gpu { gpu: Gpu, target: Option<Target>, program: Program },
    Processor(Painter, Scene),
}

impl Drawer {
    fn new(entry: &Entry) -> io::Result<Self> {
        let on_gpu = entry.program.map(|program| Gpu::open_hardware().map(|gpu| Self::Gpu { gpu, target: None, program }));
        match (on_gpu, entry.scene) {
            (Some(Ok(gpu)), _) => Ok(gpu),
            (_, Some(scene)) => Ok(Self::Processor(Painter::default(), scene)),
            (Some(Err(e)), None) => Err(e),
            (None, None) => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    /// The memory of the picture, which only a game in front needs.
    fn give_back(&mut self) {
        if let Self::Gpu { gpu, target, .. } = self {
            if let Some(t) = target.take() {
                let _ = gpu.destroy_target(t);
            }
        }
    }

    fn draw(&mut self, push: &Push, front: &mut Front) -> io::Result<()> {
        match self {
            Self::Gpu { gpu, target, program } => {
                let t = match *target {
                    Some(t) => t,
                    None => {
                        let t = gpu.create_target(PROGRAM_SIZE.0, PROGRAM_SIZE.1, false)?;
                        *target = Some(t);
                        if let Program::Signed(bytes) = program {
                            gpu.load_program(t, bytes)?;
                        }
                        t
                    }
                };
                let number = if let Program::Own(n) = program { *n } else { SIGNED };
                gpu.play(t, number, &push.words())?;
                let (y, h) = (FIELD.y0 as u32, FIELD.height() as u32);
                match gpu.present(t, y, h) {
                    // The screen still has the picture before: once more after its next frame.
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::ResourceBusy) => {
                        front.screen.wait_vsync();
                        gpu.present(t, y, h)
                    }
                    done => done,
                }
            }
            Self::Processor(painter, scene) => {
                let began = Instant::now();
                painter.paint(*scene, push, &mut front.canvas.px[FIELD.y0 as usize * W..], W);
                front.screen.show(&front.canvas, FIELD);
                painter.took(began.elapsed());
                Ok(())
            }
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Gpu { program: Program::Own(n), .. } => format!("the GPU's program {n}"),
            Self::Gpu { .. } => "the GPU, a signed program".into(),
            Self::Processor(painter, _) => format!("the processor at {}x{}", painter.size().0, painter.size().1),
        }
    }
}

impl Front {
    pub fn open() -> io::Result<Self> {
        let mut screen = Screen::open()?;
        let canvas = screen.canvas();
        Ok(Self { screen, canvas, events: device::events()?, fonts: Fonts::load() })
    }

    fn header(&mut self, back: &str, title: &str, score: i32) {
        self.canvas.fill(HEADER, GROUND);
        let base = HEADER.y0 + 50;
        self.fonts.medium(28.0).draw(&mut self.canvas, &format!("‹ {back}"), 28, base, FAINT);
        self.fonts.bold(28.0).centered(&mut self.canvas, title, 0, W as i32, base, INK);
        let score = score.to_string();
        let face = self.fonts.bold(32.0);
        let x = W as i32 - 28 - face.width(&score);
        face.draw(&mut self.canvas, &score, x, base, INK);
        self.screen.show(&self.canvas, HEADER);
    }

    fn sorry(&mut self, why: &io::Error) {
        self.canvas.fill(FIELD, GROUND);
        self.fonts.bold(34.0).centered(&mut self.canvas, "This game needs the GPU", 0, W as i32, 760, INK);
        let why = match why.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::Unsupported => "There is none here that games can use".into(),
            _ => why.to_string(),
        };
        self.fonts.regular(26.0).centered(&mut self.canvas, &why, 0, W as i32, 810, FAINT);
        self.screen.show(&self.canvas, FIELD);
    }

    /// One game until the player leaves it. `back` names where to.
    pub fn play(&mut self, entry: &Entry, back: &str) -> End {
        let mut game = (entry.game)();
        let mut drawer = match Drawer::new(entry) {
            Ok(d) => d,
            Err(e) => return self.nothing(entry, back, &e),
        };
        println!("shadergames: {} on {}", entry.name, drawer.describe());
        let (mut focused, mut finger) = (true, None::<f32>);
        let (mut began, mut last) = (Instant::now(), Instant::now());
        let (mut since, mut frames) = (Instant::now(), 0u32);
        // What the header says: it is drawn again when that changes.
        let mut said = None;
        loop {
            loop {
                let event = if focused { self.events.try_recv().ok() } else { self.events.recv().ok() };
                let Some(e) = event else {
                    if focused { break } else { return End::Quit }
                };
                match (e.kind, e.value) {
                    (TOUCH_DOWN, _) if BACK.contains(e.x, e.y) => {
                        drawer.give_back();
                        return End::Back;
                    }
                    (TOUCH_DOWN | TOUCH_MOVE, _) if focused && e.y >= FIELD.y0 => {
                        if e.kind == TOUCH_DOWN && game.over() {
                            game.reset();
                            began = Instant::now();
                        }
                        finger = Some((e.x as f32 / W as f32).clamp(0.0, 1.0));
                    }
                    (TOUCH_UP, _) => finger = None,
                    (LIFECYCLE, QUIT) => {
                        drawer.give_back();
                        return End::Quit;
                    }
                    (LIFECYCLE, FOCUS_LOST) => {
                        (focused, finger) = (false, None);
                        drawer.give_back();
                    }
                    (LIFECYCLE, FOCUS_GAINED) => {
                        (focused, said, last) = (true, None, Instant::now());
                        (since, frames) = (last, 0);
                    }
                    (LIFECYCLE, LOW_MEMORY) if !focused => drawer.give_back(),
                    _ => {}
                }
            }
            let now = Instant::now();
            game.update((now - last).as_secs_f32(), finger.unwrap_or(0.5), finger.is_some());
            last = now;
            let words = (game.over(), game.score());
            if said != Some(words) {
                said = Some(words);
                self.header(back, if words.0 { "Tap to play again" } else { entry.name }, words.1);
                if words.0 {
                    println!("shadergames: {} ended with {}", entry.name, words.1);
                }
            }
            let push = Push { size: vec2(PROGRAM_SIZE.0 as f32, PROGRAM_SIZE.1 as f32), time: (now - began).as_secs_f32(), game: game.uniforms() };
            if let Err(e) = drawer.draw(&push, self) {
                // An image without the programs, or a program it does not trust.
                println!("shadergames: {}: {e}", drawer.describe());
                drawer.give_back();
                match (&drawer, entry.scene) {
                    (Drawer::Gpu { .. }, Some(scene)) => drawer = Drawer::Processor(Painter::default(), scene),
                    _ => return self.nothing(entry, back, &e),
                }
                continue;
            }
            frames += 1;
            if since.elapsed() >= Duration::from_secs(5) {
                println!("shadergames: {} on {}: {:.0} pictures a second, score {}",
                    entry.name, drawer.describe(), f64::from(frames) / since.elapsed().as_secs_f64(), words.1);
                (since, frames) = (Instant::now(), 0);
            }
            if self.screen.wait_vsync().is_none() {
                std::thread::sleep(Duration::from_millis(16).saturating_sub(now.elapsed()));
            }
        }
    }

    /// No way to draw it: say so until the player leaves.
    fn nothing(&mut self, entry: &Entry, back: &str, why: &io::Error) -> End {
        println!("shadergames: no way to draw {}: {why}", entry.name);
        self.header(back, entry.name, 0);
        self.sorry(why);
        loop {
            match self.events.recv_timeout(Duration::from_secs(3600)) {
                Ok(e) if e.kind == TOUCH_DOWN && BACK.contains(e.x, e.y) => return End::Back,
                Ok(e) if e.focus_gained() => {
                    self.header(back, entry.name, 0);
                    self.sorry(why);
                }
                Ok(e) if e.kind == LIFECYCLE && e.value == QUIT => return End::Quit,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return End::Quit,
            }
        }
    }
}

/// An app that is one game (tools/vulkan/app-client).
pub fn run(entry: &Entry) -> io::Result<()> {
    let mut front = Front::open()?;
    while let End::Back = front.play(entry, "Home") {
        home();
    }
    Ok(())
}
