//! The phone's other processors, as Radio speaks to them: the audio DSP so far. The modem and the
//! power processor are still C's (modem_smem.c, power.inc), which calls this.
#[path = "../dsp/mod.rs"]
mod dsp;
mod handoff;
mod machine;
mod qmi;
#[path = "../queues.rs"]
mod queues;
#[path = "../word.rs"]
mod shared;
#[allow(dead_code)]
#[path = "../smem.rs"]
mod smem;
#[path = "../wcd937x.rs"]
mod wcd937x;

const HANDOFF: usize = 0xc680_2000;

static mut ROOM: dsp::Room = dsp::Room::NONE;
static mut DSP: dsp::Dsp = dsp::Dsp::new(unsafe { &mut *&raw mut ROOM });

extern "C" {
    fn fg_headphone_supply(on: i32) -> i32;
}

/// Radio's loop comes here often, through modem_smem.c.
#[no_mangle]
extern "C" fn fg_audio_poll() {
    // SAFETY: the loader's page is mapped, and all in it is `Shared`. Radio is one thread, and
    // nothing that this calls comes back here.
    unsafe { (*&raw mut DSP).poll(machine::page(HANDOFF), |on| fg_headphone_supply(on as i32) != 0) }
}
