//! What this system knows about AArch64 and its Linux ABI, in one place.
//!
//! Pure `no_std` code with no kernel access: the sizes and register places the
//! kernel fixes, decoding of its fault messages into Linux system calls, the
//! page-table walk that maps one frame, ELF parsing and the initial user
//! stack. The kernel is reached only through the `Kernel` trait, so the same
//! code runs on the host against a model of seL4's page tables
//! (tests/host.rs) and on the target (targets/qemu64/root.rs).

#[path = "linux.rs"]
pub mod linux;
#[path = "signal64.rs"]
pub mod signal64;
#[path = "compat.rs"]
pub mod compat;
#[path = "enter64.rs"]
pub mod enter64;
#[path = "vdso64.rs"]
pub mod vdso64;

/// A machine word.
pub type Word = u64;

/// e_machine of a program (EM_AARCH64).
pub const ELF_MACHINE: u16 = 183;
/// One past the highest user address the kernel configuration allows.
pub const USER_TOP: Word = 0x0000_8000_0000_0000;
/// Stack alignment at a function call and at process entry.
pub const STACK_ALIGN: Word = 16;
/// The page size reported in `AT_PAGESZ`.
pub const PAGE_SIZE: Word = 4096;
/// Frame sizes the kernel offers, as address bits, smallest first.
pub const FRAME_BITS: [u8; 3] = [12, 21, 30];
/// Address bits spanned by one table at each level below the root, outermost
/// first. A frame of `b` bits needs every table whose span is larger than `b`.
pub const TABLE_SPANS: [u8; 3] = [39, 30, 21];

/// Is `[address, address + length)` a non-empty range of user addresses?
pub fn user_range(address: Word, length: Word) -> bool {
    length != 0 && address.checked_add(length).is_some_and(|end| end <= USER_TOP)
}
/// How many page tables lie between the root and a frame of `bits`.
pub fn tables_for(bits: u8) -> usize {
    TABLE_SPANS.iter().filter(|&&span| span > bits).count()
}

/// Words in the kernel's user context (seL4_UserContext): pc sp spsr x0..x8
/// x16 x17 x18 x29 x30 x9..x15 x19..x28 tpidr_el0 tpidrro_el0.
pub const CONTEXT_WORDS: usize = 36;
/// Where the fields this code sets live in it.
pub const CONTEXT_PC: usize = 0;
pub const CONTEXT_SP: usize = 1;
pub const CONTEXT_STATUS: usize = 2;
pub const CONTEXT_ARG0: usize = 3;
/// tpidr_el0, which a thread reads its TLS from (and sets itself: `msr
/// tpidr_el0`, saved and restored with the context).
pub const CONTEXT_TLS: usize = 34;

/// A thread's registers as the kernel reads and writes them (seL4_UserContext).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context {
    pub words: [Word; CONTEXT_WORDS],
}
/// The fresh context of a thread entering at `pc` with stack `sp`. Its status
/// register is 0: EL0t, interrupts enabled.
pub fn start_context(pc: Word, sp: Word, arg0: Word, tls: Word) -> Context {
    let mut context = Context { words: [0; CONTEXT_WORDS] };
    context.words[CONTEXT_PC] = pc;
    context.words[CONTEXT_SP] = sp & !(STACK_ALIGN - 1);
    context.words[CONTEXT_ARG0] = arg0;
    context.words[CONTEXT_TLS] = tls;
    context
}

// ---- The generic timer ----------------------------------------------------

/// The virtual counter of the ARM generic timer, which the kernel lets user
/// level read (KernelArmExportVCNTUser).
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
pub fn counter() -> u64 {
    let ticks: u64;
    unsafe { core::arch::asm!("isb", "mrs {t}, cntvct_el0", t = out(reg) ticks, options(nomem, nostack, preserves_flags)) };
    ticks
}
/// The counter's frequency in Hz, as the firmware (or QEMU) programmed it.
#[cfg(all(target_os = "none", target_arch = "aarch64"))]
pub fn counter_frequency() -> u64 {
    let hz: u64;
    unsafe { core::arch::asm!("mrs {f}, cntfrq_el0", f = out(reg) hz, options(nomem, nostack, preserves_flags)) };
    hz & 0xffff_ffff
}

// ---- Fault messages -------------------------------------------------------

/// Fault labels (seL4_Fault_tag) of the non-MCS kernel.
pub const FAULT_CAP: Word = 1;
pub const FAULT_UNKNOWN_SYSCALL: Word = 2;
pub const FAULT_USER_EXCEPTION: Word = 3;
pub const FAULT_VM: Word = 5;

