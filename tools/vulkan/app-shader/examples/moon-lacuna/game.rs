//! The rules of Moon Lander (tools/vulkan/games/shadergames/src/games.rs), adapted
//! from wonderdawg's MIT-licensed VioletOS Moon Lander; see LICENSE.
use shader_games::games::{Game, Lander};

pub fn game() -> impl Game {
    Lander::new()
}
