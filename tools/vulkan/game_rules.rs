//! One game's rules for the Vulkan tools of the Mac, which are C (tools/vulkan/play/main.c,
//! tools/vulkan/custom/host.c): the five functions they call. game_rules.py builds it.
//! Those tools have one thread.
use crate::games::Game;
use std::cell::RefCell;

thread_local!(static GAME: RefCell<Box<dyn Game>> = RefCell::new(Box::new(crate::rules::game())));

#[no_mangle]
pub extern "C" fn game_reset() {
    GAME.with_borrow_mut(|game| game.reset());
}

#[no_mangle]
pub extern "C" fn game_update(dt: f32, x: f32, _y: f32, down: i32) {
    GAME.with_borrow_mut(|game| game.update(dt, x, down != 0));
}

/// # Safety
/// `out` has room for the twelve numbers.
#[no_mangle]
pub unsafe extern "C" fn game_uniforms(out: *mut f32) {
    let numbers = GAME.with_borrow(|game| game.uniforms());
    std::ptr::copy_nonoverlapping(numbers.as_ptr(), out, numbers.len());
}

#[no_mangle]
pub extern "C" fn game_score() -> i32 {
    GAME.with_borrow(|game| game.score())
}

#[no_mangle]
pub extern "C" fn game_over() -> i32 {
    GAME.with_borrow(|game| game.over() as i32)
}
