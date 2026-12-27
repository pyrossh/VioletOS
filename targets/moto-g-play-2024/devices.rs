//! Every page of registers and of shared memory this phone has, and the one process that has it.
//! In ascending order of physical address, as an untyped of device memory is given out: what is
//! skipped is lost.
//!
//! The process has no address space yet when a row is made (`make`): it waits in the supervisor,
//! or unmapped, until `give`.
use super::shared::View;
use super::*;
use crate::layout::{bt_page, net_page, SENTINEL_ROOT_KEY};
use crate::memory::{check, stop, Window};
use crate::sel4::{self, first, Cap, ALL_RIGHTS, CACHEABLE, EXECUTE_NEVER, READ};
use crate::Supervisor;

/// `bytes` from `pa`, one after the other at `va` in process `id`.
pub struct Row {
    pub id: usize,
    pub pa: u64,
    va: u64,
    bytes: u64,
    /// Made in windows of up to 2^most bytes, as large as their addresses allow.
    most: u32,
    rights: u32,
    attributes: u32,
    wait: Wait,
    /// One more that has it.
    also: Also,
    /// This image has it.
    there: bool,
}
#[derive(Clone, Copy, PartialEq)]
enum Wait {
    /// At this address: the supervisor's own stay there.
    At(u64),
    /// In a free page.
    Page,
    Unmapped,
}
enum Also {
    Nobody,
    /// A process: its address, its rights.
    Process(usize, u64, u32),
    /// The supervisor, while the view is open.
    Here(&'static View, u64, u32),
}
const WAITING: u64 = 0x0c00_0000;
const WAITING_BLOCK: u64 = 0x0c0f_0000;
const WAITING_SECTION: u64 = 0x0c20_0000;

const fn page(id: usize, pa: u64, va: u64) -> Row {
    let wait = if id == 0 { Wait::At(va) } else { Wait::Page };
    Row { id, pa, va, bytes: PAGE, most: 12, rights: ALL_RIGHTS, attributes: 0, wait, also: Also::Nobody, there: true }
}
/// Radio's and the audio DSP's, whose code knows them by their physical addresses.
const fn radio(pa: u64, bytes: u64) -> Row {
    Row { bytes, most: 21, wait: Wait::At(pa), there: cfg!(fogona_wlan), ..page(RADIO, pa, pa) }
}
/// Memory, cached where nothing but the processor uses it.
const fn memory(id: usize, pa: u64, va: u64) -> Row {
    Row { attributes: CACHEABLE, ..page(id, pa, va) }
}
/// Adreno 610 (its core, the GMU's wrapper and the first context bank of its SMMU).
const fn gpu(pa: u64) -> Row {
    Row { wait: Wait::Unmapped, there: cfg!(fogona_gpu), ..page(GPU, pa, GPU_REGISTERS + (pa - 0x0590_0000)) }
}
/// Of the open apps' sockets, which Radio serves.
const fn net(pa: u64) -> Row {
    let at = pa - NET;
    let also = if cfg!(fogona_wlan) { Also::Process(RADIO, 0x0b00_0000 + at, ALL_RIGHTS) } else { Also::Nobody };
    Row { also, ..memory(OPEN_RT, pa, NET_PAGES + at) }
}
impl Row {
    const fn pages(self, count: u64) -> Row {
        Row { bytes: count * PAGE, ..self }
    }
    /// 64 KiB each.
    const fn blocks(self, count: u64) -> Row {
        Row { bytes: count << 16, most: 16, wait: if self.id == 0 { self.wait } else { Wait::Unmapped }, ..self }
    }
    /// 2 MiB each.
    const fn sections(self, count: u64) -> Row {
        Row { bytes: count << 21, most: 21, wait: Wait::Unmapped, ..self }
    }
    const fn read_only(self) -> Row {
        Row { rights: READ, ..self }
    }
    /// A device works in it.
    const fn uncached(self) -> Row {
        Row { attributes: 0, ..self }
    }
    const fn cached(self) -> Row {
        Row { attributes: CACHEABLE, ..self }
    }
    const fn also(self, id: usize, va: u64, rights: u32) -> Row {
        Row { also: Also::Process(id, va, rights), ..self }
    }
    const fn here(self, view: &'static View, va: u64, rights: u32) -> Row {
        Row { also: Also::Here(view, va, rights), ..self }
    }
    const fn only(self, there: bool) -> Row {
        Row { there: self.there && there, ..self }
    }
    /// How large the window from `at` on is.
    const fn bits(&self, at: u64) -> u32 {
        let (left, aligned) = ((self.bytes - at).ilog2(), (self.pa + at).trailing_zeros());
        let bits = if left < aligned { left } else { aligned };
        if bits < self.most { bits } else { self.most }
    }
}
/// The windows these rows are made in.
const fn count(rows: &[Row]) -> usize {
    let (mut i, mut windows) = (0, 0);
    while i < rows.len() {
        let mut at = 0;
        while rows[i].there && at < rows[i].bytes {
            at += 1 << rows[i].bits(at);
            windows += 1;
        }
        i += 1;
    }
    windows
}

// Rows after which something is done at once (supervisor.rs `made`).
pub const SENSORS: u64 = 0x0441_1000;
pub const DSI: u64 = 0x05e9_4000;
pub const WATCHDOG: u64 = 0x0f01_7000;
pub const HANDOFF: u64 = 0xc680_2000;
pub const NET: u64 = 0xc400_0000;
// Pages looked up by their address.
pub const MDSS_CB3: u64 = 0x0c64_3000;

/// The CPU's clocks and Qualcomm's shared memory (without Radio only its last page, which holds
/// the partition table), and the first 64 KiB of the glass, for the marks of glass.rs.
pub static FIRST: [Row; 5] = [
    page(0, 0x0f52_1000, OSM_LITTLE),
    page(0, 0x0f52_3000, OSM_BIG),
    radio(0x4600_0000, 0x20_0000),
    Row { wait: Wait::At(0x461f_f000), there: !cfg!(fogona_wlan), ..page(RADIO, 0x461f_f000, 0x0900_0000).read_only() },
    page(0, FRAMEBUFFER, SCREEN_VA).blocks(1),
];

/// Registers.
pub static REGISTERS: &[Row] = &[
    // The lock between the processors. (Its own address is the supervisor's memory here.)
    Row { wait: Wait::Page, ..radio(0x0034_3000, PAGE) },
    // Pins of the TLMM, a page each. SE1's (GPIO 4 and 5: the charger's I2C) and SE2's (6 and 7:
    // the fuel gauge and the speakers' amplifiers).
    page(POWER, 0x0050_4000, 0x0901_7000).pages(2),
    page(POWER, 0x0050_6000, 0x0901_0000).pages(2),
    page(CAMERA, 0x0054_1000, 0x0900_0000), // 65: camera_ldo_50m_dvdd
    page(CAMERA, 0x0054_4000, 0x0901_b000), // 68: camera_ldo_8m_avdd (front)
    page(TOUCH, 0x0055_0000, 0x0900_3000).here(&TOUCH_PIN, TOUCH_PIN_VA, ALL_RIGHTS), // 80: touch interrupt
    page(FINGERPRINT, 0x0055_3000, 0x0900_0000).only(FINGER), // 83: interrupt
    page(FINGERPRINT, 0x0096_8000, 0x0900_1000).only(FINGER), // 104: reset
    page(FINGERPRINT, 0x0096_c000, 0x0900_2000).only(FINGER), // 108: its supply
    page(CAMERA, 0x00d1_2000, 0x0900_1000), // 18: CAM_RESET0
    page(CAMERA, 0x00d1_3000, 0x0901_c000), // 19: CAM_RESET1 (front)
    page(CAMERA, 0x00d1_4000, 0x0900_2000), // 20: CAMIF_MCLK0
    page(CAMERA, 0x00d1_5000, 0x0901_d000), // 21: CAMIF_MCLK1 (front)
    page(CAMERA, 0x00d1_6000, 0x0900_3000), // 22: CCI_I2C_DATA0
    page(CAMERA, 0x00d1_7000, 0x0900_4000), // 23: CCI_I2C_CLK0
    page(CAMERA, 0x00d1_9000, 0x0900_5000), // 25: camera_ldo_iovdd
    page(CAMERA, 0x00d1_a000, 0x0900_e000), // 26: camera_ldo_50m_afvdd
    page(CAMERA, 0x00d1_d000, 0x0901_e000), // 29: CCI_I2C_DATA1 (front)
    page(CAMERA, 0x00d1_e000, 0x0901_f000), // 30: CCI_I2C_CLK1 (front)
    page(CAMERA, 0x00d2_4000, 0x0900_6000), // 36: camera_ldo_50m_avdd
    page(CAMERA, 0x0140_9000, 0x0900_7000), // GCC: GPLL9
    page(CAMERA, 0x0141_7000, 0x0900_d000), // GCC_CAMERA_AHB_CLK (0x17008)
    // GCC: USB. Then the resets of its PHY, and the PHY's bus clock.
    page(0, 0x0141_a000, USB_GCC),
    page(0, 0x0141_c000, PHY_RESET),
    page(0, 0x0141_d000, PHY_BUS),
    // The SPMI v5 observer, EE0: the PMIC's power-on block (SID 0, peripheral 8) is APID 0x8e.
    page(POWER, 0x0141_f000, 0x0901_2000),
    page(CAMERA, 0x0145_1000, 0x0900_8000), // GCC: MCLK0 and MCLK1
    page(CAMERA, 0x0145_2000, 0x0900_9000), // GCC: TFE0, CSID0, CPHY0..2
    page(CAMERA, 0x0145_6000, 0x0900_a000), // GCC: CCI0
    page(CAMERA, 0x0145_8000, 0x0900_b000), // GCC: the camera's power domain, AHB, AXI
    page(CAMERA, 0x0145_9000, 0x0900_c000), // GCC: CSI0..2PHYTIMER
    page(POWER, 0x0147_9000, 0x0901_3000),
    page(0, 0x0149_f000, PHY_REFERENCE),
    page(0, 0x0161_3000, USB_PHY),
    // The SPMI arbiter's "core" (stock device tree 0x1c40000 + 0x1100): its version, its APID
    // count and the table from APID to PPID at +0x900. Power looks for the PM6125's GPIO9 in it
    // before the motor's first write (services/power/motor.rs).
    page(POWER, 0x01c4_0000, 0x0901_c000).read_only(),
    // GPIO9 (PPID 0x0c8) is APID 0x2f (the stock bootloader's table; Power checks the live one):
    // its write channel, 0x01e00000 + 0x10000 * 0x2f, for the vibrator's supply.
    page(POWER, 0x020f_0000, 0x0901_b000),
    page(POWER, 0x026e_0000, 0x0900_1000), // the power-on block's write channel
    // GPIO1 (PPID 0x0c0) is APID 0x95: the front camera's DVDD (camera_ldo_8m_dvdd). Power
    // switches it for Camera (protocol.rs CAMERA_DVDD) once the live table gives GPIO1 that APID
    // alone (services/power/motor.rs DVDD_PIN).
    page(POWER, 0x0275_0000, 0x0901_e000),
    // The observer's APIDs 0x20 to 0x3f (0x03e00000 + 0x80 n): GPIO9's reads are at +0x780. It
    // only reads the PMIC, but a read is begun by writing its command register.
    page(POWER, 0x03e0_1000, 0x0901_d000),
    page(POWER, 0x03e0_4000, 0x0900_0000),
    page(POWER, 0x0440_b000, 0x0901_6000), // PS_HOLD
    // The heat sensors (TSENS v2.4).
    page(0, 0x0441_0000, SENSORS_VA - PAGE).read_only(),
    page(0, SENSORS, SENSORS_VA).read_only(),
    radio(0x045f_0000, 0x7000), // the RPM's messages
    page(STORAGE, 0x0480_4000, 0x0a00_4000), // UFSHCI
    page(TOUCH, 0x04a8_0000, 0x0900_8000).pages(4), // SPI0
    page(POWER, 0x04a8_4000, 0x0901_9000), // GENI SE1: the charger's I2C
    page(POWER, 0x04a8_8000, 0x0901_4000), // GENI SE2: the fuel gauge, the amplifiers
    // The USB controller: as a host, as a device, and Qualcomm's wrapper.
    page(0, 0x04e0_0000, DWC3_HOST).pages(12).only(cfg!(fogona_usb_host)),
    page(0, 0x04e0_c000, DWC3).pages(2),
    page(0, 0x04ef_8000, QSCRATCH),
    radio(0x0580_4000, 0x2_8000), // the IPA's GSI
    radio(0x0584_0000, 0x9000),   // the IPA
    gpu(0x0590_0000).blocks(4),
    gpu(0x0597_e000),
    gpu(0x0598_e000),
    // Its clocks, for the GPU service's governor only. Supplies are not in them.
    gpu(0x0599_0000).only(cfg!(fogona_gpu_governor)),
    gpu(0x0599_1000).only(cfg!(fogona_gpu_governor)),
    gpu(0x059a_8000),
    page(CAMERA, 0x05c1_b000, 0x0901_0000), // CCI0
    page(CAMERA, 0x05c5_2000, 0x0901_2000).pages(2), // CSIPHY0
    page(CAMERA, 0x05c5_6000, 0x0902_0000).pages(2), // CSIPHY2 (front)
    // TFE_CSID0, TFE0 with RDI0, its bus writers (0x2300: RDI0) and two more pages of it.
    page(CAMERA, 0x05c6_e000, 0x0901_4000).pages(5),
    page(CAMERA, 0x05cb_3000, 0x0901_9000), // PPI0, the bridge from CSIPHY0 to TFE_CSID0
    // The display engine, Display's and the supervisor's (display_engine.rs).
    page(0, 0x05e0_0000, 0x0c0d_0000),
    page(0, 0x05e0_1000, MDSS_TOP),
    page(0, 0x05e0_2000, MDSS_CTL0),
    page(0, 0x05e0_5000, MDSS_VIG0),
    page(0, 0x05e2_5000, 0x0c0d_4000),
    page(0, 0x05e4_5000, 0x0c0d_5000),
    page(0, 0x05e6_b000, 0x0c0d_6000),
    page(0, DSI, 0x0c0d_7000),
    // The audio DSP's and the microphones' and amplifiers' controllers.
    radio(0x0a60_0000, PAGE).only(AUDIO_DSP),
    radio(0x0a62_0000, PAGE).only(AUDIO_DSP),
    radio(0x0a74_0000, 2 * PAGE).only(AUDIO_DSP),
    radio(0x0a7c_1000, PAGE).read_only().only(AUDIO_DSP),
    radio(0x0a7c_5000, PAGE).read_only().only(AUDIO_DSP),
    page(0, 0x0c12_5000, IMEM),
    // The display engine's context bank of the apps' SMMU: what it may read.
    page(0, MDSS_CB3, MDSS_SMMU_VA).read_only(),
    radio(0x0ca4_0000, 0xd000), // the Wi-Fi chip's copy engines
    page(0, WATCHDOG, WATCHDOG_VA),
    radio(0x0f11_1000, PAGE), // the other processors' doorbell
];

/// Memory that services share with each other or with a device, in DRAM the kernel does not manage.
/// The loader zeroes the sockets' (runtime/open/net.rs, fogona_wide_sockets: receive rings of 256
/// KiB); between them are the two Bluetooth pages, and one of Radio's own.
pub static MEMORY: &[Row] = &[
    net(NET).blocks(4),
    net(0xc404_0000).pages(2),
    net(0xc404_3000).pages(13),
    net(0xc405_0000).blocks(27),
    net(0xc420_0000).sections(4),
    net(0xc4a0_0000).blocks(4),
    net(0xc4a4_0000).pages(3),
    memory(0, 0xc500_5000, 0x0a00_3000),
    // What the cable's finger does, for Touch.
    memory(TOUCH, 0xc500_6000, 0x0900_6000).here(&TOUCH_PAGE, 0x0e01_1000, ALL_RIGHTS),
    // The UFS controller's descriptors, and one block of 4 KiB.
    memory(STORAGE, 0xc500_8000, 0x0a00_8000).pages(2).uncached(),
    memory(TOUCH, 0xc501_0000, 0x0900_5000),
    // The device root key blob: Storage's, and the Sentinel's, which derives its sealing key from
    // it (system/sentinel/seal.rs `master`). Never the Open Runtime's.
    memory(STORAGE, 0xc501_3000, 0x0b00_4000).read_only().also(SENTINEL, SENTINEL_ROOT_KEY, READ),
    // The UFS controller's longer runs: cached, for ufs.rs cleans them around each transfer.
    memory(STORAGE, 0xc510_0000, 0x0a01_0000).blocks(1),
    memory(STORAGE, 0xc520_0000, 0x0b00_0000),
    memory(0, 0xc520_3000, 0x0b00_3000),
    Row { also: if AUDIO_DSP { Also::Process(RADIO, 0x0c00_0000, ALL_RIGHTS) } else { Also::Nobody }, ..memory(AUDIO, 0xc520_4000, 0x0900_0000) },
    memory(AUDIO, 0xc520_5000, 0x0900_1000).pages(10),
    memory(AUDIO, 0xc521_0000, 0x0901_0000).blocks(1).uncached().only(AUDIO_DSP),
    // What the open apps write to stdout and stderr.
    memory(OPEN_RT, 0xc522_0000, 0x0900_0000).here(&OPEN_LOG, 0x0e01_0000, READ),
    memory(AUDIO, 0xc522_1000, 0x0903_0000).uncached().read_only().only(AUDIO_DSP),
];

/// The memory of the modem's and the audio DSP's software, after the catalogs.
pub static MODEM: [Row; 7] = [
    radio(0xc5c0_1000, 0x20_0000), // its file service's
    radio(0xc660_0000, 0x20_0000), // Radio's rings and buffers
    radio(HANDOFF, PAGE),          // what the loader and Radio say (wlan/handoff.rs)
    radio(0xc694_0000, 0x4_0000).only(AUDIO_DSP),
    radio(0xc698_0000, 0x8_0000), // the IPA's
    radio(0xc6a0_0000, 2 * 0x28_0000 + 0x2_0000), // the modem's file systems
    radio(0xc6f2_0000, 0xe_0000).read_only(),     // the files it asks for first
];
/// The firmware the loader has staged. No device reads it.
pub static FIRMWARE: [Row; 1] = [radio(0xc700_0000, 0x80_0000).read_only().cached()];

/// What was made of the rows, in their order.
#[derive(Clone, Copy)]
struct Piece {
    row: &'static Row,
    /// From the row's start.
    at: u64,
    window: Window,
}
const MOST: usize = 240;
const _: () = assert!(count(&FIRST) + count(REGISTERS) + count(MEMORY) + count(&MODEM) + count(&FIRMWARE) <= MOST);
pub struct Pieces {
    list: [Option<Piece>; MOST],
    count: usize,
    waiting: u64,
}
impl Pieces {
    pub const NONE: Pieces = Pieces { list: [None; MOST], count: 0, waiting: 0 };
    /// The frames that begin at this address.
    pub fn window(&self, pa: u64) -> Window {
        match self.list.iter().flatten().find(|piece| piece.row.pa + piece.at == pa) {
            Some(piece) => piece.window,
            None => stop(),
        }
    }
    pub fn frame(&self, pa: u64) -> Cap {
        self.window(pa).first
    }
}
fn unmap(window: Window) {
    for k in 0..window.count {
        check(unsafe { sel4::page_unmap(window.first + k) });
    }
}

pub fn make(s: &mut Supervisor, rows: &'static [Row]) {
    for row in rows.iter().filter(|row| row.there) {
        let mut at = 0;
        while at < row.bytes {
            let bits = row.bits(at);
            let (va, rights) = match row.wait {
                Wait::At(va) => (va + at, row.rights),
                Wait::Page => {
                    s.board.pieces.waiting += PAGE;
                    (WAITING + s.board.pieces.waiting - PAGE, ALL_RIGHTS)
                }
                Wait::Unmapped => (if bits == 21 { WAITING_SECTION } else { WAITING_BLOCK }, ALL_RIGHTS),
            };
            let window = s.device_rights(0, row.pa + at, va, bits, rights);
            made(s, row.pa + at, va);
            if row.wait == Wait::Unmapped {
                unmap(window);
            }
            let pieces = &mut s.board.pieces;
            if pieces.count == pieces.list.len() {
                stop();
            }
            pieces.list[pieces.count] = Some(Piece { row, at, window });
            pieces.count += 1;
            at += 1 << bits;
        }
    }
}
/// Give those that are meant to their processes, if they run.
pub fn give(s: &mut Supervisor, meant: impl Fn(&Row) -> bool) {
    for i in 0..s.board.pieces.count {
        let Some(Piece { row, at, window }) = s.board.pieces.list[i] else { continue };
        let id = match row.id {
            OPEN_RT if net_page(row.va) => s.net_process(),
            OPEN_RT if bt_page(row.va) => BT,
            id => id,
        };
        let Some(space) = s.space(id).filter(|_| meant(row)) else { continue };
        let attributes = row.attributes | EXECUTE_NEVER;
        if row.wait != Wait::Unmapped {
            unmap(window);
        }
        for k in 0..window.count {
            s.memory.map(window.first + k, space, row.va + at + (k << window.bits), row.rights, attributes);
        }
        let (space, va, rights) = match row.also {
            Also::Nobody => continue,
            Also::Process(id, va, rights) => match s.space(id) {
                Some(space) => (space, va, rights),
                None => continue,
            },
            Also::Here(_, va, rights) => (first::VSPACE, va, rights),
        };
        for k in 0..window.count {
            let copy = s.memory.copy(window.first + k, rights);
            s.memory.map(copy, space, va + at + (k << window.bits), rights, attributes);
        }
        if let Also::Here(view, va, _) = row.also {
            view.open(va);
        }
    }
}
