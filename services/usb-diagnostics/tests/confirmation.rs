//! QEMU has neither a USB host nor the Moto's storage chip: this program stands for both, at their
//! message boundaries (targets/moto-g-pure/test_boot.py --diagnostics-trial confirm). The handset's
//! own supervisor still selects, confirms and rebuilds the catalog.
#![no_std]
use core::ptr::{read_volatile, write_volatile};

type Words = [u32; 14];
extern "C" {
    fn ipc_call(slot: u32, words: &mut Words);
    fn ipc_receive(slot: u32, words: &mut Words) -> u32;
    fn ipc_reply(words: &mut Words);
    fn delay_ms(ms: u32);
}
const STORAGE: u32 = 6;
/// Storage's ready word, "SERV" (storage.rs READY_PAGE): the supervisor sends it nothing before.
const READY: *mut u32 = 0x0d34_0000 as *mut u32;
const SERVING: u32 = 0x5652_4553;
/// The catalog to keep, and what a message to keep it begins with.
const CATALOG: *const u32 = 0x0d10_0000 as *const u32;
const CATALOG_MAGIC: u32 = 0x3154_4356;
const KEEP: u32 = 0x5643_4d54;
/// The supervisor's two requests from the USB host: how the trial is, and that it works.
const TRIAL: u32 = 0x6d;
const CONFIRM: u32 = 0x6e;

#[no_mangle]
unsafe extern "C" fn component_main(id: u32) {
    let mut words: Words = [0; 14];
    if id == STORAGE {
        write_volatile(READY, SERVING);
        loop {
            ipc_receive(2, &mut words);
            words[0] = if words[0] == KEEP {
                let whole = read_volatile(CATALOG) == CATALOG_MAGIC && read_volatile(CATALOG.add(1)).wrapping_add(16) == words[2];
                words[2] = 1;
                if whole { 0 } else { 2 }
            } else {
                2
            };
            ipc_reply(&mut words);
        }
    }
    // Confirm the trial, again until Storage serves and the catalog is stored: the supervisor then
    // restarts every process, this one included.
    loop {
        (words[0], words[1]) = (3, TRIAL);
        ipc_call(7, &mut words);
        if words[0] == 0 && words[3] != 0 {
            (words[0], words[1], words[2]) = (3, CONFIRM, words[3]);
            ipc_call(7, &mut words);
        }
        delay_ms(10);
    }
}

/// Never called: nothing here can fail, and a call that is left stops the link.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
