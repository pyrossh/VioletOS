//! The loader of the Moto G Play 2024. Motorola's bootloader starts it (head.S) on one core, with
//! no translation and with the phone's device tree. It wakes the parts of the phone that need
//! Qualcomm's firmware, puts the kernel, the supervisor and the apps to where they run, and starts
//! seL4 on all cores. The log (console.rs) has what it finds and does, and pages shared with the
//! services have what they need of it. A part that does not work costs what it is for; the start
//! ends only without what nothing runs without.
#![no_std]
#![allow(clippy::missing_safety_doc)]

#[path = "../adreno.rs"]
mod adreno;
mod bootconfig;
mod caches;
mod chosen;
mod clocks;
mod codec;
mod console;
#[path = "../../../boot/loader/device_tree.rs"]
#[allow(dead_code)] // chosen.rs reads it in one pass
mod device_tree;
mod ext4;
mod firmware;
mod glink;
mod gpu;
#[path = "../wlan/handoff.rs"]
mod handoff;
mod ipa;
#[path = "../../../services/storage/journal.rs"]
#[allow(dead_code)] // the supervisor writes it
mod journal;
/// ROOT and ROOT_BYTES, the supervisor's memory, its ROOT_ENTRY, and CORES, by build.py.
mod layout {
    include!(env!("FOGONA_LAYOUT_RS"));
}
mod lz4;
mod machine;
mod mmi;
mod modem_files;
mod observe;
mod pages;
mod partitions;
mod pas;
mod payload;
#[path = "../queues.rs"]
mod queues;
mod ramdisk;
#[path = "../../../services/storage/sha256.rs"]
#[allow(dead_code)]
mod sha256;
#[path = "../smem.rs"]
mod smem;
mod smmu;
mod speaker;
mod start;
mod tables;
mod touch;
mod ufs;
#[path = "../wcd937x.rs"]
mod wcd937x;
mod wlan;
#[path = "../word.rs"]
mod word;
use word as shared;

use chosen::Chosen;
use console::{die, line, say};
use core::ops::Range;
use firmware::{Loaded, Processor, Wanted, AUDIO, MODEM};
use machine::{barrier, clear, get, level, memory, put};
use partitions::Partitions;

/// The image has the modem, Wi-Fi and the audio DSP, or none of them.
const RADIO: bool = cfg!(fogona_wlan);

/// What the services share, among it the devices' memory and the root key's page.
const SHARED: Range<u64> = 0xc500_0000..0xc590_0000;
const NETWORK: Range<u64> = 0xc400_0000..0xc4a4_3000;
const ROOT_KEY: u64 = 0xc501_3000;
/// For the Audio service: that the DSP plays, and what of the sound chip works.
const SOUND: usize = 0xc520_4000;
/// The modem's own way to memory: its firmware, packed, until it is started.
const DATA_PATH: Range<u64> = 0xc699_0000..0xc69a_0000;
/// The fingerprint sensor's trusted app, and the memory it shares with the service.
const FINGERPRINT: Range<u64> = 0xf200_0000..0xf240_0000;
const FINGERPRINT_SHARED: Range<u64> = 0xf240_0000..0xf2c0_0000;
/// Behind what the GPU service is told: the kind of chip.
const CHIP_KIND: usize = 0xf103_f4c0;

extern "C" {
    /// In the image's first words (head.S), and filled in by build.py: which build this is, and
    /// the ramdisk it belongs with.
    static fogona_image_stamp: [u8; 40];
    static fogona_initfs_meta: ramdisk::Expected;
}
fn bytes(of: &Range<u64>) -> usize {
    (of.end - of.start) as usize
}

impl firmware::Board for ufs::Disk {
    fn log(&mut self, what: &str, value: u64) {
        line(what, value);
    }
    fn prepare(&mut self, of: &Processor, header: &[u8], span: u32) -> bool {
        of.prepare(header, span)
    }
}

/// What of the other processors' firmware is in place.
#[derive(Default)]
struct Processors {
    /// The audio DSP's segments, once it may start.
    audio: Option<usize>,
    /// The size of what is at DATA_PATH.
    data_path: usize,
}

