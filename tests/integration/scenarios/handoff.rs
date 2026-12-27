//! What the Moto G Pure's loader makes of the device tree it is handed (boot/loader/handoff.rs).

#[path = "../../../boot/loader/device_tree.rs"]
pub mod device_tree;
#[path = "../../../boot/loader/handoff.rs"]
mod handoff;
#[path = "../../../targets/moto-g-pure/memory.rs"]
mod memory;
use memory::{Range, CAMERA, FRAMEBUFFER, OPEN, POOL, STORAGE};

/// A node to put into a tree: its name, its properties and the nodes in it.
#[derive(Clone)]
pub struct Node(pub &'static str, pub Vec<(&'static str, Vec<u8>)>, pub Vec<Node>);
impl Node {
    fn child(&mut self, name: &str) -> &mut Node {
        self.2.iter_mut().find(|n| n.0 == name).unwrap()
    }
    fn set(&mut self, name: &'static str, value: impl Into<Vec<u8>>) {
        self.1.retain(|p| p.0 != name);
        self.1.push((name, value.into()));
    }
    fn write(&self, tree: &mut Vec<u8>, names: &mut Vec<u8>) {
        let word = |tree: &mut Vec<u8>, v: usize| tree.extend((v as u32).to_be_bytes());
        let padded = |tree: &mut Vec<u8>, b: &[u8]| {
            tree.extend(b);
            tree.resize(tree.len().next_multiple_of(4), 0);
        };
        word(tree, 1);
        padded(tree, &[self.0.as_bytes(), b"\0"].concat());
        for (name, value) in &self.1 {
            [3, value.len(), names.len()].iter().for_each(|&v| word(tree, v));
            names.extend([name.as_bytes(), b"\0"].concat());
            padded(tree, value);
        }
        self.2.iter().for_each(|n| n.write(tree, names));
        word(tree, 2);
    }
    /// The tree with this as its root, and in front of it the list of what is reserved.
    pub fn flat(&self, list: &[(u64, u64)]) -> Vec<u8> {
        let (mut tree, mut names) = (Vec::new(), Vec::new());
        self.write(&mut tree, &mut names);
        tree.extend(9u32.to_be_bytes());
        let structure = 40 + 16 * (list.len() + 1);
        let strings = structure + tree.len();
        let mut d = Vec::new();
        for v in [0xd00d_feed, strings + names.len(), structure, strings, 40, 17, 16, 0, names.len(), tree.len()] {
            d.extend((v as u32).to_be_bytes());
        }
        d.extend(list.iter().chain(&[(0, 0)]).flat_map(|&(start, bytes)| pair(start, bytes)));
        d.extend(tree);
        d.extend(names);
        d
    }
}
pub fn words(list: &[u32]) -> Vec<u8> {
    list.iter().flat_map(|v| v.to_be_bytes()).collect()
}
fn pair(start: u64, bytes: u64) -> Vec<u8> {
    [start, bytes].iter().flat_map(|v| v.to_be_bytes()).collect()
}

const PANEL: &str = "mipi_mot_vid_tm_nt36672a_hdp_652\0";
fn picture(start: u32, bytes: u32, panel: &str) -> Vec<u8> {
    let mut v: Vec<u8> = [start, 0, 1, 0x1712, bytes].iter().flat_map(|w| w.to_le_bytes()).collect();
    v.extend(panel.as_bytes());
    v
}
/// The phone, as LK describes it.
fn phone() -> Node {
    let device = |name, compatible: &str, reg: &[u32]| Node(name, vec![("compatible", compatible.into()), ("reg", words(reg))], vec![]);
    let mut i2c = device("i2c3@1100f000", "mediatek,i2c\0", &[0, 0x1100_f000, 0, 0x1000]);
    i2c.2 = vec![device("nfc@28", "nxp,pn553\0", &[0x28]), device("rt5133@18", "rt\0other\0", &[0x18])];
    Node("", vec![], vec![
        Node("chosen", vec![
            ("atag,videolfb", picture(0x7945_0000, 0xfb_0000, PANEL)),
            ("linux,initrd-start", words(&[0x51b0_0000])),
            ("linux,initrd-end", words(&[0, 0x51c0_0000])),
            ("mmi,bootconfig", (*b"androidboot.device=ellis\nandroidboot.radio=NCA\n\0").into()),
            ("bootargs", (*b"console=tty0 androidboot.serialno=ZY22ABCDEF androidboot.slot_suffix=_b\0").into()),
            ("atag,devinfo", (0..201u32).flat_map(|v| v.to_le_bytes()).collect()),
        ], vec![]),
        Node("memory", vec![("reg", pair(0x4000_0000, 0xc000_0000))], vec![]),
        Node("reserved-memory", vec![("#address-cells", words(&[2])), ("#size-cells", words(&[2]))], vec![
            Node("mblock-16-framebuffer", vec![("reg", pair(FRAMEBUFFER.0, FRAMEBUFFER.1))], vec![]),
            Node("wherever-linux-likes", vec![("size", pair(0, 0x40_0000))], vec![]),
        ]),
        Node("soc", vec![], vec![
            Node("emi@10219000", vec![("compatible", (*b"mediatek,mt6765-emi\0mediatek,emi\0").into()),
                ("emi_info,dram_type", words(&[3])), ("emi_info,ch_num", words(&[2])), ("emi_info,rk_num", words(&[1]))], vec![]),
            i2c,
        ]),
    ])
}
fn reserving(ranges: &[(u64, u64)]) -> Vec<u8> {
    let mut p = phone();
    p.child("reserved-memory").2.extend(ranges.iter().map(|&(start, bytes)| Node("atf@0", vec![("reg", pair(start, bytes))], vec![])));
    p.flat(&[])
}
fn refused(d: &[u8]) -> Option<u8> {
    handoff::check(d).err()
}

