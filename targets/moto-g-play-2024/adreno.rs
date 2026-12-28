//! The graphics chip (Adreno 610) as the loader starts it and as the GPU service starts it again:
//! its settings after a reset, and the packets that its command processor reads. The names are
//! those of Mesa's register lists (adreno.xml, adreno_pm4.xml).

/// Each count has an odd number of ones with this bit.
const fn odd(v: u32) -> u32 {
    (v.count_ones() ^ 1) & 1
}
/// What follows goes into `count` registers from this one on.
pub const fn pm4_pkt4(register: u32, count: u32) -> u32 {
    4 << 28 | odd(register) << 27 | (register & 0x3_ffff) << 8 | odd(count) << 7 | count & 0x7f
}
/// What follows are the `count` words of a command.
pub const fn pm4_pkt7(command: u32, count: u32) -> u32 {
    7 << 28 | odd(command) << 23 | (command & 0x7f) << 16 | odd(count) << 15 | count & 0x3fff
}
#[rustfmt::skip]
#[allow(dead_code)]
mod commands {
    pub const WAIT_MEM_WRITES: u32 = 0x12;         pub const SKIP_IB2_ENABLE_GLOBAL: u32 = 0x1d;
    pub const SKIP_IB2_ENABLE_LOCAL: u32 = 0x23;   pub const WAIT_FOR_IDLE: u32 = 0x26;
    pub const BLIT: u32 = 0x2c;                    pub const LOAD_STATE6_GEOM: u32 = 0x32;
    pub const LOAD_STATE6_FRAG: u32 = 0x34;        pub const DRAW_INDX_OFFSET: u32 = 0x38;
    pub const MEM_WRITE: u32 = 0x3d;               pub const INDIRECT_BUFFER: u32 = 0x3f;
    pub const SET_DRAW_STATE: u32 = 0x43;          pub const EVENT_WRITE: u32 = 0x46;
    pub const ME_INIT: u32 = 0x48;                 pub const SET_AMBLE: u32 = 0x55;
    pub const WHERE_AM_I: u32 = 0x62;              pub const SET_MODE: u32 = 0x63;
    pub const SET_VISIBILITY_OVERRIDE: u32 = 0x64; pub const SET_MARKER: u32 = 0x65;
    pub const SET_SECURE_MODE: u32 = 0x66;
}
#[allow(unused_imports)]
pub use commands::*;

/// Its microcode, the ring of commands, and where it says how far it read them.
pub const MICROCODE: u32 = 0xf101_0000;
pub const RING: u32 = 0xf102_0000;
pub const RING_WORDS: u32 = 8192;
pub const READ_TO: u32 = 0xf102_8000;

/// Once it is out of reset, in this order.
pub const SETTINGS: [(u32, u32); 47] = [
    // No memory that only the secure world may see (RBBM_SECVID_TSB_CNTL, _TRUSTED_BASE, _SIZE).
    (0xf803, 0), (0xf800, 0), (0xf801, 0), (0xf802, 0),
    // Addresses of 64 bits in each of its parts (*_ADDR_MODE_CNTL): CP, VSC, GRAS, RB, PC, HLSQ,
    // VFD, VPC, UCHE, SP, TPL1 and SECVID_TSB.
    (0x842, 1), (0xc01, 1), (0x8601, 1), (0x8e05, 1), (0x9e01, 1), (0xbe05, 1),
    (0xa601, 1), (0x9601, 1), (0xe00, 1), (0xae01, 1), (0xb601, 1), (0xf810, 1),
    // All of its clocks run all the time (RBBM_CLOCK_CNTL).
    (0xae, 0),
    // The way to memory (GBIF_QSB_SIDE0 to 3, RBBM_GBIF_CLIENT_QOS_CNTL).
    (0x3c03, 0x7_1620), (0x3c04, 0x7_1620), (0x3c05, 0x7_1620), (0x3c06, 0x7_1620), (0x11, 3),
    // Its cache, UCHE: WRITE_RANGE_MAX, WRITE_THRU_BASE and TRAP_BASE beyond all memory, and the
    // chip's own 132 KiB (GMEM_RANGE_MIN, _MAX), each of 64 bits; FILTER_CNTL, CACHE_WAYS, CLIENT_PF.
    (0xe05, 0xffff_ffc0), (0xe06, 0x1_ffff), (0xe07, 0xffff_f000), (0xe08, 0x1_ffff), (0xe09, 0xffff_f000), (0xe0a, 0x1_ffff),
    (0xe0b, 0x10_0000), (0xe0c, 0), (0xe0d, 0x12_0fff), (0xe0e, 0),
    (0xe18, 0x804), (0xe17, 4), (0xe19, 0x81),
    // Its command processor: CP_ROQ_THRESHOLDS_2 and _1, CP_MEM_POOL_SIZE and _DBG_ADDR,
    // PC_DBG_ECO_CNTL, CP_AHB_CNTL.
    (0x8c2, 0x80_0060), (0x8c1, 0x4020_1b16), (0x8c3, 48), (0x90e, 47), (0x9e00, 0x8_0000), (0x98d, 1),
    // How pictures are packed: UBWC 1.0, banks of 16 KiB (RB, TPL1 and SP_NC_MODE_CNTL).
    (0x8e08, 0xb), (0xb604, 0xb), (0xae02, 0xb),
    // It counts how busy it is (RBBM_PERFCTR_CNTL, _GPU_BUSY_MASK, CP_PERFCTR_CP_SEL_0).
    (0x500, 1), (0x50b, u32::MAX), (0x8d0, 0),
];
/// It notices when it hangs, and interrupts for nothing yet (RBBM_INTERFACE_HANG_INT_CTL,
/// RBBM_INT_0_MASK).
pub const QUIET: [(u32, u32); 2] = [(0x1f, 0x401f_ffff), (0x38, 0)];
/// Its command processor starts, with an empty ring (CP_SQE_INSTR_BASE, CP_RB_BASE, CP_RB_CNTL,
/// CP_RB_RPTR_ADDR, CP_RB_RPTR, CP_RB_WPTR, CP_SQE_CNTL).
pub const START: [(u32, u32); 10] =
    [(0x830, MICROCODE), (0x831, 0), (0x800, RING), (0x801, 0), (0x802, 0x800_020c), (0x804, READ_TO), (0x805, 0), (0x806, 0), (0x807, 0), (0x808, 1)];

/// The first commands: what it is, that nothing of it is secure, and how it draws without its own
/// memory. Each is done before the next.
pub const IDENTIFY: [u32; 9] = [pm4_pkt7(ME_INIT, 8), 0x2f, 3, 0x2000_0000, 0, 0, 0, 0, 0];
pub const OPEN: [u32; 2] = [pm4_pkt7(SET_SECURE_MODE, 1), 0];
pub const PREPARE: [u32; 18] = [
    pm4_pkt4(0xe12, 1), 0x1000_0000, // UCHE_UNKNOWN_0E12
    pm4_pkt4(0x8e01, 1), 1, // RB_RBP_CNTL
    pm4_pkt4(0x8e04, 1), 0x410_0000, // RB_DBG_ECO_CNTL
    pm4_pkt4(0x9804, 2), 0xf, 0, // PC_MODE_CNTL, PC_POWER_CNTL
    pm4_pkt4(0xa0f8, 1), 0, // VFD_POWER_CNTL
    pm4_pkt7(SET_MODE, 1), 0,
    pm4_pkt7(SET_MARKER, 1), 12, // what follows are blits
    pm4_pkt7(WAIT_FOR_IDLE, 0),
    pm4_pkt4(0x8e07, 1), 0x100_0001, // RB_CCU_CNTL
];
