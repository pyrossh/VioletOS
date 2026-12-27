//! The loader's own address translation: every address is itself (TTBR0), and the kernel's image
//! where it is linked (TTBR1). Only what the loader touches is mapped, in 2 MiB blocks: memory of
//! the phone's other processors must not even be read ahead from.

use super::memory::Span;

pub const BLOCK: u64 = 2 << 20;
const TABLE: u64 = 3;
const PRESENT: u64 = 1;
const ACCESSED: u64 = 1 << 10;
const SHARED: u64 = 3 << 8;
const NEVER_RUN: u64 = 3 << 53;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Device,
    /// Normal memory, not cached (what the display controller reads).
    Uncached,
    Cached,
    /// Cached, and code may run from it: this image.
    Code,
}
/// The kinds of memory at the places seL4 expects them: 0 device, 3 uncached, 4 cached.
pub const MAIR: u64 = 0x0000_bbff_440c_0400;

impl Kind {
    fn bits(self) -> u64 {
        match self {
            Kind::Device => NEVER_RUN,
            Kind::Uncached => 3 << 2 | SHARED | NEVER_RUN,
            Kind::Cached => 4 << 2 | SHARED | NEVER_RUN,
            Kind::Code => 4 << 2 | SHARED,
        }
    }
}

#[repr(C, align(4096))]
struct Table([u64; 512]);
const EMPTY: Table = Table([0; 512]);

/// Six gigabytes' worth of blocks: the devices, both halves of the low memory, the disk.
const FINE: usize = 6;

#[repr(C, align(4096))]
pub struct Maps {
    low: Table,
    low_gigabytes: Table,
    fine: [Table; FINE],
    high: Table,
    high_gigabytes: Table,
    high_fine: Table,
    used: usize,
}

fn at(t: &Table) -> u64 {
    t as *const Table as u64
}

impl Maps {
    pub const fn new() -> Self {
        Maps { low: EMPTY, low_gigabytes: EMPTY, fine: [EMPTY; FINE], high: EMPTY, high_gigabytes: EMPTY, high_fine: EMPTY, used: 0 }
    }
    pub fn roots(&self) -> [u64; 2] {
        [at(&self.low), at(&self.high)]
    }

    /// Map every block `span` touches as itself. A block mapped before keeps its kind. False: no table left.
    pub fn identity(&mut self, span: Span, kind: Kind) -> bool {
        self.low.0[0] = at(&self.low_gigabytes) | TABLE;
        let mut pa = span.start & !(BLOCK - 1);
        while pa < span.end {
            let gigabyte = (pa >> 30) as usize;
            if gigabyte >= 512 {
                return false;
            }
            if self.low_gigabytes.0[gigabyte] == 0 {
                if self.used == FINE {
                    return false;
                }
                self.low_gigabytes.0[gigabyte] = at(&self.fine[self.used]) | TABLE;
                self.used += 1;
            }
            let table = self.low_gigabytes.0[gigabyte] & !0xfff;
            // One of `fine`, found again by its address.
            let fine = &mut self.fine[((table - at(&self.fine[0])) / 4096) as usize];
            let entry = &mut fine.0[(pa >> 21) as usize & 511];
            if *entry == 0 {
                *entry = pa | kind.bits() | ACCESSED | PRESENT;
            }
            pa += BLOCK;
        }
        barrier();
        true
    }

    /// The kernel's image: `bytes` from `pa` at the kernel's own address `va`, both on a block's boundary.
    pub fn kernel(&mut self, va: u64, pa: u64, bytes: u64) -> bool {
        let first = (va >> 21) as usize & 511;
        let blocks = bytes.div_ceil(BLOCK) as usize;
        if va % BLOCK != 0 || pa % BLOCK != 0 || first + blocks > 512 || va >> 48 != 0xffff {
            return false;
        }
        self.high.0[(va >> 39) as usize & 511] = at(&self.high_gigabytes) | TABLE;
        self.high_gigabytes.0[(va >> 30) as usize & 511] = at(&self.high_fine) | TABLE;
        for i in 0..blocks {
            self.high_fine.0[first + i] = pa + i as u64 * BLOCK | Kind::Code.bits() | ACCESSED | PRESENT;
        }
        barrier();
        true
    }
}

/// The table walk sees entries written before; new ones need nothing more (none is ever changed).
fn barrier() {
    #[cfg(target_os = "none")]
    unsafe {
        core::arch::asm!("dsb ishst", "isb");
    }
}

/// TCR_EL1 for both halves, 48-bit addresses in 4 KiB pages, with as much physical address and
/// as many address space numbers as the processor has (`mmfr0`).
pub fn tcr(mmfr0: u64) -> u64 {
    let half = 16 | 1 << 8 | 1 << 10 | 3 << 12;
    let physical = (mmfr0 & 0xf).min(5);
    let wide_asids = (mmfr0 >> 4 & 0xf == 2) as u64;
    half | half << 16 | 2 << 30 | physical << 32 | wide_asids << 36
}
