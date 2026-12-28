//! A few screens in a window of the Mac, without a phone or QEMU (make sim).
use screen::{Screen, HEIGHT, WIDTH};
use sdl::{Event, Failed, Sdl, Window};
use std::process::ExitCode;

mod screen;
#[allow(dead_code)]
#[path = "../../tools/emulator/sdl.rs"]
mod sdl;

fn run() -> Result<(), Failed> {
    let sdl = Sdl::new()?;
    let window = Window::new(&sdl, c"VioletOS", (360, 600), (WIDTH as i32, HEIGHT as i32), false)?;
    let mut screen = Screen::new();
    loop {
        while let Some(event) = sdl.event() {
            match event {
                Event::Quit | Event::Key { key: sdl::ESCAPE, down: true } => return Ok(()),
                Event::Button { down: false, x, y } if !screen.press(x, y) => return Ok(()),
                _ => {}
            }
        }
        screen.draw();
        // SAFETY: the picture is a whole one.
        unsafe { window.change(screen.pixels.as_ptr().cast(), WIDTH, 0, HEIGHT)? };
        window.show()?;
        sdl.sleep(75);
    }
}
fn main() -> ExitCode {
    run().map_or_else(
        |_| {
            eprintln!("{}", sdl::error());
            ExitCode::FAILURE
        },
        |_| ExitCode::SUCCESS,
    )
}
