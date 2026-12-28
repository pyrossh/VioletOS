//! The phone's disk (UFS), which the bootloader leaves running: one read at a time, in a queue of
//! the loader's own, and the bootloader's queue is put back afterwards. There is no write in here.
use super::console::{line, serve};
use super::ext4::{BLOCK, RUN};
use super::machine::{barrier, clear, flush, get, memory, put, until};
use core::ops::Range;

const HOST: usize = 0x0480_4000;
const STATUS: usize = HOST + 0x30;
const LIST: usize = HOST + 0x50;
const LIST_HIGH: usize = HOST + 0x54;
const DOORBELL: usize = HOST + 0x58;
const RUN_LIST: usize = HOST + 0x60;

/// What it reads by itself: the list with the one request, the command, and then the blocks. All
/// of it is Wi-Fi's memory later, and empty again.
pub const REQUEST: Range<u64> = 0xc660_0000..0xc661_0000;
const COMMAND: u64 = REQUEST.start + 0x1000;
pub const BLOCKS: Range<u64> = REQUEST.end..REQUEST.end + RUN * BLOCK as u64;

pub struct Disk {
    before: [u32; 3],
}
impl Disk {
    /// None if the bootloader did not leave it ready.
    pub fn open() -> Option<Self> {
        if get(STATUS) & 3 != 3 || get(DOORBELL) != 0 {
            return None;
        }
        let before = [LIST, LIST_HIGH, RUN_LIST].map(get);
        Self::queue([REQUEST.start as u32, 0, 1]);
        Some(Disk { before })
    }
    fn queue([list, high, run]: [u32; 3]) {
        put(RUN_LIST, 0);
        put(LIST, list);
        put(LIST_HIGH, high);
        put(RUN_LIST, run);
    }
}
impl Drop for Disk {
    fn drop(&mut self) {
        if get(DOORBELL) & 1 != 0 {
            // It may still write into the memory that was to be given back. The watchdog ends that.
            line("modem: UFS snapshot timed out ", 1);
            loop {
                unsafe { core::arch::asm!("wfe", options(nomem, nostack)) };
            }
        }
        Self::queue(self.before);
        clear(REQUEST.start, (BLOCKS.end - REQUEST.start) as usize);
    }
}
impl super::partitions::Disk for Disk {
    fn blocks(&mut self, unit: u32, first: u32, count: u32) -> Option<&[u8]> {
        if !(1..=RUN as u32).contains(&count) || get(DOORBELL) & 1 != 0 {
            return None;
        }
        serve();
        let bytes = count * BLOCK as u32;
        flush(BLOCKS.start, BLOCKS.start + bytes as u64);
        clear(REQUEST.start, 2 * BLOCK);
        let list = REQUEST.start as usize;
        // A read, whose status is not there yet; the command, the answer 128 words after it and one
        // piece of memory for the blocks 256 words after it.
        [(0, 0x1500_0000), (8, 15), (16, COMMAND as u32), (24, 128 << 16 | 128), (28, 256 << 16 | 1)].into_iter().for_each(|(at, v)| put(list + at, v));
        // SAFETY: the page of the command, which the controller reads after the doorbell.
        let command = unsafe { memory(COMMAND, BLOCK) };
        command[..3].copy_from_slice(&[1, 0x40, unit as u8]);
        command[12..16].copy_from_slice(&bytes.to_be_bytes());
        command[16] = 0x28; // SCSI READ (10)
        command[18..22].copy_from_slice(&first.to_be_bytes());
        command[24] = count as u8;
        command[1024..1028].copy_from_slice(&(BLOCKS.start as u32).to_le_bytes());
        command[1036..1040].copy_from_slice(&(bytes - 1).to_le_bytes());
        put(DOORBELL, 1);
        if !until(2_000_000, || get(DOORBELL) & 1 == 0) {
            return None;
        }
        barrier();
        // Nothing of it was used meanwhile, but the processor may have guessed.
        super::machine::forget(BLOCKS.start, BLOCKS.start + bytes as u64);
        let answer = get(COMMAND as usize + 512);
        let good = get(list + 8) & 15 == 0 && answer & 0xff == 0x21 && get(COMMAND as usize + 516) >> 16 == 0;
        // SAFETY: the next read, which changes it, takes all of `self`.
        good.then(|| unsafe { &*memory(BLOCKS.start, bytes as usize) })
    }
}
