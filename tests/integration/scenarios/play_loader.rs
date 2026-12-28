//! What the Moto G Play's loader (targets/moto-g-play-2024/loader) makes of what the bootloader says
//! about the phone, what it tells the modem of it, and what it lets the graphics chip reach.

use super::handoff::{device_tree, words, Node};
#[path = "../../../targets/moto-g-play-2024/adreno.rs"]
mod adreno;
#[path = "../../../targets/moto-g-play-2024/loader/bootconfig.rs"]
mod bootconfig;
#[allow(dead_code)]
#[path = "../../../targets/moto-g-play-2024/gpu_address_space.rs"]
mod gpu_address_space;
#[allow(dead_code)]
#[path = "../../../targets/moto-g-play-2024/loader/chosen.rs"]
mod chosen;
#[path = "../../../targets/moto-g-play-2024/loader/mmi.rs"]
mod mmi;
#[allow(dead_code)]
#[path = "../../../targets/moto-g-play-2024/smem.rs"]
mod smem;
#[path = "../../../targets/moto-g-play-2024/loader/tables.rs"]
mod tables;
use chosen::Chosen;
use mmi::Phone;

/// The memory that the processors share, by addresses.
mod machine {
    use std::cell::RefCell;
    use std::ops::Range;

    pub const MEMORY: Range<u64> = 0x4000_0000..0xc000_0000;
    const SHARED: usize = 0x4600_0000;
    const LOCK: usize = 0x0034_3000;
    #[derive(Default)]
    pub struct State {
        pub words: Vec<u32>,
        pub lock: u32,
        /// Another processor holds the lock.
        pub held: bool,
    }
    thread_local!(pub static STATE: RefCell<State> = RefCell::new(State { words: vec![0; 0x20_0000 / 4], ..State::default() }));
    pub fn get(at: usize) -> u32 {
        STATE.with_borrow(|s| match at {
            LOCK => if s.held { 5 } else { s.lock },
            _ => s.words[(at - SHARED) / 4],
        })
    }
    pub fn put(at: usize, v: u32) {
        STATE.with_borrow_mut(|s| match at {
            LOCK => s.lock = v,
            _ => {
                assert_eq!(s.lock, 1, "written without the lock");
                s.words[(at - SHARED) / 4] = v;
            }
        })
    }
    pub fn barrier() {}
    pub fn until(_: u64, mut so: impl FnMut() -> bool) -> bool {
        (0..100).any(|_| so())
    }
    pub unsafe fn memory(_: u64, _: usize) -> &'static mut [u8] {
        unreachable!("the tests hand it over themselves")
    }
}
mod console {
    use std::cell::RefCell;
    thread_local!(pub static SAID: RefCell<String> = const { RefCell::new(String::new()) });
    pub fn say(text: &str) {
        SAID.with_borrow_mut(|s| s.push_str(text));
    }
    pub fn quote(text: &[u8]) {
        say(std::str::from_utf8(text).unwrap());
    }
    pub fn line(what: &str, value: u64) {
        say(&format!("{what}{value:#x}\n"));
    }
}