/// The modem's, the audio DSP's and Wi-Fi's firmware, and all that Radio needs with it. The modem
/// itself starts later, once Radio is there to answer it.
fn processors(tree_at: u64) -> Processors {
    let image = caches::image();
    let mut done = Processors::default();
    if !RADIO {
        return done;
    }
    if image.contains(&tree_at) {
        line("modem: boot image overlaps FDT ", tree_at);
        return done;
    }
    let mut disk = ufs::Disk::open();
    let partitions = disk.as_mut().map(Partitions::read);
    let mut disk = disk.zip(partitions);
    let program = disk.as_mut().and_then(|(disk, partitions)| wlan::prepare(disk, partitions, chosen::tree(tree_at, &image)));
    if program.is_none() {
        say("wlan: loader preparation failed\n");
    }
    let audio = image.end <= MODEM.base as u64 && !(AUDIO.base as u64..AUDIO.end as u64).contains(&tree_at);

    if !payload::modem().is_empty() || !payload::audio().is_empty() {
        if program.is_some() {
            if packed(&MODEM, payload::modem()).is_some() {
                hand_to_radio();
            }
            tell(None);
        }
        done.audio = audio.then(|| packed(&AUDIO, payload::audio())).flatten();
        return done;
    }
    if program.is_none() && !audio {
        return done;
    }
    let (result, trial) = match &mut disk {
        Some((disk, partitions)) => from_disk(disk, partitions, program, audio),
        None => (Err(firmware::Fault::Disk), false),
    };
    wlan::handoff().firmware.slot_trial.set(trial as u8);
    match result {
        Ok(loaded) => {
            if program.is_some() {
                wlan::handoff().blobs[wlan::PROGRAM][1].set(loaded.wifi);
                hand_to_radio();
                tell(Some(&loaded));
            }
            done = Processors { audio: audio.then_some(loaded.audio_segments), data_path: loaded.ipa };
        }
        Err(fault) => line("ufs_fw: failed ", -(fault as i64) as u64),
    }
    done
}

/// From the phone's own partitions, all of it at once.
fn from_disk(disk: &mut ufs::Disk, partitions: &Partitions, program: Option<usize>, audio: bool) -> (Result<Loaded, firmware::Fault>, bool) {
    let radio = program.is_some();
    let of = |p: &Processor| p.base as u64..p.end as u64;
    let modem = if radio { of(&MODEM) } else { 0..0 };
    let sound = if audio { of(&AUDIO) } else { 0..0 };
    let wifi = if radio { wlan::FIRMWARE } else { 0..0 };
    let path = if radio && payload::data_path().is_empty() { DATA_PATH } else { 0..0 };
    let cached = [ramdisk::APPS, wifi.clone(), modem.clone(), sound.clone(), path.clone(), ufs::BLOCKS];
    // SAFETY: nothing uses these before what is loaded into them, and no two overlap.
    let at = |r: &Range<u64>| (!r.is_empty()).then(|| unsafe { memory(r.start, bytes(r)) });
    let want = Wanted {
        manifest: payload::manifest(),
        stamp: unsafe { &*&raw const fogona_image_stamp },
        wifi: at(&wifi).map(|all| &mut all[program.unwrap_or(0)..]),
        modem: at(&modem),
        audio: at(&sound),
        ipa: at(&path),
        stage: unsafe { memory(ramdisk::APPS.start, bytes(&ramdisk::APPS)) },
    };
    caches::with(&cached, &[ufs::REQUEST, pas::HEADERS], || firmware::load(disk, partitions, want))
}

/// What an image has with it instead: how many segments it has, once they are in place.
fn packed(of: &'static Processor, blob: &[u8]) -> Option<usize> {
    let all = ramdisk::APPS;
    let size = lz4::size(blob).filter(|&size| size <= bytes(&all))?;
    let used = all.start..all.start + size.next_multiple_of(64) as u64;
    // SAFETY: the apps come here only later.
    let stage = unsafe { memory(all.start, size) };
    let unpacked = caches::with(&[used], &[], || lz4::unpack(blob, stage));
    if unpacked.is_none() {
        line("loader: lz4 dsp err ", !0);
    }
    let segments = unpacked.and_then(|_| of.load(stage));
    stage.fill(0);
    segments
}

