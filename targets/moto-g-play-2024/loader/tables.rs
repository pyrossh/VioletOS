//! The tables by which the phone's other devices reach its memory: each address is its own, or one
//! that the device was given, and what no entry names does not exist for it.
use core::ops::Range;

/// Entries: memory that a device writes, or only reads, and never runs.
pub const WRITTEN: u64 = NEVER_RUN | WORKED;
pub const READ: u64 = NEVER_RUN | 0x7c0;
const NEVER_RUN: u64 = 3 << 53;
/// It may be written, and run too.
const WORKED: u64 = 0x740;
/// Only read, and run: whoever may write a page cannot run it.
const RUN: u64 = 0x7c0;
pub const BLOCK: u64 = 1;
pub const PAGE: u64 = 3;
pub const TABLE: u64 = 3;
pub const MEGAS: usize = 2 << 20;

pub fn fill(table: &mut [u64], memory: Range<u64>, each: usize, kind: u64) {
    table.iter_mut().zip(memory.step_by(each)).for_each(|(e, at)| *e = at | kind);
}

/// The four tables of the graphics chip. The SMMU reads them where they are, and the chip itself
/// has no entry for them: no command may change what it reaches.
pub const GRAPHICS: [u64; 4] = [0xf100_0000, 0xf100_1000, 0xf100_2000, 0xf100_3000];
/// What it reaches (gpu_address_space.rs checks each entry later): the system's two pictures,
/// those of open apps, and its own 48 MiB without two parts. `games`: with the games' private
/// tables beside this one, whose translations must not be taken for these.
pub fn graphics([giga, screen, own, pages]: [&mut [u64]; 4], games: bool) {
    // The service's (supervisor.rs `open_memory`): the fingerprint sensor's trusted app.
    const HIDDEN: Range<u64> = 0xf200_0000..0xf2c0_0000;
    let private = if games { 1 << 11 } else { 0 };
    giga[1] = GRAPHICS[1] | TABLE;
    giga[3] = GRAPHICS[2] | TABLE;
    let block = private | BLOCK;
    let part = |at: u64| (at >> 21) as usize % 512;
    fill(&mut screen[part(0x5c00_0000)..], 0x5c00_0000..0x5cc0_0000, MEGAS, WRITTEN | block);
    fill(&mut own[part(0xd600_0000)..], 0xd600_0000..0xd700_0000, MEGAS, WRITTEN | block);
    own[part(0xf100_0000)] = GRAPHICS[3] | TABLE;
    fill(&mut own[part(0xf120_0000)..], 0xf120_0000..HIDDEN.start, MEGAS, WORKED | block);
    // No system command reaches what belongs to a game.
    let pool = if games { 0xf340_0000 } else { HIDDEN.end };
    fill(&mut own[part(pool)..], pool..0xf400_0000, MEGAS, WRITTEN | block);
    // Its microcode, the ring with what it writes back, and programs.
    for (memory, kind) in [(0xf101_0000..0xf102_0000, RUN), (0xf102_0000..0xf104_0000, WORKED), (0xf104_0000..0xf120_0000u64, RUN)] {
        fill(&mut pages[(memory.start >> 12) as usize % 512..], memory, 4096, kind | private | PAGE);
    }
}
