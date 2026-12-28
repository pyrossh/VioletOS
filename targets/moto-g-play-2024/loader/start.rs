//! The last steps: the kernel and the supervisor go to where they run, the other cores wake up, and
//! all of them enter seL4 through the same tables (head.S brings the others there by themselves).
use super::caches::{self, translation, TABLES};
use super::clocks;
use super::console::{die, line, longest_quiet, say};
use super::layout::{CORES, ROOT, ROOT_BYTES, ROOT_ENTRY};
use super::machine::{barrier, clear, forget, frequency, memory, secure, ticks, until, Only};
use super::pages::{kind, KINDS};
use super::word::Shared;
use core::arch::asm;
use core::ops::Range;

/// Every core's way into seL4. head.S reads it by its offsets.
#[repr(C, align(64))]
pub struct Way {
    kinds: Shared<u64>,
    translation: Shared<u64>,
    low: Shared<u64>,
    high: Shared<u64>,
    kernel: Shared<u64>,
    root: [Shared<u64>; 2],
    /// What the supervisor's addresses are less than its memory's.
    offset: Shared<u64>,
    entry: Shared<u64>,
    rest: [Shared<u64>; 7],
    cores: [Core; 8],
}
/// What a core says as it arrives, in a cache line of its own.
#[repr(C, align(64))]
struct Core {
    ready: Shared<u64>,
    level: Shared<u64>,
    id: Shared<u64>,
    kind: Shared<u64>,
}
const _: () = assert!(core::mem::offset_of!(Way, cores) == 0x80 && core::mem::offset_of!(Way, entry) == 0x40 && size_of::<Core>() == 64);
#[no_mangle]
static WAY: Way = unsafe { core::mem::zeroed() };

/// Which core is which number: the one the phone starts on, the four big ones, the other small ones.
const IDS: [u64; 8] = [0, 0x100, 0x101, 0x102, 0x103, 1, 2, 3];

/// The kernel's half of the addresses: one gigabyte.
#[repr(C, align(4096))]
struct High([[u64; 512]; 3]);
static HIGH: Only<High> = Only::new(High([[0; 512]; 3]));

/// The kernel, and what the processor's caches may still hold of the memory it starts with.
pub struct Kernel {
    entry: u64,
    base: u64,
    address: u64,
}

fn le(d: &[u8], at: usize) -> u64 {
    d.get(at..at + 8).map_or(0, |v| u64::from_le_bytes([v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]]))
}
pub fn is_kernel(elf: &[u8]) -> bool {
    elf.starts_with(b"\x7fELF\x02") && le(elf, 18) & 0xffff == 183
}

/// Put the kernel and the supervisor to where they run.
pub fn load(elf: &[u8], root: &[u8]) -> Kernel {
    let mut kernel = Kernel { entry: le(elf, 24), base: u64::MAX, address: 0 };
    let (table, size, count) = (le(elf, 32) as usize, le(elf, 54) as usize & 0xffff, le(elf, 56) as usize & 0xffff);
    let mut end = 0;
    for p in (0..count).map(|i| table + i * size).filter(|&p| le(elf, p) & 0xffff_ffff == 1) {
        let [from, address, to, bytes, room] = [8, 16, 24, 32, 40].map(|at| le(elf, p + at));
        // SAFETY: the kernel's memory, which nothing uses before it runs.
        let part = unsafe { memory(to, room as usize) };
        let (part, rest) = part.split_at_mut(bytes as usize);
        part.copy_from_slice(&elf[from as usize..][..bytes as usize]);
        rest.fill(0);
        if to < kernel.base {
            (kernel.base, kernel.address) = (to, address);
        }
        end = end.max(to + room);
    }
    line("loader: k_pbase   ", kernel.base);
    line("loader: kend      ", end);
    line("loader: k_entry   ", kernel.entry);
    if end > ROOT {
        die("kernel overlaps ROOT_PA");
    }
    line("loader: root_len  ", root.len() as u64);
    if root.len() as u64 > ROOT_BYTES - 8192 {
        die("root.bin exceeds ROOT_BYTES");
    }
    clear(ROOT, ROOT_BYTES as usize);
    // SAFETY: the supervisor's memory, as above.
    unsafe { memory(ROOT, root.len()) }.copy_from_slice(root);
    line("loader: ui_p      ", ROOT);
    line("loader: ui_entry  ", ROOT_ENTRY);
    kernel
}

#[allow(improper_ctypes)] // head.S only hands `with` on
extern "C" {
    /// Go on at EL1, if this is not that already.
    fn drop_to_el1(to: extern "C" fn(&Last) -> !, with: &Last) -> !;
    fn enter_kernel(root: u64, root_end: u64, offset: u64, entry: u64, no_tree: u64, no_size: u64, kernel: u64) -> !;
    static secondary_entry: [u8; 0];
}
pub struct Last<'a> {
    pub kernel: Kernel,
    /// All that was written where the system runs.
    pub written: &'a [Range<u64>],
    pub entered: u64,
}
pub fn start(last: &Last) -> ! {
    unsafe { drop_to_el1(enter, last) }
}