/// The modem gets its memory, and Radio may go on.
fn hand_to_radio() {
    barrier();
    if pas::give_to_modem() {
        barrier();
        wlan::handoff().ready.set(handoff::PREPARED);
    }
}
/// Which firmware it is, for who asks the phone. None: the image's own.
fn tell(loaded: Option<&Loaded>) {
    let to = &wlan::handoff().firmware;
    let mut label = *b"embedded\0\0\0\0\0\0\0\0";
    let (mut source, mut entry) = (1, None);
    if let Some(loaded) = loaded {
        (source, entry, label) = (2 + loaded.other_slot as u8, loaded.entry, loaded.label);
        to.allow_any_signed.set(loaded.any as u8);
        to.used_fallback_slot.set(loaded.other_slot as u8);
        to.loaded_lun.set(loaded.unit);
        [&to.modem_mdt, &to.modem, &to.wlanmdsp].iter().zip(loaded.digests).for_each(|(to, v)| to.set(v));
    }
    to.source.set(source);
    to.matched_entry.set(entry.map_or(-1i8, |i| i as i8) as u8);
    to.label.iter().zip(label).for_each(|(to, c)| to.set(c));
    to.magic.set(handoff::FIRMWARE);
}

/// The picture until the system draws its own.
fn picture() {
    const WIDTH: usize = 720;
    // SAFETY: the screen reads it all the time, and nobody else writes it.
    let screen = unsafe { machine::words(0x5c00_0000, WIDTH * 1600 / 2) };
    let (bar, rest) = screen.split_at_mut(WIDTH * 72 / 2);
    let (violet, light) = bar.split_at_mut(WIDTH * 64 / 2);
    for (part, colour) in [(violet, 0xff7b_4bc4u64), (light, 0xfff5_eedc), (rest, 0xff1e_1828)] {
        part.fill(colour << 32 | colour);
    }
    barrier();
}

fn graphics() {
    const KIND: usize = 0x01b4_6004;
    let kind = get(KIND) >> 21 & 0xff;
    line("gpuqa: speed_bin ", kind as u64);
    line("gpuqa: gaming_bin ", (get(KIND + 0x28) >> 13 & 1) as u64);
    let good = gpu::start();
    put(CHIP_KIND, 0xfee1_0000 | kind);
    if cfg!(clock_observer) && good {
        observe::log(kind);
    }
    for (what, at) in [("gpuqa: tm15 ", 0x0441_10dc), ("gpuqa: L ", 0x0599_0004), ("gpuqa: alpha ", 0x0599_0008), ("gpuqa: user ", 0x0599_000c), ("gpuqa: cfg ", 0x0599_1020)] {
        line(what, get(at) as u64);
    }
}

/// The modem's own way to memory. It must run before the modem does.
fn data_path(size: usize) {
    clocks::log_sim_pins();
    let reaches = smmu::ipa();
    line("ipa: SMMU SID 0x140..2 map ", reaches as u64);
    let mut packed = payload::data_path();
    if packed.is_empty() {
        // SAFETY: what `from_disk` put there, and nothing changes it before it is started.
        packed = unsafe { memory(DATA_PATH.start, size) };
    }
    let started = if packed.is_empty() { 0 } else { pas::start_ipa(packed) };
    let to = &wlan::handoff().ipa;
    clear(to as *const _ as u64, size_of_val(to));
    to.loader_diag.set(reaches as u32 | started);
    clear(wlan::IPA_MEMORY.start, bytes(&wlan::IPA_MEMORY));
}

/// The key that this phone's storage begins with, and what only this level may read.
fn root_key() {
    let instructions: u64;
    unsafe { core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) instructions, options(nomem, nostack)) };
    // SAFETY: a page of its own among the shared ones, which are empty.
    let page = unsafe { memory(ROOT_KEY, 0x208) };
    page[128..168].copy_from_slice(unsafe { &*&raw const fogona_image_stamp });
    let key = payload::root_key();
    if let Some(to) = page[..128].get_mut(..key.len()) {
        to.copy_from_slice(key);
    }
    // For Storage (storage.rs `cpu_has_aes`), which cannot read it itself.
    page[0x200..0x204].copy_from_slice(b"ISAR");
    page[0x204..].copy_from_slice(&(instructions as u32).to_le_bytes());
}

fn fingerprint() {
    let from = payload::fingerprint();
    // SAFETY: this app's own memory.
    let to = unsafe { memory(FINGERPRINT.start, bytes(&FINGERPRINT)) };
    let used = if from.starts_with(b"FPTZ") {
        lz4::zeros(from, to)
    } else if from.len() <= to.len() {
        to[..from.len()].copy_from_slice(from);
        from.len()
    } else {
        0
    };
    line("loader: fp_ta     ", used as u64);
    let rest = &mut to[used..];
    let page = rest.len().min(4096);
    rest[..page].fill(0);
    clear(FINGERPRINT_SHARED.start, bytes(&FINGERPRINT_SHARED));
}