/// The unknown-syscall fault message: eight argument registers, then FaultIP,
/// SP, LR, the status register and the number the kernel dispatched on.
pub const SYSCALL_WORDS: usize = 13;
/// Words of that message the kernel copies back into the thread on reply.
pub const SYSCALL_REPLY_WORDS: usize = 12;
const MR_IP: usize = 8;
const MR_SP: usize = 9;
const MR_NUMBER: usize = 12;

/// A Linux system call, as a thread made it.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Syscall {
    /// AArch64's number (linux::aarch64() names it).
    pub number: Word,
    pub args: [Word; 6],
    /// Address of the trapping instruction, and the stack pointer.
    pub pc: Word,
    pub sp: Word,
}

/// Decode an unknown-syscall fault. `None` when the message is not one a user
/// thread can have produced (a number that is not a Linux number).
///
/// Linux passes the number in x8 and leaves x7 alone;
/// kernel/sel4/aarch64/linux-svc.patch makes the kernel dispatch `svc #0` on
/// x8, so the reported number is x8.
pub fn decode_syscall(mrs: &[Word; SYSCALL_WORDS]) -> Option<Syscall> {
    // Linux numbers are small and positive. Anything else is not a system
    // call this runtime knows how to answer.
    if mrs[MR_NUMBER] >= 0x1_0000 {
        return None;
    }
    let mut args = [0; 6];
    args.copy_from_slice(&mrs[..6]);
    Some(Syscall { number: mrs[MR_NUMBER], args, pc: mrs[MR_IP], sp: mrs[MR_SP] })
}

/// Turn the fault message into the reply that returns `value` from the call:
/// the result register is set and the thread resumes after the instruction.
/// Every other register in the message is left as the thread had it.
pub fn syscall_return(mrs: &mut [Word; SYSCALL_WORDS], value: i64) {
    mrs[0] = value as Word;
    mrs[MR_IP] = mrs[MR_IP].wrapping_add(4);
}

/// The Open Runtime's fork-helper call as its dispatcher numbers it
/// (signal.rs FORK_NR); an app's gate makes it as signal64::FORK_NR.
pub const FORK_CALL: u32 = 0xf_0000;

/// The call a program made, in the one numbering the Open Runtime's
/// dispatcher, policy and Shield hooks know, and whether its structures need
/// converting (compat.rs). That numbering is the runtime's own: it is the
/// 32-bit ARM Linux one, which linux.rs maps every AArch64 number to, and no
/// program can use it.
///
/// A number is translated, never passed on raw: 63 is AArch64's read but the
/// dispatcher's dup2. A number the table lacks is None (ENOSYS), and so is
/// every call only the dispatcher has (open, fork, the 0xf0000 private range).
pub fn internal_call(number: Word) -> Option<(u32, linux::Layout)> {
    if number == signal64::FORK_NR {
        return Some((FORK_CALL, linux::Layout::Same));
    }
    linux::aarch64(number).map(|call| (u32::from(call.internal), call.layout))
}

/// A virtual-memory fault: where, at which instruction, and what the thread was doing.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct VmFault {
    pub pc: Word,
    pub address: Word,
    pub access: Access,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// Decode a VM fault message (IP, address, prefetch flag, fault status).
pub fn decode_vm_fault(mrs: &[Word; 4]) -> VmFault {
    let access = if mrs[2] != 0 {
        Access::Execute
    } else if mrs[3] & (1 << 6) != 0 {
        // ESR_EL1 of a data abort from EL0: WnR is bit 6.
        Access::Write
    } else {
        Access::Read
    };
    VmFault { pc: mrs[0], address: mrs[1], access }
}

// ---- Address spaces -------------------------------------------------------

/// What a mapping lets the thread do. Never write and execute together.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Protection {
    ReadOnly,
    ReadWrite,
    ReadExecute,
}

/// The kernel's answer to a mapping request, as far as the walk cares.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum MapError {
    /// A page table between the root and the frame is missing (seL4_FailedLookup).
    MissingTable,
    /// Something is already mapped there (seL4_DeleteFirst).
    Occupied,
    /// No memory or capability slot left for a table.
    Exhausted,
    /// Any other kernel error, with its code.
    Kernel(u32),
}

/// The kernel operations the walk needs. Capabilities are opaque numbers.
pub trait Kernel {
    /// Map `frame` (of `bits` address bits) at `va` in `vspace`.
    fn map_frame(&mut self, frame: usize, vspace: usize, va: Word, bits: u8, protection: Protection, device: bool) -> Result<(), MapError>;
    /// A fresh, empty page table.
    fn new_table(&mut self) -> Result<usize, MapError>;
    /// Install `table` at the outermost level still missing on the way to `va`.
    fn map_table(&mut self, table: usize, vspace: usize, va: Word) -> Result<(), MapError>;
}