/// Settings behind a ramdisk, as Android's build tools put them there.
fn ramdisk(text: &str, zeros: usize) -> Vec<u8> {
    let mut text = text.as_bytes().to_vec();
    text.resize(text.len().next_multiple_of(4), 0);
    let sum: u32 = text.iter().map(|&b| b as u32).sum();
    [b"CPIO", &text[..], &(text.len() as u32).to_le_bytes(), &sum.to_le_bytes(), b"#BOOTCONFIG\n", &[0; 3][..zeros]].concat()
}
const SETTINGS: &str = "# Android v4 vendor bootconfig
androidboot.radio= androidboot.device = \"fogona\";
androidboot {
  radio = \"RET\"
  carrier = 'retus'
  nested { device = \"wrong_nested\" }
}
androidboot.serialno = ZL8326SHS5 # inline comment
";

/// `/chosen`, among other nodes, one of them with the same name.
fn tree(properties: Vec<(&'static str, Vec<u8>)>) -> Vec<u8> {
    let inner = Node("mmi,storage", vec![("linux,hwrev", words(&[0xdead_beef]))], vec![]);
    let other = Node("soc", vec![], vec![Node("chosen", vec![("linux,hwrev", words(&[0xbad0_0000]))], vec![])]);
    Node("", vec![], vec![other, Node("chosen", properties, vec![inner])]).flat(&[])
}
fn phone(properties: Vec<(&'static str, Vec<u8>)>, configuration: Option<&[u8]>) -> Phone {
    Phone::of(&Chosen::of(&tree(properties)).unwrap(), configuration)
}
fn said(p: &Phone) -> [&str; 3] {
    [p.device(), p.region(), p.carrier()].map(|t| std::str::from_utf8(t).unwrap())
}

#[test]
fn settings_behind_the_ramdisk_count_only_if_they_are_whole() {
    for zeros in 0..4 {
        let all = ramdisk(SETTINGS, zeros);
        let (rest, text) = bootconfig::split(&all).unwrap();
        assert_eq!(rest, b"CPIO");
        assert_eq!(said(&phone(vec![], Some(text))), ["fogona", "RET", "retus"]);
        for at in [4, 40, all.len() - zeros - 1, all.len() - zeros - 13, all.len() - zeros - 17] {
            let mut bad = all.clone();
            bad[at] ^= 1;
            assert!(bootconfig::split(&bad).is_none(), "{at}");
        }
    }
    let mut four = ramdisk(SETTINGS, 0);
    four.extend([0; 4]);
    assert!([&four[..], b"", &[0; 19]].into_iter().all(|d| bootconfig::split(d).is_none()));
}

#[test]
fn a_setting_has_a_name_and_a_value() {
    let read = |text: &str| {
        let mut all = Vec::new();
        bootconfig::settings(text.as_bytes(), |name, value| {
            let found = ["a", "a.b", "a.c", "d"].into_iter().find(|n| name.is(n)).unwrap_or("?");
            all.push((found, String::from_utf8(value.into()).unwrap()));
        });
        all
    };
    let is = |list: &[(&'static str, &str)]| list.iter().map(|&(n, v)| (n, v.to_string())).collect::<Vec<_>>();
    // A kernel's command line, a block, and a line with spaces.
    assert_eq!(read("quiet a=1 a.b=x,y d=\"two words\" a="), is(&[("a", "1"), ("a.b", "x,y"), ("d", "two words")]));
    assert_eq!(read("a { b = 1; c = 'it' }\nd=2"), is(&[("a.b", "1"), ("a.c", "it"), ("d", "2")]));
    assert_eq!(read("d = two words \n# d = 3\na.b = 4 # four"), is(&[("d", "two words"), ("a.b", "4")]));
    assert_eq!(read("a= d=5"), is(&[("a", ""), ("d", "5")]));
    // One that is not closed, or in a block of a block.
    assert_eq!(read("d=\"open\na=1"), is(&[("d", "open"), ("a", "1")]));
    assert_eq!(read("a { b { c = 1 } c = 2 }"), is(&[("a.c", "2")]));
    // And whatever else comes ends.
    for bad in ["=", "a =", "}}}{", "a{", "\"", ";;#", "a\0b=1", "= = ="] {
        read(bad);
    }
}

#[test]
fn the_phone_is_what_its_own_settings_say() {
    let p = phone(
        vec![
            ("mmi,bootconfig", (*b"androidboot.device=fogona\nandroidboot.radio=0x7\n\0").into()),
            ("linux,hwrev", words(&[0xc000])),
            ("bootargs", (*b"console=tty0 foo=barandroidboot.device=bad androidboot.device=stale androidboot.carrier=tmo\0").into()),
        ],
        Some(b"androidboot.device=older"),
    );
    assert_eq!(said(&p), ["fogona", "0x7", "tmo"]);
    assert_eq!((p.revision(), p.region_number()), (0xc000, 7));
    for (region, number) in [("0XdeadBEEF", 0xdead_beef), ("0x100000000", 0), ("NA", 0), ("RET", 0), ("", 0)] {
        let p = phone(vec![("bootargs", format!("androidboot.radio={region}\0").into())], None);
        assert_eq!((said(&p)[1], p.region_number()), (region, number));
    }
    // Longer than its room: it is cut, and still ends.
    let long = "0123456789abcdef".repeat(8);
    let p = phone(vec![("bootargs", format!("androidboot.device={long} androidboot.carrier={long}\0").into())], None);
    assert_eq!(said(&p), [&long[..31], "", &long[..64]]);
    assert!([&b""[..], &[0; 64], &tree(vec![])[..60]].into_iter().all(|d| Chosen::of(d).is_none()));
    assert!(Chosen::of(&Node("", vec![], vec![Node("memory", vec![], vec![])]).flat(&[])).is_none());
}

#[test]
fn the_ramdisk_is_where_one_can_be() {
    let image = 0x4000_0000..0x4100_0000;
    let at = |from: Vec<u8>, to: Vec<u8>| Chosen::of(&tree(vec![("linux,initrd-start", from), ("linux,initrd-end", to)])).unwrap().ramdisk(&image);
    assert_eq!(at(words(&[0x5000_0000]), words(&[0, 0x5100_0000])), Some(0x5000_0000..0x5100_0000));
    for (from, to) in [(0x5000_0000, 0x5000_0000), (0x5100_0000, 0x5000_0000), (0x3fff_0000, 0x4000_0000), (0x40ff_f000, 0x4200_0000), (0xbfff_f000, 0xc000_1000), (0x5000_0000, 0x5600_0001)] {
        assert_eq!(at(words(&[from]), words(&[to])), None, "{from:#x} to {to:#x}");
    }
    assert_eq!(at(words(&[0x5000_0000]), vec![1, 2]), None);
}

#[test]
fn the_seed_is_taken_only_once() {
    let seed: Vec<u8> = (0..64).collect();
    let mut d = tree(vec![("rng-seed", seed.clone()), ("bootargs", b"quiet\0".into())]);
    assert_eq!(chosen::take_seed(&mut d).map(Vec::from), Some(seed.clone()));
    assert!(!d.windows(8).any(|w| w == &seed[8..16]) && chosen::take_seed(&mut d).is_none());
    assert_eq!(Chosen::of(&d).unwrap().property("bootargs"), Some(&b"quiet\0"[..]));
    // One that is short, or no seed at all.
    for bad in [vec![9; 64], seed[..63].into()] {
        assert!(chosen::take_seed(&mut tree(vec![("rng-seed", bad)])).is_none());
    }
}

const ITEM: u32 = 134;
const HEAP: usize = 0x2_0000;
/// Shared memory with nothing in it: with heaps, of which everyone's has this size, or the old one.
fn shared(size: Option<u32>) {
    machine::STATE.with_borrow_mut(|s| {
        s.words.fill(0);
        (s.lock, s.held) = (0, false);
    });
    let table = 0x1f_f000;
    store(0xc0, &[1]);
    match size {
        None => {
            store(0x5c, &[11 << 16]);
            store(0xc4, &[0x3000, 0x4_0000]);
        }
        Some(size) => {
            store(0x5c, &[12 << 16]);
            store(table, &[u32::from_le_bytes(*b"$TOC"), 1, 2]);
            store(table + 32, &[0x1_0000, 0x1_0000, 0, 1 << 16]);
            store(table + 80, &[HEAP as u32, size, 0, 0xfffe_fffe]);
            store(HEAP, &[u32::from_le_bytes(*b"$PRT"), 0xfffe_fffe, size, 32, size]);
        }
    }
}
fn store(at: usize, words: &[u32]) {
    machine::STATE.with_borrow_mut(|s| s.words[at / 4..][..words.len()].copy_from_slice(words));
}
fn load(at: usize) -> u32 {
    machine::STATE.with_borrow(|s| s.words[at / 4])
}
fn text(at: usize) -> String {
    (at..).map(|i| (load(i & !3) >> (8 * (i % 4))) as u8).take_while(|&c| c != 0).map(char::from).collect()
}
/// An item that is there already, with so much unused before and behind what is in it.
fn item(number: u32, bytes: u32, before: u32, behind: u32) {
    let end = load(HEAP + 12);
    store(HEAP + end as usize, &[number << 16 | 0xa5a5, bytes + behind, before << 16 | behind, 0]);
    store(HEAP + 12, &[end + 16 + before + bytes + behind]);
}
fn example() -> Phone {
    let args = b"androidboot.serialno=ZL8326SHS5 androidboot.carrier=tmo androidboot.device=fogona androidboot.radio=0x1\0";
    phone(
        vec![
            ("linux,hwrev", words(&[0xa100])),
            ("linux,seriallow", words(&[0x1234_5678])),
            ("linux,serialhigh", words(&[0x9abc_def0])),
            ("mmi,powerup_reason", words(&[0x4000])),
            ("mmi,baseband", (*b"HA12_26.35.01.59R\0").into()),
            ("bootargs", args.into()),
        ],
        None,
    )
}
fn check(at: usize) {
    assert_eq!([0, 4, 8, 12, 0x138, 0x13c].map(|i| load(at + i)), [3, 0xa100, 0x1234_5678, 0x9abc_def0, 1, 0x4000]);
    assert_eq!([0x31, 0x72, 0xb3, 0x114, 0x140].map(|i| text(at + i)), ["ZL8326SHS5", "tmo", "HA12_26.35.01.59R", "fogona", "0x1"]);
}

#[test]
fn the_modem_finds_the_phone_in_the_shared_memory() {
    shared(Some(0x1_0000));
    item(137, 256, 0, 0);
    item(469, 4092, 0, 4);
    let end = load(HEAP + 12);
    assert_eq!(example().publish(), 1 | 2 | 0x70 | 12 << 8 | 1024 << 16);
    assert_eq!([0, 4, 8].map(|i| load(HEAP + end as usize + i)), [ITEM << 16 | 0xa5a5, 1024, 0]);
    check(HEAP + end as usize + 16);
    // Again: in the same place, and nothing of what was there is left.
    let after = load(HEAP + 12);
    assert_eq!(after, end + 16 + 1024);
    let p = phone(vec![("bootargs", (*b"androidboot.device=fogona androidboot.radio=NA\0").into())], None);
    assert_eq!(p.publish(), 1 | 2 | 8 | 0x70 | 12 << 8 | 1024 << 16);
    let at = HEAP + end as usize + 16;
    assert_eq!((load(HEAP + 12), load(at + 4), load(at + 0x138), text(at + 0x140), text(at + 0x31)), (after, 0, 0, "NA".into(), "".into()));
    assert_eq!(machine::STATE.with_borrow(|s| s.lock), 0);
    // One that Android made.
    shared(Some(0x1_0000));
    item(ITEM, 1024, 8, 8);
    assert_eq!(example().publish() & 0xf, 1 | 2 | 8);
    check(HEAP + 32 + 16 + 8);
}

#[test]
fn an_older_table_works_too() {
    shared(None);
    assert_eq!(example().publish(), 1 | 4 | 0x70 | 11 << 8 | 1024 << 16);
    check(0x3000);
    let entry = 0xd0 + 16 * ITEM as usize;
    assert_eq!([0, 4, 8].map(|i| load(entry + i)), [1, 0x3000, 1024]);
    assert_eq!((load(0xc4), load(0xc8)), (0x3400, 0x4_0000 - 1024));
    assert_eq!(example().publish() & 0xf, 1 | 4 | 8);
    assert_eq!(load(0xc4), 0x3400);
    // It points outside.
    store(entry + 4, &[0x1f_ec04]);
    assert_eq!(example().publish() & 0xf, 0);
}

#[test]
fn shared_memory_that_makes_no_sense_stays_as_it_is() {
    type Change = (&'static str, u32, fn());
    let changes: [Change; 10] = [
        ("no room", 6, || store(HEAP + 16, &[512])),
        ("too small", 5, || item(ITEM, 512, 0, 0)),
        ("no table", 2, || store(0x1f_f000, &[0])),
        ("too many heaps", 2, || store(0x1f_f008, &[85])),
        ("none for everyone", 3, || store(0x1f_f05c, &[2])),
        ("no heap there", 4, || store(HEAP, &[0])),
        ("over the end", 2, || store(0x1f_f054, &[0x1e_0000])),
        ("an item without its mark", 4, || {
            item(7, 64, 0, 0);
            store(HEAP + 32, &[7 << 16]);
        }),
        ("an item over the end", 4, || {
            item(7, 64, 0, 0);
            store(HEAP + 36, &[65536]);
        }),
        ("another processor keeps it", 7, || machine::STATE.with_borrow_mut(|s| s.held = true)),
    ];
    for (why, fault, change) in changes {
        shared(Some(0x1_0000));
        change();
        let before = machine::STATE.with_borrow(|s| s.words.clone());
        console::SAID.take();
        assert_eq!(example().publish() & 0xf, 0, "{why}");
        assert!(console::SAID.take().ends_with(&format!("mmi_smem: err     {fault:#x}\n")), "{why}");
        assert!(machine::STATE.with_borrow(|s| s.words == before), "{why}");
    }
    shared(Some(0x1_0000));
    store(0xc0, &[0]);
    assert_eq!(example().publish(), 0x70, "nobody has set it up");
}

#[test]
fn what_the_loader_maps_for_the_graphics_chip_is_what_its_driver_expects() {
    let mut all = vec![0u64; 4 * 512];
    let [a, b, c, d] = all.chunks_exact_mut(512).collect::<Vec<_>>().try_into().unwrap();
    tables::graphics([a, b, c, d], cfg!(fogona_vulkan));
    assert!(gpu_address_space::loader_matches(0x100 << 48 | tables::GRAPHICS[0], |i| all[i]));
}

#[test]
fn a_packet_for_the_graphics_chip_says_how_long_it_is() {
    use adreno::*;
    for (command, count, packet) in [
        (ME_INIT, 8, 0x70c8_0008),
        (SET_SECURE_MODE, 1, 0x70e6_0001),
        (MEM_WRITE, 3, 0x703d_8003),
        (WAIT_MEM_WRITES, 0, 0x7092_8000),
        (WHERE_AM_I, 2, 0x7062_0002),
        (EVENT_WRITE, 4, 0x7046_0004),
        (SET_MODE, 1, 0x70e3_0001),
        (SET_MARKER, 1, 0x70e5_0001),
        (WAIT_FOR_IDLE, 0, 0x7026_8000),
        (BLIT, 1, 0x702c_0001),
        (INDIRECT_BUFFER, 3, 0x70bf_8003),
        (SKIP_IB2_ENABLE_GLOBAL, 1, 0x709d_0001),
        (SKIP_IB2_ENABLE_LOCAL, 1, 0x7023_0001),
        (SET_VISIBILITY_OVERRIDE, 1, 0x7064_0001),
        (LOAD_STATE6_GEOM, 67, 0x7032_0043),
        (LOAD_STATE6_FRAG, 35, 0x7034_0023),
        (DRAW_INDX_OFFSET, 7, 0x7038_0007),
        (SET_DRAW_STATE, 3, 0x7043_8003),
        (SET_AMBLE, 3, 0x70d5_8003),
    ] {
        assert_eq!(pm4_pkt7(command, count), packet);
    }
    for (register, count) in [(0xe12, 1), (0x8400, 7), (0x8c2c, 4), (0xb4c0, 5), (0xa980, 1), (0x8010, 6), (0x8820, 8), (0x1_f888, 2)] {
        let packet = pm4_pkt4(register, count);
        assert_eq!((packet >> 28, packet >> 8 & 0x3_ffff, packet & 0x7f), (4, register, count));
        assert_eq!(((packet & 0xff).count_ones() % 2, (packet >> 8 & 0xf_ffff).count_ones() % 2), (1, 1));
    }
    // What it is started with fits: every packet has as many words as it says.
    for commands in [&IDENTIFY[..], &OPEN, &PREPARE] {
        let mut left = commands;
        while let Some((&packet, rest)) = left.split_first() {
            left = &rest[if packet >> 28 == 7 { packet & 0x3fff } else { packet & 0x7f } as usize..];
        }
    }
    let registers = SETTINGS.iter().chain(&QUIET).chain(&START).map(|r| r.0);
    assert!(registers.clone().all(|r| r < 0x9_0000 / 4 * 4 && r != 0x43) && registers.collect::<std::collections::HashSet<_>>().len() == 47 + 2 + 10);
}
