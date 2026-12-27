//! What the Moto G Pure's loader learns from the device tree LK hands it: whether this is the
//! phone it was built for, with the memory it needs free, and what the services are told of the
//! unit. Host tests: tests/integration/scenarios/handoff.rs.

use super::device_tree::{self, be32, number, Node, Tree};
use super::memory::{Range, CAMERA, FRAMEBUFFER, KERNEL, OPEN, POOL, START, STORAGE};

/// The panels an XT2163DL comes with (720x1600; the factory kernel has a driver for each). LK
/// lights any of them into the same framebuffer. Touch loads its firmware by the number.
const PANELS: [&[u8]; 5] = [
    b"mipi_mot_vid_djn_nt36525b_a_hdp_652\0", b"mipi_mot_vid_djn_nt36525b_hdp_652\0", b"mipi_mot_vid_tm_nt36672a_hdp_652\0",
    b"mipi_mot_vid_tm_hx83112a_hdp_652\0", b"mipi_mot_vid_txd_ili7806s_hdp_652\0",
];

/// What the bootloader reserves on this unit, for USB Diagnostics (`moto-debug reservations`):
/// "RSV1", how many there are, then of the first 42 each: where, how much, and the first four
/// letters of its name.
pub struct Reserved([u32; Reserved::WORDS]);
impl Reserved {
    const MOST: usize = 42;
    pub const WORDS: usize = 2 + 3 * Self::MOST;
    fn note(&mut self, range: Range, name: &[u8]) {
        let at = 2 + 3 * self.0[1] as usize;
        if let Some(record) = self.0.get_mut(at..).and_then(|r| r.first_chunk_mut()) {
            let mut tag = [0; 4];
            tag.iter_mut().zip(name).for_each(|(t, n)| *t = *n);
            let word = |v: u64| v.min(u32::MAX as u64) as u32;
            *record = [word(range.0), word(range.1), u32::from_le_bytes(tag)];
        }
        self.0[1] += 1;
    }
    pub fn words(&self) -> &[u32] {
        &self.0
    }
}

/// A phone the loader may go on with.
pub struct Phone<'a> {
    tree: Tree<'a>,
    chosen: Node<'a>,
    /// Which of `PANELS`.
    pub panel: u32,
    /// The ramdisk, which is the open apps' file system image.
    pub apps: (u32, u32),
    pub reserved: Reserved,
    /// The first reservation in the open apps' memory, if one is.
    pub in_open: Option<Range>,
    pub camera_free: bool,
    pub storage_free: bool,
    /// The pieces of the pool no reservation touches, a bit each.
    pub pool_free: u32,
}

/// Look at the handoff: `d` is the tree, whole. Or which check refused it, for the boot history.
pub fn check(d: &[u8]) -> Result<Phone<'_>, u8> {
    let tree = Tree::read(d).ok_or(2)?;
    let chosen = tree.top(b"chosen").ok_or(3)?;
    let video = chosen.property(b"atag,videolfb").filter(|v| v.len() >= 20).ok_or(3)?;
    let word = |i: usize| u32::from_le_bytes([video[i], video[i + 1], video[i + 2], video[i + 3]]) as u64;
    if (word(0), word(4), word(8), word(16)) != (FRAMEBUFFER.0, 0, 1, FRAMEBUFFER.1) {
        return Err(3);
    }
    let panel = PANELS.iter().position(|name| video[20..].starts_with(name)).ok_or(4)? as u32;
    // LK may write either end as one cell or as two.
    let place = |name| chosen.property(name).filter(|v| matches!(v.len(), 4 | 8)).and_then(|v| number(v, 0, v.len() as u32 / 4)).unwrap_or(0);
    let first = place(b"linux,initrd-start");
    if first < START.end() || first > u32::MAX as u64 {
        return Err(5);
    }
    let apps = (first as u32, place(b"linux,initrd-end") as u32);
    let reserved = tree.top(b"reserved-memory").ok_or(6)?;
    let cells = |name, missing| reserved.property(name).map_or(missing, |v| if v.len() == 4 { be32(v, 0) } else { None });
    if (cells(b"#address-cells", Some(2)), cells(b"#size-cells", Some(1))) != (Some(2), Some(2)) {
        return Err(6);
    }
    let memory = tree.top(b"memory").and_then(|n| n.property(b"reg")).filter(|v| v.len() == 16).ok_or(7)?;
    if (number(memory, 0, 2), number(memory, 8, 2)) != (Some(START.0), Some(0xc000_0000)) {
        return Err(7);
    }

    let mut phone = Phone {
        tree, chosen, panel, apps, reserved: Reserved([0; Reserved::WORDS]), in_open: None, camera_free: true, storage_free: true,
        pool_free: (1 << POOL.len()) - 1,
    };
    phone.reserved.0[0] = u32::from_le_bytes(*b"RSV1");
    let mut picture = false;
    for node in reserved.children() {
        // One without an address is Linux's to place.
        let Some(reg) = node.property(b"reg") else { continue };
        if reg.is_empty() || reg.len() % 16 != 0 {
            return Err(8);
        }
        for at in (0..reg.len()).step_by(16) {
            let range = Range(number(reg, at, 2).ok_or(8)?, number(reg, at + 8, 2).ok_or(8)?);
            phone.reserve(range, node.name).ok_or(9)?;
            picture |= range == FRAMEBUFFER && node.name == b"mblock-16-framebuffer";
        }
    }
    for (start, bytes) in device_tree::reservations(d).ok_or(10)? {
        phone.reserve(Range(start, bytes), b"rsv").ok_or(10)?;
    }
    if picture { Ok(phone) } else { Err(11) }
}