#[test]
fn the_loader_tells_the_services_what_the_bootloader_says_of_the_phone() {
    let d = phone().flat(&[(0x47c8_0000, 0x1000)]);
    let p = handoff::check(&d).ok().unwrap();
    assert_eq!((p.panel, p.apps), (2, (0x51b0_0000, 0x51c0_0000)));
    assert_eq!((p.in_open, p.camera_free, p.storage_free, p.pool_free), (None, true, true, (1 << 21) - 1));
    let tag = |s: &[u8; 4]| u32::from_le_bytes(*s);
    assert_eq!(p.reserved.words()[..8], [tag(b"RSV1"), 2, 0x7945_0000, 0xfb_0000, tag(b"mblo"), 0x47c8_0000, 0x1000, tag(b"rsv\0")]);
    assert_eq!((p.radio(), p.slot()), (1, 0x534c_0002));
    // The serial number's FNV-1a, 64 bits.
    assert_eq!(p.serial(), [0x534e_0001, 0xe6ba_d03f, 0x4e9e_2a64]);
    assert_eq!(p.dram(), [0x5350_4d01, 3, 2, 1]);
    assert_eq!(p.devinfo(), [0x4445_5601, 201, 0, 1, 2, 31, 32, 33, 34, 35, 133, 134, 135, 136, 137, 3]);
    let list = p.i2c();
    assert_eq!(list[..2], [0x4932_4302, 11], "two devices, of eleven nodes");
    assert_eq!(list[4..12], [0x1100_f000, 0x28, tag(b"nxp,"), tag(b"pn55"), 0x1100_f000, 0x18, tag(b"rt\0\0"), 0]);

    // Nothing of it said: nothing told.
    let mut bare = phone();
    bare.child("chosen").1.truncate(3);
    bare.2.truncate(3);
    let d = bare.flat(&[]);
    let p = handoff::check(&d).ok().unwrap();
    assert_eq!((p.radio(), p.slot(), p.serial(), p.dram()), (0, 0, [0x534e_0000, 0, 0], [0x5350_4d00, 0, 0, 0]));
    assert_eq!((p.devinfo()[..3].to_vec(), p.i2c()[..2].to_vec()), (vec![0x4445_5600, 0, 0], vec![0x4932_4300, 6]));
    // Two slots, or two countries: neither.
    let mut torn = phone();
    torn.child("chosen").set("mmi,bootconfig", *b"androidboot.slot_suffix=_a androidboot.device=ellis androidboot.radio=CA androidboot.radio=NCA\0");
    let d = torn.flat(&[]);
    let p = handoff::check(&d).ok().unwrap();
    assert_eq!((p.radio(), p.slot()), (0, 0));
}

