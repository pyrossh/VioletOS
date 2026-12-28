//! One-shot RAM image for an offline clean reinstall on Fogona.
#![no_std]
#![allow(dead_code)]
#[path = "../../services/storage/journal.rs"]
mod journal;
mod probe_restart;
mod repair_image;
mod restart;
mod storage_layout;
mod ufs;

#[cfg(all(storage_check, reset_apply))]
compile_error!("A storage check must never enable formatting");

use repair_image::usb::{Request, Requests, BLOCK, RESTART, RESTART_TO_BOOTLOADER, WRITE};
use repair_image::Usb;

/// Whether it is done, well or not: only then may the phone restart.
pub struct Image(bool);
impl Image {
    pub const NEW: Image = Image(false);
}
impl Requests for Image {
    const PRODUCT: &'static str = env!("FOGONA_IMAGE_PRODUCT");
    fn read(&mut self, _: u32, _: &mut [u8; BLOCK]) -> bool {
        false
    }
    fn restart(&mut self, r: &Request) -> bool {
        r.kind == WRITE && r.length == 0 && self.0 && match r.request {
            RESTART => true,
            RESTART_TO_BOOTLOADER => probe_restart::reset_bootloader(),
            _ => false,
        }
    }
}
pub fn run(usb: &mut Usb) -> ! {
    usb.serve(3 * usb.hz());
    let done = work(usb);
    if let Err(reason) = done {
        usb.say(b"reset failed: ");
        usb.say(reason);
        usb.line(b" ", 0);
    }
    usb.image.0 = true;
    usb.line(b"reset result ", done.is_ok().into());
    loop {
        usb.poll();
    }
}

#[cfg(not(storage_check))]
fn work(usb: &mut Usb) -> Result<(), &'static [u8]> {
    let mut host = ufs::Host::open()?;
    let capacity = host.capacity();
    let bytes: u64 = include!(env!("VIOLET_RESET_SIZE"));
    let layout = storage_layout::reset_layout(|s| host.sector(s), capacity, bytes)?;
    usb.line(b"reset userdata bytes ", bytes);
    usb.line(b"reset format blocks ", layout.format_blocks().count() as u64 + 1);
    #[cfg(reset_apply)]
    quick_format(usb, &mut host, &layout)?;
    Ok(())
}

#[cfg(storage_check)]
fn work(_: &mut Usb) -> Result<(), &'static [u8]> {
    let mut host = ufs::Host::open()?;
    let capacity = host.capacity();
    storage_layout::find_daily(|sector| host.sector(sector), capacity)?;
    Ok(())
}

#[cfg(reset_apply)]
fn quick_format(usb: &mut Usb, host: &mut ufs::Host, layout: &storage_layout::ResetLayout) -> Result<(), &'static [u8]> {
    let zero = [0u8; BLOCK];
    let mut checked = [0u8; BLOCK];
    for at in layout.format_blocks() {
        host.write_blocks(at, &zero).map_err(|_| b"metadata write failed" as &[u8])?;
        usb.poll();
    }
    host.flush().map_err(|_| b"metadata flush failed" as &[u8])?;
    for at in layout.format_blocks() {
        host.read_blocks(at, &mut checked).map_err(|_| b"metadata readback failed" as &[u8])?;
        if checked != zero { return Err(b"metadata readback differs"); }
    }
    let mut claim = [0u8; BLOCK];
    claim[..storage_layout::CLAIM.len()].copy_from_slice(storage_layout::CLAIM);
    let at = layout.userdata.start;
    host.write_blocks(at, &claim).and_then(|_| host.flush()).and_then(|_| host.read_blocks(at, &mut checked))
        .map_err(|_| b"userdata claim failed" as &[u8])?;
    if checked != claim { return Err(b"userdata claim readback differs"); }
    Ok(())
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop { core::hint::spin_loop(); }
}