/// From head.S: where the device tree is, and when this began.
#[no_mangle]
extern "C" fn loader_main(tree_at: u64, entered: u64) -> ! {
    let image = caches::image();
    console::begin();
    line("loader: EL        ", level());
    line("loader: FDT       ", tree_at);
    line("loader: image     ", image.start);
    line("loader: image_end ", image.end);
    if image.start != machine::MEMORY.start {
        die("not where link.ld has it");
    }
    clocks::log_all();
    let chosen = || Chosen::of(chosen::tree(tree_at, &image)?);
    if let Some(chosen) = chosen() {
        chosen.log_panel();
    }
    if RADIO {
        wlan::begin();
    }
    touch::start(payload::touch());
    #[cfg(fp_probe)]
    probe();
    clocks::quiet_pins();

    let processors = processors(tree_at);
    if RADIO {
        speaker::log();
    }
    let sound = processors.audio.filter(|&segments| AUDIO.start(segments)).map_or(0, |_| glink::start());
    picture();
    if !start::is_kernel(payload::kernel()) {
        die("bad kernel ELF");
    }
    [&SHARED, &NETWORK].into_iter().for_each(|r| clear(r.start, bytes(r)));
    if RADIO {
        wlan::handoff().codec_ready.set(sound);
        put(SOUND + 0x40, sound);
        put(SOUND, wlan::handoff().dsp_ready.get());
        line("camera: SMMU SID 0x400 map ", smmu::camera() as u64);
        clear(smmu::DSP_REQUESTS.start, bytes(&smmu::DSP_REQUESTS));
        line("fastrpc: SMMU SID 0x1c3..7 map ", smmu::dsp_requests() as u64);
    }
    if cfg!(fogona_gpu) {
        graphics();
    }
    if RADIO {
        data_path(processors.data_path);
    }
    smmu::display();
    root_key();
    // SAFETY: a constant of the image.
    let apps_end = ramdisk::load(unsafe { &*&raw const fogona_initfs_meta }, payload::apps(), chosen());
    if cfg!(fp_service) {
        fingerprint();
    }
    let kernel = start::load(payload::kernel(), payload::root());
    let written = [
        SHARED,
        NETWORK,
        ramdisk::APPS.start..apps_end,
        wlan::FIRMWARE,
        wlan::IPA_MEMORY,
        smmu::TABLES,
        smmu::DSP_REQUESTS,
        FINGERPRINT.start..FINGERPRINT_SHARED.end,
        CHIP_KIND as u64 & !4095..(CHIP_KIND as u64 | 4095) + 1,
    ];
    start::start(&start::Last { kernel, written: &written, entered })
}

/// A development image's look at the fingerprint sensor (fp_probe.c).
#[cfg(fp_probe)]
fn probe() {
    extern "C" {
        fn fogona_fp_probe(text: extern "C" fn(*const core::ffi::c_char), number: extern "C" fn(*const core::ffi::c_char, u64));
    }
    fn of<'a>(text: *const core::ffi::c_char) -> &'a str {
        // SAFETY: the texts in that file.
        unsafe { core::ffi::CStr::from_ptr(text) }.to_str().unwrap_or("")
    }
    extern "C" fn text(what: *const core::ffi::c_char) {
        say(of(what));
    }
    extern "C" fn number(what: *const core::ffi::c_char, value: u64) {
        line(of(what), value);
    }
    unsafe { fogona_fp_probe(text, number) }
}
#[cfg(fp_probe)]
#[no_mangle]
extern "C" fn read_counter() -> u64 {
    machine::ticks()
}
#[cfg(fp_probe)]
#[no_mangle]
extern "C" fn read_cntfrq() -> u64 {
    machine::frequency()
}

/// From head.S: something above did what this phone cannot do.
#[no_mangle]
extern "C" fn loader_fault(level: u64, what: u64, at: u64, address: u64) -> ! {
    say("loader: EXCEPTION\n");
    for (name, v) in [("  EL  ", level), ("  ESR ", what), ("  ELR ", at), ("  FAR ", address)] {
        line(name, v);
    }
    die("exception")
}
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    if let Some(place) = info.location() {
        say(place.file());
        line(":", place.line() as u64);
    }
    die("panic")
}
