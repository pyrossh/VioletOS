//! The rules of Prism Bounce (tools/vulkan/games/shadergames/src/games.rs).
use shader_games::games::{Bounce, Game};

pub fn game() -> impl Game {
    Bounce::new()
}
