//! Reading a program's ELF headers for the Open Runtime's loader
//! (system/procmgr/procmgr.rs), with no kernel calls so tests/elf_host.rs
//! runs it on the host. The file comes from an app, and the loader runs in the
//! process that holds every app's memory: every offset is checked, nothing
//! indexes past the file, nothing overflows.
//!
//! A program is whole in its one file, at a fixed address (ET_EXEC) or, as
//! every app is, at one the loader picks (a static PIE). One that needs a
//! dynamic loader (PT_INTERP) is refused: there is none.
use super::vma::{self, Va, Vma, PROT_EXEC, PROT_READ, PROT_WRITE};
use alloc::vec::Vec;

/// e_machine EM_AARCH64.
pub const EM_AARCH64: u32 = 183;

/// One PT_LOAD segment, in whole addresses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Seg {
    pub vaddr: Va,
    pub offset: Va,
    pub filesz: Va,
    pub memsz: Va,
    /// PF_X 1, PF_W 2, PF_R 4.
    pub flags: u32,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Plan {
    /// ET_DYN: loaded at a base the loader picks.
    pub pie: bool,
    pub entry: Va,
    pub phoff: Va,
    pub phentsize: u32,
    pub phnum: u32,
    /// PT_PHDR's address, if there is one.
    pub phdr: Option<Va>,
    /// PT_LOAD segments with memory.
    pub segs: Vec<Seg>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?])))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    let s = b.get(at..at.checked_add(8)?)?;
    let mut w = [0u8; 8];
    w.copy_from_slice(s);
    Some(u64::from_le_bytes(w))
}

/// The program headers of a 64-bit little-endian AArch64 executable: in-file
/// and non-overflowing segments, no segment both writable and executable, at
/// most 16, no PT_INTERP. A fixed-address (ET_EXEC) program must also lie
/// below USER_TOP; a PIE's segments are checked again where they are placed
/// (`regions`).
pub fn plan(image: &[u8]) -> Result<Plan, &'static str> {
    plan_head(image, image.len() as u64)
}

/// `plan` from the start of a file of `len` bytes: `image` must hold the ELF
/// header and the program headers; the segments are checked against `len`.
/// The process manager (system/procmgr) plans from the first window of a
/// program the Open Runtime streams to it.
pub fn plan_head(image: &[u8], len: u64) -> Result<Plan, &'static str> {
    if image.len() < 64 || &image[..4] != b"\x7fELF" || image[4] != 2 || image[5] != 1 {
        return Err("not a 64-bit little-endian ELF file");
    }
    let half = |at| u16_at(image, at).ok_or("bad ELF header");
    let long = |at| u64_at(image, at).ok_or("bad ELF header");
    if half(18)? != EM_AARCH64 {
        return Err("not an AArch64 executable");
    }
    let pie = match half(16)? {
        2 => false,
        3 => true,
        _ => return Err("not an executable"),
    };
    let (phoff, phentsize, phnum) = (long(32)?, half(54)?, half(56)?);
    let headers_end = usize::try_from(phoff).ok().and_then(|o| (phentsize as usize).checked_mul(phnum as usize)?.checked_add(o));
    if phentsize < 56 || headers_end.map_or(true, |e| e > image.len()) {
        return Err("bad program headers");
    }
    let mut p = Plan { pie, entry: long(24)?, phoff, phentsize, phnum, phdr: None, segs: Vec::new() };
    for i in 0..phnum as usize {
        let h = phoff as usize + i * phentsize as usize;
        let w32 = |at: usize| u32_at(image, h + at).ok_or("bad program headers");
        let w64 = |at: usize| u64_at(image, h + at).ok_or("bad program headers");
        let (ptype, flags, offset, vaddr, filesz, memsz) = (w32(0)?, w32(4)?, w64(8)?, w64(16)?, w64(32)?, w64(40)?);
        match ptype {
            1 if memsz != 0 => {
                let in_file = offset.checked_add(filesz).is_some_and(|e| e <= len);
                if !in_file || filesz > memsz {
                    return Err("bad segment");
                }
                let end = vaddr.checked_add(memsz).ok_or("segment too high")?;
                if !pie && end > vma::USER_TOP {
                    return Err("segment too high");
                }
                if flags & 3 == 3 {
                    return Err("a segment is writable and executable");
                }
                if p.segs.len() >= 16 {
                    return Err("too many segments");
                }
                p.segs.push(Seg { vaddr, offset, filesz, memsz, flags });
            }
            3 => return Err("it needs a dynamic loader, which VioletOS does not have"),
            6 => p.phdr = Some(vaddr),
            _ => {}
        }
    }
    if p.segs.is_empty() {
        return Err("no loadable segments");
    }
    Ok(p)
}