impl Phone<'_> {
    /// Take in a reservation. None if it is where the loader or the kernel must be.
    fn reserve(&mut self, range: Range, name: &[u8]) -> Option<()> {
        self.reserved.note(range, name);
        range.0.checked_add(range.1)?;
        if range.meets(START) || range.meets(KERNEL) {
            return None;
        }
        if range.meets(OPEN) {
            self.in_open.get_or_insert(range);
        }
        self.camera_free &= !range.meets(CAMERA);
        self.storage_free &= !range.meets(STORAGE);
        for (i, &(start, bits)) in POOL.iter().enumerate() {
            if range.meets(Range(start, 1 << bits)) {
                self.pool_free &= !(1 << i);
            }
        }
        Some(())
    }

    /// The words of a command line: Motorola's, then the kernel's.
    fn words(&self, line: usize) -> impl Iterator<Item = &[u8]> {
        let line = self.chosen.property([b"mmi,bootconfig", &b"bootargs"[..]][line]).unwrap_or(b"");
        line.split(|&b| b == b' ' || b == b'\n').map(device_tree::text)
    }
    fn says(&self, line: usize, word: &[u8]) -> bool {
        self.words(line).any(|w| w == word)
    }
    /// This unit's serial number (the label shows it, so it is no secret) as its FNV-1a, for a
    /// Wi-Fi address that is the same at every boot: the chip reports none, and with a new random
    /// one each time the router ran out of leases (wlan_axi.rs `RADIO_STATION_ADDRESS`). "SN" and 1
    /// if it is known, then the number, low word first.
    pub fn serial(&self) -> [u32; 3] {
        let of = |line| self.words(line).filter_map(|w| w.strip_prefix(b"androidboot.serialno=")).find(|s| s.len() >= 4);
        match of(0).or_else(|| of(1)) {
            Some(serial) => {
                let h = serial.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
                [0x534e_0001, h as u32, (h >> 32) as u32]
            }
            None => [0x534e_0000, 0, 0],
        }
    }
    /// The Wi-Fi rules of the country it was sold in: 1 for the North American model, 2 for the
    /// Canadian one, 0 if that is not clear.
    pub fn radio(&self) -> u32 {
        (0..2).filter(|&line| self.says(line, b"androidboot.device=ellis"))
            .find_map(|line| match (self.says(line, b"androidboot.radio=CA"), self.says(line, b"androidboot.radio=NCA")) {
                (true, false) => Some(2),
                (false, true) => Some(1),
                _ => None,
            })
            .unwrap_or(0)
    }
    /// The slot LK started: "SL" and 1 for A or 2 for B; 0 when nothing says, or two disagree.
    /// Storage marks it successful once the system is healthy (slot.rs).
    pub fn slot(&self) -> u32 {
        let mut seen = 0;
        for line in 0..2 {
            let here = match (self.says(line, b"androidboot.slot_suffix=_a"), self.says(line, b"androidboot.slot_suffix=_b")) {
                (true, true) => return 0,
                (true, false) => 1,
                (false, true) => 2,
                _ => continue,
            };
            if seen != 0 && seen != here {
                return 0;
            }
            seen = here;
        }
        if seen == 0 { 0 } else { 0x534c_0000 | seen }
    }
    /// The chip's speed bin, for Power (cpufreq.rs `cpu_level`): LK passes the eFuse words it read,
    /// its own way round, and the vendor kernel takes data words 30 (the segment) and 132 ("ly").
    /// "DEV" and 1 if they are there, how many there are, then the property's words `DEVINFO`.
    pub fn devinfo(&self) -> [u32; 16] {
        let mut out = [0; 16];
        out[0] = 0x4445_5600;
        if let Some(p) = self.chosen.property(b"atag,devinfo").filter(|p| p.len() >= 4 * 138) {
            (out[0], out[1]) = (0x4445_5601, p.len() as u32 / 4);
            for (out, word) in out[2..].iter_mut().zip(DEVINFO) {
                *out = u32::from_le_bytes([p[4 * word], p[4 * word + 1], p[4 * word + 2], p[4 * word + 3]]);
            }
        }
        out
    }
    /// The DRAM LK set up, for the SPM firmware Power chooses (suspend.rs): "SPM" and 1 if the
    /// "mediatek,emi" node says, then the type (1 LPDDR3, 2 LPDDR4, 3 LPDDR4X), channels and ranks.
    pub fn dram(&self) -> [u32; 4] {
        let is = |c: &[u8]| c.split(|&b| b == 0).any(|name| name == b"mediatek,emi");
        let emi = self.tree.nodes().map(|n| n.1).find(|n| n.property(b"compatible").is_some_and(is));
        let value = |name: &[u8]| be32(emi.as_ref()?.property(name)?, 0);
        let kind = value(b"emi_info,dram_type");
        [0x5350_4d00 | kind.is_some() as u32, kind.unwrap_or(0), value(b"emi_info,ch_num").unwrap_or(0), value(b"emi_info,rk_num").unwrap_or(0)]
    }
    /// The I2C devices the tree lists (LK's overlay is not in the factory image), for Power's
    /// `power hw 12-16`: "I2C" and how many, how many nodes there were, then of up to 15 each: the
    /// bus, the device's address, and eight letters of what it is. One pass over the tree: to look
    /// up each node's parent takes longer than the watchdog lets it.
    pub fn i2c(&self) -> [u32; 64] {
        let mut out = [0; 64];
        let (mut buses, mut n) = ([0; 16], 0);
        for (depth, node) in self.tree.nodes().take(20_000) {
            out[1] += 1;
            if depth >= buses.len() {
                continue;
            }
            let (kind, reg) = (node.property(b"compatible"), node.property(b"reg"));
            let bus = kind.is_some_and(|c| c.windows(3).any(|w| w == b"i2c"));
            buses[depth] = if bus { reg.and_then(|r| be32(r, 4)).unwrap_or(0) } else { 0 };
            if let (Some(kind), Some(reg), 1.., ..15) = (kind, reg, buses[depth - 1], n) {
                let mut name = [0; 8];
                name.iter_mut().zip(device_tree::text(kind)).for_each(|(to, from)| *to = *from);
                let letters = |i: usize| u32::from_le_bytes([name[i], name[i + 1], name[i + 2], name[i + 3]]);
                out[4 + 4 * n..][..4].copy_from_slice(&[buses[depth - 1], be32(reg, 0).unwrap_or(0), letters(0), letters(4)]);
                n += 1;
            }
        }
        out[0] = 0x4932_4300 | n as u32;
        out
    }
}
/// The data's first word is the property's word 1 or 2: the ones around both are kept.
pub const DEVINFO: [usize; 14] = [0, 1, 2, 31, 32, 33, 34, 35, 133, 134, 135, 136, 137, 3];
