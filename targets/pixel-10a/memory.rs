//! Where VioletOS keeps things in the Pixel 10a's memory, and the check that they are free there.
//!
//! The phone has 8 GB: 2 GB from 0x80000000 and 6 GB from 0x880000000. The lower part is shared
//! with the phone's other processors (modem, audio, secure world), which own fixed pieces of it;
//! the secure world's are 0xb6200000 to 0xbfffffff and 0xe0000000 to 0xe37fffff. Everything below
//! stands between those: the kernel's in the first free stretch, the services' in the largest one
//! after it, 0xc4000000 to 0xd7ffffff. The loader compares this list with the device tree the
//! bootloader hands over, and does not start on a phone where one of them is somebody else's.
//!
//! Also in board.dts (the kernel's RAM) and pixel_supervisor.h (each page a service gets);
//! tests/integration checks that the three agree.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u64,
    pub end: u64,
}

impl Span {
    pub const fn bytes(&self) -> u64 {
        self.end - self.start
    }
    pub const fn meets(&self, other: &Span) -> bool {
        self.start < other.end && other.start < self.end
    }
}

const fn span(start: u64, bytes: u64) -> Span {
    Span { start, end: start + bytes }
}

/// seL4 and its objects; the supervisor's image at ROOT.
pub const KERNEL: Span = span(0xa000_0000, 0x1000_0000);
pub const ROOT: Span = span(0xa040_0000, 0x30_0000);
/// The 720 x 1600 picture the compositor draws, in cached memory.
pub const PICTURE: Span = span(0xd500_0000, 0x60_0000);
/// The two buffers the panel is fed from: 1080 x 2424, 4352 bytes a row.
pub const PANEL: [Span; 2] = [span(0xd600_0000, 0xc0_0000), span(0xd700_0000, 0xc0_0000)];
pub const PANEL_W: usize = 1080;
pub const PANEL_H: usize = 2424;
pub const PANEL_STRIDE: usize = 4352;
const _: () = assert!((PANEL_STRIDE * PANEL_H) as u64 <= PANEL[0].bytes() && PANEL_STRIDE % 64 == 0 && PANEL_STRIDE >= 4 * PANEL_W);
/// The pages services share with each other, the apps' files and the surfaces: where QEMU has them,
/// plus this. The supervisor names them by QEMU's addresses on both (platform/sel4/board/memory.h).
pub const FROM_QEMU: u64 = 0x7b00_0000;
pub const SHARED: Span = span(0x4900_0000 + FROM_QEMU, 0x100_0000);
/// The open apps' files (/apps).
pub const APPS: Span = span(0x4a00_0000 + FROM_QEMU, 0x600_0000);
/// The Open Runtime's two surfaces.
pub const SURFACES: Span = span(0x5800_0000 + FROM_QEMU, 0x100_0000);
/// The open apps' pages.
pub const POOL: Span = span(0x8_8000_0000, 0x8000_0000);
/// The disk: memory, so the phone's own storage is never written (ramdisk.rs).
pub const DISK: Span = span(0x9_0000_0000, 0x2000_0000);

pub const USES: [(&str, Span); 9] = [
    ("kernel", KERNEL),
    ("shared", SHARED),
    ("apps", APPS),
    ("surfaces", SURFACES),
    ("picture", PICTURE),
    ("panel 0", PANEL[0]),
    ("panel 1", PANEL[1]),
    ("pool", POOL),
    ("disk", DISK),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The phone has no memory at this address (all of it, or the part from here on).
    Missing(&'static str, u64),
    /// This range belongs to something else.
    Taken(&'static str, Span),
}

/// Is every range of USES memory of this phone, and nobody else's?
pub fn check(ram: &[Span], taken: impl Iterator<Item = Span> + Clone) -> Result<(), Problem> {
    for (name, need) in USES {
        let mut at = need.start;
        while at < need.end {
            match ram.iter().find(|r| r.start <= at && at < r.end) {
                Some(r) => at = r.end,
                None => return Err(Problem::Missing(name, at)),
            }
        }
        if let Some(t) = taken.clone().find(|t| t.meets(&need)) {
            return Err(Problem::Taken(name, t));
        }
    }
    Ok(())
}
