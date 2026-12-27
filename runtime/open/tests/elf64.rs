//! AArch64 ELF files for the host tests, made in memory as small as the
//! loader (runtime/open/elf.rs, system/procmgr/procmgr.rs) takes them.
//! Included by path: memprot_host.rs, paging_host.rs, elf_host.rs and
//! tests/integration/world.rs.

/// The ELF header's and one program header's size in the file.
pub const EHDR: usize = 64;
pub const PHDR: usize = 56;

pub const PT_LOAD: u32 = 1;
pub const PT_INTERP: u32 = 3;
pub const PT_PHDR: u32 = 6;

/// One program header: (type, PF_* flags, file offset, address, bytes in the file, bytes in memory).
pub type Phdr = (u32, u32, u64, u64, u64, u64);

/// The ELF header (`kind` 2: ET_EXEC, 3: ET_DYN), the program headers, then `tail`.
pub fn file(kind: u16, entry: u64, phdrs: &[Phdr], tail: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; EHDR];
    b[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    b[16..18].copy_from_slice(&kind.to_le_bytes());
    b[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    b[20..24].copy_from_slice(&1u32.to_le_bytes());
    b[24..32].copy_from_slice(&entry.to_le_bytes());
    b[32..40].copy_from_slice(&(EHDR as u64).to_le_bytes());
    b[52..54].copy_from_slice(&(EHDR as u16).to_le_bytes());
    b[54..56].copy_from_slice(&(PHDR as u16).to_le_bytes());
    b[56..58].copy_from_slice(&(phdrs.len() as u16).to_le_bytes());
    for &(kind, flags, offset, va, filesz, memsz) in phdrs {
        b.extend_from_slice(&kind.to_le_bytes());
        b.extend_from_slice(&flags.to_le_bytes());
        for v in [offset, va, va, filesz, memsz, 0x10000] {
            b.extend_from_slice(&v.to_le_bytes());
        }
    }
    b.extend_from_slice(tail);
    b
}

/// A program of these PT_LOAD segments: (address, bytes in the file, bytes in memory, PF_* flags).
pub fn elf(kind: u16, entry: u64, segments: &[(u64, Vec<u8>, u64, u32)]) -> Vec<u8> {
    let first = EHDR + PHDR * segments.len();
    let mut tail = Vec::new();
    let mut phdrs: Vec<Phdr> = Vec::new();
    for (va, bytes, memsz, flags) in segments {
        phdrs.push((PT_LOAD, *flags, (first + tail.len()) as u64, *va, bytes.len() as u64, *memsz));
        tail.extend_from_slice(bytes);
    }
    file(kind, entry, &phdrs, &tail)
}