/// Map one frame, creating the page tables the address still lacks.
///
/// The kernel says when a level is missing; each retry adds exactly one, so
/// the loop is bounded by the table depth. Returns how many tables it
/// created. Refuses (without touching the kernel) a frame size the kernel does
/// not have, a misaligned address, and any range outside user space.
pub fn map_frame<K: Kernel>(kernel: &mut K, vspace: usize, frame: usize, va: Word, bits: u8,
                            protection: Protection, device: bool) -> Result<usize, MapError> {
    if !FRAME_BITS.contains(&bits) || va & ((1 << bits) - 1) != 0 || !user_range(va, 1 << bits) {
        return Err(MapError::Kernel(u32::MAX));
    }
    let mut created = 0;
    loop {
        match kernel.map_frame(frame, vspace, va, bits, protection, device) {
            Err(MapError::MissingTable) if created < tables_for(bits) => {
                let table = kernel.new_table()?;
                kernel.map_table(table, vspace, va)?;
                created += 1;
            }
            other => return other.map(|()| created),
        }
    }
}

// ---- Programs -------------------------------------------------------------

/// One loadable segment of a program.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Segment {
    pub va: Word,
    pub offset: Word,
    pub file_bytes: Word,
    pub memory_bytes: Word,
    pub protection: Protection,
}

impl Segment {
    /// The whole pages the segment occupies: `[first, last)`, `None` if
    /// rounding up overflows. Checked, so a loader never computes it alone.
    pub fn page_span(&self, page: Word) -> Option<(Word, Word)> {
        let end = self.va.checked_add(self.memory_bytes)?;
        let last = end.checked_add(page - 1)? & !(page - 1);
        Some((self.va & !(page - 1), last))
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ElfError {
    Truncated,
    /// Not an ELF file, or one for another architecture or byte order.
    WrongFormat,
    /// Only statically linked, fixed-address executables (ET_EXEC) load here.
    NotStatic,
    /// A segment is both writable and executable.
    WritableCode,
    /// A segment lies outside the file or outside user space.
    BadSegment,
}

/// A parsed AArch64 executable: the entry point and its PT_LOAD segments.
pub struct Elf<'a> {
    image: &'a [u8],
    pub entry: Word,
    phoff: usize,
    phentsize: usize,
    phnum: usize,
}

fn le(image: &[u8], offset: usize, bytes: usize) -> Option<Word> {
    let slice = image.get(offset..offset.checked_add(bytes)?)?;
    let mut value = 0;
    for (i, b) in slice.iter().enumerate() {
        value |= Word::from(*b) << (8 * i);
    }
    Some(value)
}

impl<'a> Elf<'a> {
    pub fn parse(image: &'a [u8]) -> Result<Self, ElfError> {
        let ident = image.get(..16).ok_or(ElfError::Truncated)?;
        // 64-bit, little-endian.
        if &ident[..4] != b"\x7fELF" || ident[4] != 2 || ident[5] != 1 {
            return Err(ElfError::WrongFormat);
        }
        let field = |offset: usize, bytes: usize| le(image, offset, bytes).ok_or(ElfError::Truncated);
        if field(18, 2)? != Word::from(ELF_MACHINE) {
            return Err(ElfError::WrongFormat);
        }
        if field(16, 2)? != 2 {
            return Err(ElfError::NotStatic);
        }
        let elf = Elf {
            image,
            entry: field(24, 8)?,
            phoff: field(32, 8)? as usize,
            phentsize: field(54, 2)? as usize,
            phnum: field(56, 2)? as usize,
        };
        if elf.phentsize < 56 || elf.phnum > 64 {
            return Err(ElfError::WrongFormat);
        }
        // Validate every segment now, so a loader never sees a bad one: each
        // lies in user space (an empty one too, though no loader is handed
        // it), and no two share a page, so a page-granular loader never has to
        // merge two protections (which could make a page writable and executable).
        let mut loads = 0;
        let mut spans = [(0 as Word, 0 as Word); 64];
        for i in 0..elf.phnum {
            if let Some(segment) = elf.segment(i)? {
                if !user_range(segment.va, segment.memory_bytes.max(1)) {
                    return Err(ElfError::BadSegment);
                }
                if segment.memory_bytes == 0 {
                    continue;
                }
                let span = segment.page_span(PAGE_SIZE).ok_or(ElfError::BadSegment)?;
                if spans[..loads].iter().any(|&(first, last)| span.0 < last && first < span.1) {
                    return Err(ElfError::BadSegment);
                }
                spans[loads] = span;
                loads += 1;
            } else if elf.kind(i)? == 3 {
                return Err(ElfError::NotStatic); // PT_INTERP
            }
        }
        if loads == 0 || !user_range(elf.entry, 4) {
            return Err(ElfError::BadSegment);
        }
        Ok(elf)
    }
    fn kind(&self, index: usize) -> Result<Word, ElfError> {
        le(self.image, self.phoff + index * self.phentsize, 4).ok_or(ElfError::Truncated)
    }
    /// Segment `index` if it is a PT_LOAD, checked against the file.
    fn segment(&self, index: usize) -> Result<Option<Segment>, ElfError> {
        let base = self.phoff.checked_add(index * self.phentsize).ok_or(ElfError::Truncated)?;
        if self.kind(index)? != 1 {
            return Ok(None);
        }
        let get = |offset: usize| le(self.image, base + offset, 8).ok_or(ElfError::Truncated);
        let flags = le(self.image, base + 4, 4).ok_or(ElfError::Truncated)?;
        let segment = Segment {
            offset: get(8)?,
            va: get(16)?,
            file_bytes: get(32)?,
            memory_bytes: get(40)?,
            protection: match (flags & 2 != 0, flags & 1 != 0) {
                (true, true) => return Err(ElfError::WritableCode),
                (true, false) => Protection::ReadWrite,
                (false, true) => Protection::ReadExecute,
                (false, false) => Protection::ReadOnly,
            },
        };
        let end = segment.offset.checked_add(segment.file_bytes).ok_or(ElfError::BadSegment)?;
        if segment.file_bytes > segment.memory_bytes || end > self.image.len() as Word {
            return Err(ElfError::BadSegment);
        }
        Ok(Some(segment))
    }
    /// The program header table: (file offset, bytes of one entry, entries).
    pub fn program_headers(&self) -> (Word, Word, Word) {
        (self.phoff as Word, self.phentsize as Word, self.phnum as Word)
    }
    /// The PT_LOAD segments that occupy memory, in file order. All were
    /// validated by `parse`; empty ones are left out.
    pub fn segments(&self) -> impl Iterator<Item = Segment> + '_ {
        (0..self.phnum).filter_map(move |i| self.segment(i).ok().flatten()).filter(|s| s.memory_bytes != 0)
    }
    /// The bytes of the page at `page_va` (a multiple of the page size) that
    /// come from the file: `(offset in the page, bytes)`. The rest is zero.
    pub fn page_bytes(&self, segment: &Segment, page_va: Word) -> Option<(usize, &'a [u8])> {
        let start = page_va.max(segment.va);
        let end = (page_va + PAGE_SIZE).min(segment.va + segment.file_bytes);
        if start >= end {
            return None;
        }
        let offset = (segment.offset + (start - segment.va)) as usize;
        Some(((start - page_va) as usize, &self.image[offset..offset + (end - start) as usize]))
    }
}