#[test]
fn the_loader_refuses_another_phone_and_memory_that_is_taken() {
    assert_eq!(refused(&phone().flat(&[])), None);
    let with = |node: &str, name, value: Vec<u8>| {
        let mut p = phone();
        p.child(node).set(name, value);
        refused(&p.flat(&[]))
    };
    let without = |node: &str| {
        let mut p = phone();
        p.2.retain(|n| n.0 != node);
        refused(&p.flat(&[]))
    };
    assert_eq!([without("chosen"), without("reserved-memory"), without("memory")], [Some(3), Some(6), Some(7)]);
    assert_eq!(with("chosen", "atag,videolfb", picture(0x7946_0000, 0xfb_0000, PANEL)), Some(3));
    assert_eq!(with("chosen", "atag,videolfb", picture(0x7945_0000, 0xfb_0000, "another\0")), Some(4));
    assert_eq!(with("chosen", "atag,videolfb", picture(0x7945_0000, 0xfb_0000, PANEL.trim_end_matches('\0'))), Some(4));
    assert_eq!(with("chosen", "linux,initrd-start", words(&[0x43ff_f000])), Some(5));
    assert_eq!(with("chosen", "linux,initrd-start", words(&[1, 0x51b0_0000])), Some(5));
    assert_eq!(with("reserved-memory", "#size-cells", words(&[1])), Some(6));
    assert_eq!(with("memory", "reg", pair(0x4000_0000, 0x8000_0000)), Some(7));
    // The picture must be reserved, all of it and by its name.
    let mut p = phone();
    p.child("reserved-memory").2.remove(0);
    assert_eq!(refused(&p.flat(&[(FRAMEBUFFER.0, FRAMEBUFFER.1)])), Some(11));
    // Where the loader and the kernel are, to the last byte; and a range past the end of all numbers.
    for (start, bytes, why) in [(0x43ff_ffff, 1, Some(9)), (0x4400_0000, 1, None), (0x3000_0000, 0x1000_0001, Some(9)), (0x7fff_ffff, 1, None),
        (0x8000_0000, 1, Some(9)), (0x8dff_ffff, 1, Some(9)), (0x8e00_0000, 0x1000_0000, None), (0x4000_0000, 0, None), (u64::MAX, 2, Some(9))] {
        assert_eq!(refused(&reserving(&[(start, bytes)])), why, "{start:#x}");
        assert_eq!(refused(&phone().flat(&[(0x7200_0000, 1), (start, bytes)])).is_some(), why == Some(9) && bytes != 0, "{start:#x} in the list");
    }
    let mut p = phone();
    p.child("reserved-memory").child("mblock-16-framebuffer").set("reg", words(&[0, 0x7200_0000, 0]));
    assert_eq!(refused(&p.flat(&[])), Some(8));
}

#[test]
fn a_reservation_takes_what_it_touches_from_the_apps_and_no_more() {
    let free = |start, bytes| {
        let d = reserving(&[(start, bytes)]);
        let p = handoff::check(&d).ok().unwrap();
        (p.in_open, p.camera_free, p.storage_free, p.pool_free)
    };
    let all = (1 << POOL.len()) - 1;
    for (i, &(start, bits)) in POOL.iter().enumerate() {
        let end = start + (1 << bits);
        for at in [start, end - 1] {
            let inside = Range(at, 1).meets(OPEN).then_some(Range(at, 1));
            assert_eq!(free(at, 1), (inside, true, true, all & !(1 << i)), "{at:#x}");
        }
        assert!(POOL.iter().all(|&(other, bits)| other == start || !Range(start, end - start).meets(Range(other, 1 << bits))));
    }
    assert_eq!(free(CAMERA.0, 1), (None, false, true, all));
    assert_eq!(free(CAMERA.end() - 1, 2), (None, false, false, all));
    assert_eq!(free(STORAGE.end(), 1), (None, true, true, all));
    // The first that is in the open apps' way is told; more than the list holds are counted.
    let d = reserving(&(0..50).map(|i| (0xc100_0000 + 0x1000 * i, 0x1000)).collect::<Vec<_>>());
    let p = handoff::check(&d).ok().unwrap();
    assert_eq!((p.in_open, p.reserved.words()[1], p.reserved.words().len()), (Some(Range(0xc100_0000, 0x1000)), 51, 128));
    assert_eq!(p.reserved.words()[125..], [0xc100_0000 + 0x1000 * 40, 0x1000, u32::from_le_bytes(*b"atf@")]);
}

#[test]
fn a_damaged_tree_is_refused_or_read_and_never_more() {
    let d = phone().flat(&[(0x47c8_0000, 0x1000)]);
    let read = |d: &[u8]| handoff::check(d).map(|p| (p.serial(), p.radio(), p.slot(), p.devinfo(), p.dram(), p.i2c())).is_ok();
    assert!((0..d.len()).step_by(7).all(|n| !read(&d[..n])), "cut off");
    // An end too many or too few, and a second root.
    let ends = |more: &[u32]| {
        let (from, to) = (40 + 32, u32::from_be_bytes(d[12..16].try_into().unwrap()) as usize);
        let mut bad = d.clone();
        bad.splice(to - 4..to, words(more));
        let moved = |v: usize| ((v as isize + 4 * more.len() as isize - 4) as u32).to_be_bytes();
        bad[12..16].copy_from_slice(&moved(to));
        bad[36..40].copy_from_slice(&moved(to - from));
        refused(&bad)
    };
    assert_eq!([ends(&[9]), ends(&[4, 9]), ends(&[2, 9]), ends(&[1, 0, 9]), ends(&[1, 0x78000000, 2, 9]), ends(&[])], [None, None, Some(2), Some(2), Some(2), Some(2)]);
    let mut dice = 5u64;
    let mut roll = |sides: usize| {
        dice = dice.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        (dice >> 33) as usize % sides
    };
    for _ in 0..20_000 {
        let mut bad = d.clone();
        for _ in 0..1 + roll(4) {
            let at = roll(bad.len());
            bad[at] = roll(256) as u8;
        }
        read(&bad);
    }
}