impl Plan {
    /// Where the program headers are once loaded at `base` (AT_PHDR):
    /// PT_PHDR, else the segment that holds them in the file.
    pub fn phdr_at(&self, base: Va) -> Va {
        if let Some(v) = self.phdr {
            return base.wrapping_add(v);
        }
        self.segs
            .iter()
            .find(|s| s.offset <= self.phoff && self.phoff - s.offset < s.filesz)
            .map_or(0, |s| base.wrapping_add(s.vaddr).wrapping_add(self.phoff - s.offset))
    }
}

// ---- where the segments go (the loader's rules, with no memory touched) ----

/// The regions of program `plan` at `base`, all below `limit`: each segment
/// with its own protection (text read-execute, constants read-only, data
/// read-write), rounded out to 4 KiB; two that are not code and share a page
/// there both have its protections. Code within 64 KiB of anything else is
/// refused (vma.rs `mixed`).
pub fn regions(plan: &Plan, base: Va, limit: Va) -> Result<Vec<Vma>, &'static str> {
    const MIXED: &str = "code shares a 64 KiB page with data";
    let mut vmas = Vec::new();
    for s in &plan.segs {
        let va = base.checked_add(s.vaddr).ok_or("bad segment address")?;
        let end = va.checked_add(s.memsz).filter(|&e| e <= limit).ok_or("segment too high")?;
        let mut prot = PROT_READ;
        if s.flags & 2 != 0 { prot |= PROT_WRITE; }
        if s.flags & 1 != 0 { prot |= PROT_EXEC; }
        let (start, stop) = (va & !0xfff, end.checked_add(0xfff).ok_or("segment too high")? & !0xfff);
        let shared: Vec<Vma> = vmas.iter().filter(|v: &&Vma| v.end > start && v.start < stop).copied().collect();
        // Never code with anything else: the merged page would run both.
        if shared.iter().any(|v| (v.prot ^ prot) & PROT_EXEC != 0) {
            return Err(MIXED);
        }
        vma::insert(&mut vmas, start, stop, prot);
        for v in shared {
            vma::insert(&mut vmas, v.start.max(start), v.end.min(stop), v.prot | prot);
        }
    }
    if vma::mixed(&vmas) { Err(MIXED) } else { Ok(vmas) }
}

/// A free range of `len` bytes (rounded up to 64 KiB) in the area MAP uses,
/// [`mmap_base`, `top`), highest first.
pub fn free_in(vmas: &[Vma], mmap_base: Va, top: Va, len: Va) -> Option<Va> {
    let page: Va = 1 << 16;
    let len = len.checked_add(page - 1)? & !(page - 1);
    let mut top = top;
    for v in vmas.iter().rev() {
        if v.start >= top {
            continue;
        }
        let floor = v.end.max(mmap_base).checked_add(page - 1)? & !(page - 1);
        if floor <= top && top - floor >= len {
            return Some(top - len);
        }
        top = top.min(v.start & !(page - 1));
        if top <= mmap_base {
            return None;
        }
    }
    (top >= mmap_base.checked_add(len)?).then(|| top - len)
}