/// Auxiliary vector types the start code of a static C library reads.
pub const AT_NULL: Word = 0;
pub const AT_PHDR: Word = 3;
pub const AT_PHENT: Word = 4;
pub const AT_PHNUM: Word = 5;
pub const AT_PAGESZ: Word = 6;
pub const AT_ENTRY: Word = 9;
pub const AT_RANDOM: Word = 25;

/// Write a process's initial stack into `page`, the memory that will sit just
/// below `top` (so `page[page.len()-1]` is the byte at `top - 1`): the
/// argument strings, then, aligned, argc, argv, an empty environment and the
/// auxiliary vector. Returns the stack pointer, or `None` when it does not fit.
pub fn build_stack(page: &mut [u8], top: Word, args: &[&[u8]], aux: &[(Word, Word)]) -> Option<Word> {
    let base = top.checked_sub(page.len() as Word)?;
    let mut cursor = page.len();
    const MAX_ARGS: usize = 16;
    if args.len() > MAX_ARGS {
        return None;
    }
    let mut pointers = [0 as Word; MAX_ARGS];
    for (i, arg) in args.iter().enumerate() {
        cursor = cursor.checked_sub(arg.len() + 1)?;
        page[cursor..cursor + arg.len()].copy_from_slice(arg);
        page[cursor + arg.len()] = 0;
        pointers[i] = base + cursor as Word;
    }
    // argc, argv..., 0, envp 0, aux pairs..., AT_NULL pair.
    let words = 1 + args.len() + 1 + 1 + 2 * (aux.len() + 1);
    cursor = cursor.checked_sub(words * 8)?;
    // `base` must itself be aligned (it is a page boundary in practice).
    if base & (STACK_ALIGN - 1) != 0 {
        return None;
    }
    cursor &= !(STACK_ALIGN as usize - 1);
    let sp = base + cursor as Word;
    let mut at = cursor;
    let mut put = |value: Word, page: &mut [u8]| {
        page[at..at + 8].copy_from_slice(&value.to_le_bytes());
        at += 8;
    };
    put(args.len() as Word, page);
    for pointer in &pointers[..args.len()] {
        put(*pointer, page);
    }
    put(0, page);
    put(0, page);
    for (kind, value) in aux {
        put(*kind, page);
        put(*value, page);
    }
    put(AT_NULL, page);
    put(0, page);
    Some(sp)
}
