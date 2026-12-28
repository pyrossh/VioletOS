//! What Radio needs that only the loader can give it: the modem's own memory from the disk, files
//! and firmware, its share of the memory that devices write, and random numbers. Radio finds it all
//! by the page they share (wlan/handoff.rs).
use super::chosen::{pieces, take_seed, Chosen};
use super::console::line;
use super::handoff::{Handoff, CELL_DIAGNOSIS};
use super::machine::{clear, memory};
use super::mmi::Phone;
use super::partitions::Partitions;
use super::ufs::Disk;
use super::{caches, lz4, modem_files, payload, smmu};
use core::ops::Range;

/// What Wi-Fi, and the modem's data path, read and write by themselves.
pub const WIFI_MEMORY: Range<u64> = 0xc660_0000..0xc680_0000;
pub const IPA_MEMORY: Range<u64> = 0xc698_0000..0xc6a0_0000;
const OWN: [Range<u64>; 3] = [0xc6a0_0000..0xc6c8_0000, 0xc6c8_0000..0xc6f0_0000, 0xc6f0_0000..0xc6f2_0000];
const FILES: Range<u64> = 0xc6f2_0000..0xc700_0000;
pub const FIRMWARE: Range<u64> = 0xc700_0000..0xc780_0000;

/// The pieces of firmware there, by their places in the hand-over.
const FSG: usize = 0;
pub const PROGRAM: usize = 1;
const BOARD: usize = 2;
const RULES: usize = 3;

/// The page shared with Radio and the supervisor.
pub fn handoff() -> &'static Handoff {
    // SAFETY: cells, in memory that is this page's from the start of the loader on.
    unsafe { &*(0xc680_2000 as *const Handoff) }
}
fn all(of: Range<u64>) -> &'static mut [u8] {
    // SAFETY: each of the regions above is named once in here.
    unsafe { memory(of.start, (of.end - of.start) as usize) }
}

/// Nothing is known yet: this page may still say what the start before this one did.
pub fn begin() {
    let page = handoff();
    page.ready.set(0);
    page.stage.set(0);
    page.detail.set(0);
    page.last_event[0].set(0);
    page.dsp_ready.set(0);
    let sound = [&page.audio_blocks, &page.audio_frames, &page.audio_errors, &page.audio_peak, &page.codec_ready, &page.jack_sample, &page.headphone_on];
    let microphone = [&page.mic_frames, &page.mic_error, &page.mic_peak, &page.audio_request, &page.audio_serial];
    sound.into_iter().chain(microphone).for_each(|word| word.set(0));
    clear(&page.firmware as *const _ as u64, size_of_val(&page.firmware));
    clear(&page.crash as *const _ as u64, size_of_val(&page.crash));
}

/// Prepare it all. Where in FIRMWARE the Wi-Fi program goes, or None: Radio must stay off.
pub fn prepare(disk: &mut Disk, partitions: &Partitions, tree: Option<&mut [u8]>) -> Option<usize> {
    if !smmu::wifi() {
        return None;
    }
    let to = handoff();
    let own = modem_files::own_memory(disk, partitions, OWN.map(all), line)?;
    clear(&to.files as *const _ as u64, size_of_val(&to.files));
    modem_files::gather(disk, partitions, &to.files, all(FILES));
    let list = &to.files;
    line("rfs: preseed files/bytes ", (list.flags.get() as u64) << 48 | (list.file_count.get() as u64) << 32 | list.total_bytes.get() as u64);

    let (firmware, mut used) = (all(FIRMWARE), 0);
    let place = |to: &[super::word::Shared<u32>; 2], from: usize, bytes: usize| {
        to[0].set(from as u32);
        to[1].set(bytes as u32);
    };
    for (i, blob) in [(FSG, payload::fsg()), (BOARD, payload::board()), (RULES, payload::regdb())] {
        if blob.is_empty() {
            return None;
        }
        firmware.get_mut(used..)?.get_mut(..blob.len())?.copy_from_slice(blob);
        place(&to.blobs[i], used, blob.len());
        used += blob.len();
    }
    used = used.next_multiple_of(16);
    // The program comes from the phone's own partition, unless the image has it with it.
    let packed = payload::wifi();
    let program = if packed.is_empty() { 0 } else { lz4::unpack(packed, firmware.get_mut(used..)?)? };
    place(&to.blobs[PROGRAM], used, program);
    to.efs_bytes.iter().zip(own).for_each(|(to, bytes)| to.set(bytes));

    let tree = tree?;
    if let Some(chosen) = Chosen::of(tree) {
        chosen.log();
        let phone = Phone::of(&chosen, chosen.configuration(&caches::image()));
        let status = phone.publish();
        for (what, text) in [("dev", phone.device()), ("rad", phone.region()), ("car", phone.carrier())] {
            pieces("mmi ", what.as_bytes(), text, 1);
        }
        let told = &to.cell_diagnosis;
        clear(told as *const _ as u64, size_of_val(told));
        told.mmi_smem_status.set(status);
        told.mmi_smem_rev.set(phone.revision());
        told.mmi_smem_radio.set(phone.region_number());
        told.mmi_smem_dev[..15].iter().zip(phone.device()).for_each(|(to, &c)| to.set(c));
        told.magic.set(CELL_DIAGNOSIS);
    }
    let seed = take_seed(tree);
    line("wlan: boot entropy available ", seed.is_some() as u64);
    to.seed.iter().zip(seed?).for_each(|(to, b)| to.set(b));
    Some(used)
}
