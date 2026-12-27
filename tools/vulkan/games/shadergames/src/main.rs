//! Shader Games: the list of the games, and the one that was tapped.
use shader_games::client::{End, Entry, Front, Program};
use shader_games::games::{Bounce, Lander, Runner};
use shader_games::scenes;
use violet::device::{LIFECYCLE, QUIT, TOUCH_DOWN};
use violet::{home, rgb, Rect, H, HOME_BOX, W};

const GAMES: [Entry; 7] = [
    Entry { name: "Neon Run", hint: "Steer through the gates", game: || Box::new(Runner::new()), program: Some(Program::Own(1)), scene: Some(scenes::neon) },
    Entry { name: "Tide Run", hint: "The skiff between the buoys", game: || Box::new(Runner::new()), program: None, scene: Some(scenes::tide) },
    Entry { name: "Prism Bounce", hint: "Eight prisms and a ball", game: || Box::new(Bounce::new()), program: Some(Program::Own(2)), scene: Some(scenes::prism) },
    Entry { name: "Sunset Prism", hint: "The same, in the evening", game: || Box::new(Bounce::new()), program: Some(Program::Own(4)), scene: Some(scenes::sunset) },
    Entry { name: "Aurora Bounce", hint: "The same, far north", game: || Box::new(Bounce::new()), program: None, scene: Some(scenes::aurora) },
    Entry { name: "Lacuna Lander", hint: "Hold a side to lean and burn", game: || Box::new(Lander::new()), program: None, scene: Some(scenes::lacuna) },
    Entry { name: "Eclipse Lander", hint: "Land slowly, before dawn", game: || Box::new(Lander::new()), program: None, scene: Some(scenes::eclipse) },
];

const TOP: i32 = 250;
const ROW: i32 = 168;

fn row(i: usize) -> Rect {
    let y = TOP + i as i32 * ROW;
    Rect::new(28, y, W as i32 - 28, y + ROW - 20)
}

fn list(front: &mut Front) {
    let c = &mut front.canvas;
    c.fill(Rect::new(0, 72, W as i32, H as i32), rgb(10, 11, 22));
    front.fonts.medium(28.0).draw(c, "‹ Home", HOME_BOX.x0, HOME_BOX.y1 - 18, rgb(140, 148, 184));
    front.fonts.bold(48.0).draw(c, "Shader Games", 28, 214, rgb(232, 236, 255));
    for (i, entry) in GAMES.iter().enumerate() {
        let r = row(i);
        c.round_rect(r, 26.0, rgb(24, 26, 48));
        front.fonts.bold(34.0).draw(c, entry.name, r.x0 + 32, r.y0 + 66, rgb(232, 236, 255));
        front.fonts.regular(26.0).draw(c, entry.hint, r.x0 + 32, r.y0 + 108, rgb(140, 148, 184));
    }
    front.screen.show(&front.canvas, Rect::new(0, 72, W as i32, H as i32));
}

fn main() {
    let mut front = match Front::open() {
        Ok(front) => front,
        Err(e) => {
            println!("shadergames: {e}");
            std::process::exit(1);
        }
    };
    list(&mut front);
    println!("shadergames: ready");
    while let Ok(e) = front.events.recv() {
        match (e.kind, e.value) {
            (TOUCH_DOWN, _) if HOME_BOX.contains(e.x, e.y) => home(),
            (TOUCH_DOWN, _) => {
                if let Some(entry) = GAMES.iter().enumerate().find(|(i, _)| row(*i).contains(e.x, e.y)).map(|(_, entry)| entry) {
                    if let End::Quit = front.play(entry, "Games") {
                        return;
                    }
                    list(&mut front);
                }
            }
            (LIFECYCLE, QUIT) => return,
            _ if e.focus_gained() => list(&mut front),
            _ => {}
        }
    }
}