extern "C" fn enter(last: &Last) -> ! {
    // SAFETY: nobody else uses these tables any more, and there is no second call.
    let (low, High(high)) = unsafe { (TABLES.get(), HIGH.get()) };
    const GIGA: u64 = 1 << 30;
    const SHARED: u64 = 3 << 8;
    let here = caches::image().start & !(GIGA - 1);
    low.clear();
    low.gigabytes(|at| match at {
        _ if at == here => kind(3) | SHARED,
        0..0x4000_0000 => kind(0) | 3 << 53,
        0x4000_0000..0xc000_0000 => kind(3) | SHARED,
        _ => kind(4) | SHARED,
    });
    let kernel = &last.kernel;
    let [top, giga, mega] = high;
    top[(kernel.address >> 39) as usize & 511] = giga.as_ptr() as u64 | 3;
    giga[(kernel.address >> 30) as usize & 511] = mega.as_ptr() as u64 | 3;
    for (entry, at) in mega.iter_mut().zip((kernel.base & !(GIGA - 1)..).step_by(2 << 20)) {
        *entry = at | kind(4) | SHARED | 1;
    }
    let (low, high) = (low.root(), high.as_ptr() as u64);

    let how = translation();
    for (word, v) in [(&WAY.kinds, KINDS), (&WAY.translation, how), (&WAY.low, low), (&WAY.high, high), (&WAY.kernel, kernel.entry), (&WAY.root[0], ROOT), (&WAY.root[1], ROOT + ROOT_BYTES), (&WAY.offset, ROOT - ROOT_ENTRY), (&WAY.entry, ROOT_ENTRY)] {
        word.set(v);
    }
    // Before another core writes: what this one forgets after that would be theirs.
    last.written.iter().chain([&(kernel.base..ROOT + ROOT_BYTES), &caches::image()]).for_each(|r| forget(r.start, r.end));
    if CORES > 1 {
        others();
    }

    let ms = frequency() / 1000;
    line("loader: ms        ", (ticks() - last.entered) / ms);
    line("loader: quiet ms  ", longest_quiet() / ms);
    unsafe {
        asm!("dsb sy", "msr mair_el1, {}", "msr tcr_el1, {}", "msr ttbr0_el1, {}", "msr ttbr1_el1, {}", "isb", "tlbi vmalle1", "dsb sy", "ic iallu", "dsb sy", "isb",
             "mrs {x}, sctlr_el1", "orr {x}, {x}, #1", "orr {x}, {x}, #4", "orr {x}, {x}, #(1 << 12)", "msr sctlr_el1, {x}", "isb",
             in(reg) KINDS, in(reg) how, in(reg) low, in(reg) high, x = out(reg) _);
    }
    say("loader: MMU on -> entering VioletOS seL4\n");
    unsafe { enter_kernel(ROOT, ROOT + ROOT_BYTES, ROOT - ROOT_ENTRY, ROOT_ENTRY, 0, 0, kernel.entry) }
}

/// Wake the other cores, and wait until each has its translation on.
fn others() {
    let (id, kind): (u64, u64);
    unsafe { asm!("mrs {}, mpidr_el1", "mrs {}, midr_el1", out(reg) id, out(reg) kind, options(nomem, nostack)) };
    line("smp: target_cores ", CORES as u64);
    line("smp: cpu0 mpidr   ", id);
    line("smp: cpu0 midr    ", kind);
    for (i, &id) in IDS.iter().enumerate().take(CORES).skip(1) {
        let error = secure(0xc400_0003, id, [unsafe { secondary_entry.as_ptr() } as u64, i as u64, 0, 0]).0;
        if error != 0 {
            line("smp: cpu_on idx   ", i as u64);
            line("smp: cpu_on mpidr ", id);
            line("smp: cpu_on err   ", error);
            die("psci_cpu_on failed");
        }
    }
    for (i, (core, &id)) in WAY.cores.iter().zip(&IDS).enumerate().take(CORES).skip(1) {
        if !until(1_000_000, || core.ready.get() != 0) {
            line("smp: timeout idx  ", i as u64);
            line("smp: timeout mpidr", id);
            line("smp: timeout el   ", core.level.get());
            line("smp: timeout midr ", core.kind.get());
            die("smp secondary timeout");
        }
        barrier();
        line("smp: online idx   ", i as u64);
        line("smp:   mpidr      ", core.id.get());
        line("smp:   midr       ", core.kind.get());
        line("smp:   el         ", core.level.get());
    }
    // The big cores' clock runs only now.
    clocks::log("big_on", clocks::BIG);
}
