//! Read-only RAM-boot recovery image. Only validated violetdata blocks are addressable.
#![no_std]
#![allow(dead_code)]
#[path = "../../services/storage/journal.rs"]
mod journal;
mod repair_image;
mod storage_layout;
mod ufs;
use repair_image::usb::{Request, Requests, BLOCK, RESTART};
use repair_image::Usb;

pub struct Image(Option<(ufs::Host, storage_layout::Allocation)>);
impl Image {
    pub const NEW: Image = Image(None);
    fn open() -> Option<(ufs::Host, storage_layout::Allocation)> {
        let mut host = ufs::Host::open().ok()?;
        let capacity = host.capacity();
        let map = storage_layout::find(|s| host.sector(s), capacity).ok()?;
        Some((host, map))
    }
    fn copy(&mut self, block: u32, out: &mut [u8; BLOCK]) -> Option<()> {
        let (host, map) = self.0.as_mut()?;
        let first = u64::from(block) * 8;
        if first >= storage_layout::SECTORS {
            return None;
        }
        for (sector, out) in (first as usize..).zip(out.chunks_exact_mut(512)) {
            out.copy_from_slice(&host.sector(map.address(sector)?).ok()?);
        }
        Some(())
    }
}
impl Requests for Image {
    const PRODUCT: &'static str = "VioletOS Fogona Backup";
    fn read(&mut self, block: u32, out: &mut [u8; BLOCK]) -> bool {
        self.copy(block, out).is_some()
    }
    fn restart(&mut self, request: &Request) -> bool {
        request.request == RESTART
    }
}
pub fn run(usb: &mut Usb) -> ! {
    usb.serve(3 * usb.hz());
    usb.image.0 = Image::open();
    usb.line(b"violetdata ready ", usb.image.0.is_some().into());
    usb.serve(1800 * usb.hz());
    usb.restart()
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    repair_image::restart()
}
