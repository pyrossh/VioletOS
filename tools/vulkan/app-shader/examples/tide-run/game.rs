//! Tide Run has the rules of Neon Run (tools/vulkan/games/shadergames/src/games.rs).
use shader_games::games::{Game, Runner};

pub fn game() -> impl Game {
    Runner::new()
}
