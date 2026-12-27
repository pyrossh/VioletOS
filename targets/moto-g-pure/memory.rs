//! The Moto G Pure's memory beyond the kernel's: 3 GiB from 0x4000_0000, of which the loader
//! checks each range below against what the bootloader reserved on this unit, and tells the
//! supervisor which are free.
#![allow(dead_code)]

/// Where a range starts, and how many bytes it has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range(pub u64, pub u64);
impl Range {
    pub const fn end(self) -> u64 {
        self.0 + self.1
    }
    pub const fn meets(self, other: Range) -> bool {
        self.1 != 0 && self.0 < other.end() && self.end() > other.0
    }
}

/// The picture the bootloader left, which Display goes on with.
pub const FRAMEBUFFER: Range = Range(0x7945_0000, 0xfb_0000);
/// The loader and what it starts, and the kernel's other memory (platform/sel4/board/
/// moto64-memory.dts).
pub const START: Range = Range(0x4000_0000, 0x400_0000);
pub const KERNEL: Range = Range(0x8000_0000, 0xe00_0000);
/// The open apps': their file system image, the surfaces, and two pieces of the pool. On the
/// phone that was measured, all that is reserved lies below.
pub const OPEN: Range = Range(0xc000_0000, 0x2000_0000);
/// The camera's frames (services/camera).
pub const CAMERA: Range = Range(0xe000_0000, 0x40_0000);
/// Storage's descriptors for the eMMC controller, and a buffer of 64 KiB (emmc.rs `dma`).
pub const STORAGE: Range = Range(0xe040_0000, 0x1_1000);

/// The pool of the apps' pages: 2 GiB in 21 pieces, each aligned to its size, by address and size
/// (as bits), in the pool's order (runtime/open/pages.rs BOARD_POOL_BITS_MOTO64 has the sizes).
///
/// The pieces avoid the 22 reservations of the phone that was measured (`build/moto-debug`
/// `reservations`, November 29, 2026: ATF and its neighbours at 0x47c80000-0x47dd0000, the display's
/// and other buffers at 0x72000000-0x80000000, the modem's 256 MiB at 0x8e000000,
/// 0x9f900000-0xa0000000, 0xbff40000-0xc0000000 and the last page) and the ranges above. About
/// 250 MiB stay unused as margin. The process manager leaves out a piece that is not free on a
/// unit (system/procmgr/process.rs `cut`).
pub const POOL: [(u64, u32); 21] = [
    (0xc800_0000, 27), // The heaps, inside the open apps' window.
    (0x4800_0000, 27), (0x5000_0000, 28), (0x6000_0000, 28), (0x7000_0000, 25),
    (0xa000_0000, 28), (0xb000_0000, 27), (0xb800_0000, 26), (0xbc00_0000, 25), (0xbe00_0000, 24),
    (0xe080_0000, 23), (0xe100_0000, 24), (0xe200_0000, 25), (0xe400_0000, 26), (0xe800_0000, 27),
    (0xf000_0000, 27), (0xf800_0000, 26), (0xfc00_0000, 25), (0xfe00_0000, 24), (0xff00_0000, 23),
    (0xd000_0000, 28), // The unpacked /apps image, there too.
];
