//! Where the supervisor would keep a newly installed set of services (volume.rs in
//! system/package-manager). This phone has no place for one that lasts (ramdisk.rs): it always
//! starts the set in its image, and refuses to install another.
//! It also brings the part of Rust's core library that verify.rs needs.
#![no_std]

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        core::hint::spin_loop()
    }
}

#[no_mangle]
extern "C" fn volume_load(_to: *mut u8) -> u32 {
    0
}
#[no_mangle]
extern "C" fn volume_commit(_data: *const u8, _length: u32, _active: u32) -> bool {
    false
}
#[no_mangle]
extern "C" fn volume_reject(_active: u32) -> bool {
    false
}
