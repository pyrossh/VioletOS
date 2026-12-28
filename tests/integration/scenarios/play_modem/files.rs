//! What the modem's programs want of this side: files by name, sectors of their file systems, and
//! more memory.
use super::handoff::{self, CellDiagnosis, Files};
use super::machine::{shared, zeros};
use super::modem::memshare::Memory;
use super::modem::rmtfs::{Storage, WINDOW};
use super::modem::tftp::{Server, PACKET, SERVICE, TRANSFER};
use super::phone::{message, text, value, GOOD};
use super::shared::Shared;

const READ: u8 = 1;
const WRITE: u8 = 2;
const TAKEN: u8 = 4;
const OPTIONS: u8 = 6;
/// The errors for a file that is not there, one that must not be written, and too many bytes.
const NONE: [u8; 2] = [5, 1];
const NEVER: [u8; 2] = [5, 2];
const FULL: [u8; 2] = [5, 3];

/// The file server, as the modem talks to it.
struct Talk {
    server: &'static mut Server<'static>,
    page: &'static CellDiagnosis,
}
fn request(what: u8, path: &str, options: &[(&str, &str)]) -> Vec<u8> {
    let options: String = options.iter().map(|(key, value)| format!("{key}\0{value}\0")).collect();
    [&[0, what], path.as_bytes(), b"\0octet\0", options.as_bytes()].concat()
}
impl Talk {
    /// With the files that the loader found. The program for Wi-Fi is four blocks of 16 bytes.
    fn new(found: &[(&str, &[u8])]) -> Self {
        let mut wifi = [0u8; 64];
        wifi[..13].copy_from_slice(b"WLAN_DSP_MOCK");
        let server = zeros::<Server>();
        server.wifi = Some(shared(&wifi));
        let (list, mut all) = (&*zeros::<Files>(), vec![]);
        list.magic.set(handoff::FILES);
        list.file_count.set(found.len() as u32);
        for (to, (path, bytes)) in list.files.iter().zip(found) {
            super::shared::write(path.as_bytes(), &to.path);
            to.offset.set(all.len() as u32);
            to.size.set(bytes.len() as u32);
            all.extend_from_slice(bytes);
        }
        server.take(list, shared(&all));
        assert_eq!(server.found(), found.len() as u32);
        Talk { server, page: zeros() }
    }
    fn say(&mut self, to: u32, client: u32, packet: &[u8]) -> Option<(u32, Vec<u8>)> {
        let mut out = [0; PACKET];
        let (from, bytes) = self.server.answer(to, client, packet, &mut out, |_, _| {})?;
        Some((from, out[..bytes].to_vec()))
    }
    /// It asks for a file, and is told how it will be.
    fn open(&mut self, client: u32, what: u8, path: &str, options: &[(&str, &str)]) -> Vec<u8> {
        let (from, answer) = self.say(SERVICE, client, &request(what, path, options)).unwrap();
        assert_eq!((from, &answer[..2]), (TRANSFER, &[0, OPTIONS][..]), "{path}");
        answer[2..].to_vec()
    }
    fn refused(&mut self, client: u32, what: u8, path: &str, options: &[(&str, &str)]) -> [u8; 2] {
        let (from, answer) = self.say(SERVICE, client, &request(what, path, options)).unwrap();
        assert_eq!((from, answer[0], answer[2]), (SERVICE, 0, 0));
        [answer[1], answer[3]]
    }
    fn taken(&mut self, client: u32, block: u16) {
        assert_eq!(self.say(TRANSFER, client, &[&[0, TAKEN], &block.to_be_bytes()[..]].concat()), None);
    }
    /// The next block goes, and is there: for whom, and what is in it.
    fn next(&mut self) -> Option<(u32, Vec<u8>)> {
        let mut out = [0; PACKET];
        let (client, bytes) = self.server.next(&mut out)?;
        assert_eq!(out[..2], [0, 3]);
        self.server.sent(client, &out[..bytes]);
        self.taken(client, u16::from_be_bytes([out[2], out[3]]));
        Some((client, out[4..bytes].to_vec()))
    }
    fn block(&mut self, client: u32, block: u16, data: &[u8]) -> Option<(u32, Vec<u8>)> {
        self.say(TRANSFER, client, &[&[0, 3], &block.to_be_bytes()[..], data].concat())
    }
    fn write(&mut self, client: u32, path: &str, data: &[u8]) {
        self.open(client, WRITE, path, &[("blksize", "512"), ("tsize", &data.len().to_string())]);
        // A file whose last block is full ends with one more that is empty.
        for block in 0..=data.len() / 512 {
            let number = block as u16 + 1;
            let piece = &data[block * 512..data.len().min(block * 512 + 512)];
            let answer = [&[0, TAKEN], &number.to_be_bytes()[..]].concat();
            assert_eq!(self.block(client, number, piece), Some((TRANSFER, answer)));
        }
    }
    fn read(&mut self, client: u32, path: &str) -> Vec<u8> {
        self.open(client, READ, path, &[("blksize", "512"), ("tsize", "0")]);
        self.taken(client, 0);
        let mut all = vec![];
        loop {
            let (to, piece) = self.next().unwrap();
            assert_eq!(to, client);
            all.extend(&piece);
            if piece.len() < 512 {
                return all;
            }
        }
    }
    fn show(&mut self) -> &'static CellDiagnosis {
        self.server.tell(self.page);
        self.page
    }
    fn missed(&mut self) -> Vec<(String, u16, u8, u8)> {
        let page = self.show();
        let all = page.misses.iter().take(page.miss_count.get() as usize);
        all.map(|miss| (text(&miss.path), miss.count.get(), miss.is_write.get(), miss.kind.get())).collect()
    }
    fn written(&mut self) -> Vec<(String, u16, String)> {
        let page = self.show();
        let all = page.writes.iter().take(page.wr_count.get() as usize);
        all.map(|file| (text(&file.name), file.size.get(), text(&file.snippet))).collect()
    }
}
const WIFI: &str = "/readonly/firmware/image/wlanmdsp.mbn";

#[test]
fn files_that_the_modem_writes_and_reads_again() {
    let mut talk = Talk::new(&[]);
    // Exactly two blocks, and then one that is empty.
    let calibration: Vec<u8> = (0..1024).map(|i| i as u8 ^ 0x5a).collect();
    let files: [(&str, &[u8]); 6] = [
        ("/readwrite/dhob.bin", &calibration),
        ("/readwrite/shob.bin", b"SHOB_CAL_BLOB_V123\0"),
        // A name may come without the first "/".
        ("readwrite/mot_rfs/cal.dat", &[0x33; 128]),
        ("/readwrite/simlock_report.txt", b"simlock=unlocked\n"),
        ("/readwrite/fsg_report.txt", b"fsg=ro\n"),
        ("/readwrite/server_check.txt", b"ok=1\n"),
    ];
    files.iter().zip(5001..).for_each(|((path, data), client)| talk.write(client, path, data));
    // One of them is longer the second time, so those behind it move.
    let longer: Vec<u8> = (0..300).map(|i| 0xc0 + (i & 0x3f) as u8).collect();
    talk.write(5011, "/readwrite/shob.bin", &longer);
    for (path, data) in files {
        assert!(talk.read(5010, path) == if path.ends_with("shob.bin") { &longer } else { data }, "{path}");
    }
    let bytes = files.iter().map(|file| file.1.len()).sum::<usize>() - 19 + 300;
    assert_eq!(talk.server.written(), [6, bytes as u32, 7]);

    for path in ["missing.bin", "dhob_miss.bin", "shob_miss.bin"] {
        assert_eq!(talk.refused(5020, READ, &format!("/readwrite/{path}"), &[]), NONE);
    }
    // Which it wrote (the second and third kind), which it missed, and how often it missed one.
    let marks = talk.server.marks();
    assert_eq!((marks & 6, marks >> 7 & 3, marks >> 12), (6, 3, 3));
    assert_eq!(talk.refused(5021, WRITE, "/readwrite/../readonly/evil.bin", &[]), NEVER);
    assert_eq!(talk.refused(5022, WRITE, "/readonly/firmware/wlanmdsp.mbn", &[]), NEVER);
    assert_eq!(talk.refused(5023, WRITE, "/readwrite/too_big.bin", &[("tsize", "40000")]), FULL);
    assert_eq!(&talk.read(5024, WIFI)[..13], b"WLAN_DSP_MOCK");
}

/// The program for Wi-Fi, a report that is written and a file that is read, all at the same time.
#[test]
fn several_files_at_once() {
    let mut talk = Talk::new(&[]);
    let calibration: Vec<u8> = (0..1024).map(|i| i as u8 ^ 0x5a).collect();
    talk.write(5001, "/readwrite/dhob.bin", &calibration);
    talk.open(5030, READ, WIFI, &[("blksize", "16"), ("tsize", "0")]);
    talk.taken(5030, 0);
    let (first, mut program) = talk.next().unwrap();
    assert_eq!((first, program.len()), (5030, 16));
    talk.open(5031, WRITE, "/readwrite/sim_concurrent.txt", &[("blksize", "64")]);
    talk.open(5032, READ, "/readwrite/dhob.bin", &[("blksize", "512")]);
    talk.taken(5032, 0);
    assert_eq!(talk.block(5031, 1, b"concurrent_rw_ok"), Some((TRANSFER, vec![0, TAKEN, 0, 1])));
    let mut read = vec![];
    while let Some((client, piece)) = talk.next() {
        if client == 5030 { program.extend(piece) } else { read.extend(piece) }
    }
    assert!(program.len() == 64 && program.starts_with(b"WLAN_DSP_MOCK") && read == calibration);
    assert_eq!(talk.read(5033, "/readwrite/sim_concurrent.txt"), b"concurrent_rw_ok");
    assert_eq!((talk.server.wifi_begun, talk.server.wifi_blocks, talk.server.wifi_done), (1, 5, true));
}

/// The modem often only asks how long a file is, and never says that it is done.
#[test]
fn files_that_are_asked_for_and_left() {
    let factory: Vec<u8> = (0..600).map(|i| 0x30 + (i & 0x3f) as u8).collect();
    let mut talk = Talk::new(&[("/readwrite/dhob.bin", &factory)]);
    talk.open(0xa000, READ, WIFI, &[("blksize", "16")]);
    talk.taken(0xa000, 0);
    let mut program = talk.next().unwrap().1;
    for client in 0xa100..0xa130 {
        assert_eq!(talk.open(client, READ, "/readwrite/dhob.bin", &[("tsize", "0")]), b"blksize\x00512\0timeoutms\x001000\0tsize\x00600\0");
    }
    // The program for Wi-Fi does not end for that.
    while let Some((client, piece)) = talk.next() {
        assert_eq!(client, 0xa000);
        program.extend(piece);
    }
    assert!(program.len() == 64 && program.starts_with(b"WLAN_DSP_MOCK"));

    // It gives up in the middle of a file: nothing of it stays.
    talk.open(0xb001, WRITE, "/readwrite/abort.bin", &[("tsize", "1024")]);
    assert_eq!(talk.say(TRANSFER, 0xb001, &[0, 5, 0, 0, 0]), None);
    assert_eq!(talk.refused(0xb001, READ, "/readwrite/abort.bin", &[]), NONE);
    // It deletes one.
    talk.write(0xb002, "/readwrite/mcfg.tmp", b"CFG1");
    talk.open(0xb003, WRITE, "/readwrite/mcfg.tmp", &[("unlink", "1"), ("timeoutms", "500")]);
    assert_eq!(talk.refused(0xb001, READ, "/readwrite/mcfg.tmp", &[]), NONE);
    assert_eq!(talk.server.written()[..2], [0, 0]);
    // It wants none of a file's bytes.
    assert!(talk.open(0xb004, READ, "/readwrite/dhob.bin", &[("tsize", "0"), ("rsize", "0")]).ends_with(b"tsize\x00600\0rsize\x000\0"));
    talk.taken(0xb004, 0);
    assert_eq!((talk.next(), talk.next()), (Some((0xb004, vec![])), None));
    // A part from the middle.
    talk.open(0xb005, READ, "/readwrite/dhob.bin", &[("seek", "100"), ("rsize", "50")]);
    talk.taken(0xb005, 0);
    assert_eq!(talk.next().unwrap().1, factory[100..150]);
}

#[test]
fn files_of_the_factory() {
    let settings: Vec<u8> = (0..640).map(|i| 0x42 ^ (i * 3) as u8).collect();
    let mut talk = Talk::new(&[
        ("/readonly/vendor/fsg/tmo_usa_stock.mbn", &settings),
        ("/readonly/vendor/fsg/mcfg_hw/mbn_hw.dig", b"HW_DIGEST_TEST_0123456789ABCDEF!"),
        ("/readonly/vendor/fsg/mcfg_hw/mcfg_hw.mbn", b"MCFG_HW_TEST_PAYLOAD"),
        ("/readonly/vendor/fsg/mcfg_sw/mcfg_sw.mbn", b"MCFG_SW_PAYLOAD!"),
        ("/shared/cal.bin", b"SHARED_CAL_V1"),
    ]);
    assert!(talk.read(0xd001, "/readonly/vendor/fsg/tmo_usa_stock.mbn") == settings);
    assert_eq!(talk.read(0xd002, "/readonly/vendor/fsg/mcfg_hw/mbn_hw.dig"), b"HW_DIGEST_TEST_0123456789ABCDEF!");
    assert_eq!((talk.server.hits, talk.server.hit_mask), (2, 3));
    // The settings are looked for in many folders, and the names have too many "/".
    let hardware = "/readonly/vendor/fsg/mcfg_hw/generic/common/agatti/la/7+7_mode/sr_dsds/mcfg_hw.mbn";
    assert_eq!(talk.read(0xd003, hardware), b"MCFG_HW_TEST_PAYLOAD");
    let software = "/readonly/vendor/fsg///mcfg_sw/generic/na/tmo/commerci/mcfg_sw.mbn";
    assert_eq!(talk.read(0xd004, software), b"MCFG_SW_PAYLOAD!");
    assert_eq!(talk.read(0xd005, "/shared/cal.bin"), b"SHARED_CAL_V1");

    // Nobody writes them. What it did not get is shown, the end of a long name.
    assert_eq!(talk.refused(0xc001, WRITE, "/readonly/vendor/fsg/tmo_usa_stock.mbn", &[]), NEVER);
    assert_eq!(talk.refused(0xc001, WRITE, "/shared/cal.bin", &[]), NEVER);
    for path in ["/readwrite/missing_mot.txt", "/readwrite/missing_mot.txt", "/readonly/vendor/fsg///oem_hw.txt", "/readonly/vendor/fsg"] {
        assert_eq!(talk.refused(0xc002, READ, path, &[]), NONE);
    }
    assert_eq!(talk.refused(0xc003, READ, "/readonly/vendor/firmware_mnt/image/testpd.mbn", &[]), NONE);
    let missed = [
        ("/readonly/vendor/fsg/tmo_usa_stock.mbn", 1, 1, 2),
        ("/shared/cal.bin", 1, 1, 1),
        ("/readwrite/missing_mot.txt", 2, 0, 0),
        ("/readonly/vendor/fsg/oem_hw.txt", 1, 0, 2),
        ("/readonly/vendor/fsg", 1, 0, 2),
        ("...y/vendor/firmware_mnt/image/testpd.mbn", 1, 0, 2),
    ];
    let shown = talk.missed();
    assert_eq!(talk.page.miss_total.get(), 7);
    for (shown, (path, count, write, kind)) in shown.iter().zip(missed) {
        assert_eq!((shown.1, shown.2, shown.3), (count, write, kind), "{path}");
        assert!(shown.0 == path || shown.0.len() == 39 && path.ends_with(&shown.0[3..]), "{} {path}", shown.0);
    }
    assert_eq!(shown.len(), missed.len());
}

/// The reports that it writes are shown first, from where they tell of trouble.
#[test]
fn reports_that_the_modem_writes() {
    let mut talk = Talk::new(&[]);
    talk.write(1, "/readwrite/server_check.txt", b"hello");
    talk.write(2, "/readwrite/dhob_report.txt", b"==== MOTOROLA DHOB REPORT START 0123456789 ====\nstatus=1\nERR: blank dhob in trusted mode\n");
    talk.write(3, "/readwrite/simlock_report.txt", b"Simlock config is absent");
    let shown = talk.written();
    assert_eq!(shown.iter().map(|file| &file.0[..]).collect::<Vec<_>>(), ["dhob_report.txt", "simlock_report.txt", "server_check.txt", "dhob_report.txt+0"]);
    assert!(shown[0].2.contains("ERR: blank dhob") && shown[3].2.starts_with("==== MOTOROLA DHOB"));
    assert_eq!((&shown[1].2[..], shown[1].1, &shown[2].2[..]), ("Simlock config is absent", 24, "hello"));

    let mut talk = Talk::new(&[]);
    let long = "s_hob_phase_check header line 0000111122223333444455556666777788889999\nmid_pad_aaaaabbbbbcccccddddeeeeffff: ERR: HOB NV 91003 inactive mot_s_hob_amss.c endline\nmore_context_lines_to_exceed_two_hundred_bytes_TAIL_END_MARKER_99\n";
    talk.write(1, "/readwrite/hob_report.txt", long.as_bytes());
    let shown = talk.written();
    assert_eq!(shown.iter().map(|file| (&file.0[..], file.1 as usize)).collect::<Vec<_>>(), ["", "+0", "+tail"].map(|end| (["hob_report.txt", "hob_report.txt+0", "hob_report.txt+tail"].into_iter().find(|name| name[14..] == *end).unwrap(), long.len())));
    let parts = ["ERR: HOB NV 91003", "s_hob_phase_check header", "TAIL_END_MARKER_99"];
    assert!(shown.iter().zip(parts).all(|(file, part)| file.2.contains(part) && file.2.len() < 72));
}

fn four(value: u32) -> [u8; 4] {
    value.to_le_bytes()
}
#[test]
fn sectors_of_the_modems_file_systems() {
    let (window, first): (&'static [Shared<u8>], _) = (shared(&[0; 4096]), shared(&[7; 4096]));
    let factory: Vec<u8> = (0..1024).map(|i| (i / 512) as u8 + 1).collect();
    let files = [first, shared(&[8; 4096]), shared(&[9; 4096]), shared(&factory)];
    let mut storage = Storage::NONE;
    (storage.window, storage.files) = (window, files);
    let mut ask = |id: u16, values: &[(u8, &[u8])]| {
        let mut out = [0; 64];
        let bytes = storage.answer(&message(0, 1, id, values), &mut out).unwrap();
        let answer = out[..bytes].to_vec();
        let good = value(&answer, 2) == Some(&[0; 4]);
        (good, value(&answer, 0x10).map(|value| value.to_vec()), storage.diagnosis())
    };
    // It is the third, and is open now.
    assert_eq!(ask(1, &[(1, b"/boot/modem_fsc")]), (true, Some(four(3).to_vec()), 0x0344));
    assert_eq!(ask(4, &[(1, &four(3)), (2, &four(4096))]).1, Some((WINDOW as u64).to_le_bytes().to_vec()));
    assert!(!ask(4, &[(1, &four(3)), (2, &four(4097))]).0, "more than there is");
    // Two pieces: from the file into the window, and back.
    let pieces = |all: &[[u32; 3]]| [vec![all.len() as u8], all.concat().into_iter().flat_map(four).collect()].concat();
    assert!(ask(3, &[(1, &four(3)), (2, &[0]), (3, &pieces(&[[0, WINDOW, 1], [7, WINDOW + 1024, 1]]))]).0);
    assert_eq!([0, 511, 512, 1024, 1536].map(|at| window[at].get()), [9, 9, 0, 9, 0]);
    window[..512].iter().for_each(|byte| byte.set(5));
    assert!(ask(3, &[(1, &four(3)), (2, &[1]), (3, &pieces(&[[2, WINDOW, 1]]))]).0);
    assert_eq!([1023, 1024, 1535, 1536].map(|at| files[2][at].get()), [9, 5, 5, 9]);
    // None of them if one is not within the file or the window.
    for wrong in [[8, WINDOW, 1], [0, WINDOW + 4096, 1], [0, WINDOW - 512, 1], [u32::MAX, WINDOW, 1], [0, WINDOW, u32::MAX]] {
        assert!(!ask(3, &[(1, &four(3)), (2, &[1]), (3, &pieces(&[[0, WINDOW, 1], wrong]))]).0);
        assert_eq!(files[2][0].get(), 9);
    }
    // What the factory gave it is only read, with zeros behind its end.
    assert!(ask(1, &[(1, b"/boot/modem_fsg\0")]).0);
    assert!(ask(3, &[(1, &four(4)), (2, &[0]), (3, &pieces(&[[1, WINDOW, 2]]))]).0);
    assert_eq!([0, 511, 512, 1023].map(|at| window[at].get()), [2, 2, 0, 0]);
    assert!(!ask(3, &[(1, &four(4)), (2, &[1]), (3, &pieces(&[[0, WINDOW, 1]]))]).0);
    // Closed, it is not there any more.
    let (closed, _, shown) = ask(2, &[(1, &four(3))]);
    assert!(closed && shown & 0xff == 0x8c && !ask(3, &[(1, &four(3)), (2, &[0]), (3, &[0])]).0);
    assert!(!ask(1, &[(1, b"/boot/modem_fs9")]).0 && !ask(9, &[(1, &four(4))]).0);
}

#[test]
fn more_memory_for_the_modem_alone() {
    let mut memory = Memory::NONE;
    let mut ask = |id: u16, values: &[(u8, &[u8])]| {
        let mut out = [0; 64];
        let bytes = memory.answer(&message(0, 1, id, values), &mut out).unwrap();
        (value(&out[..bytes], 2).unwrap() == &GOOD.1[..], out[..bytes].to_vec())
    };
    let [size, given] = [ask(0x24, &[(1, &four(1)), (0x10, &four(0))]), ask(0x22, &[(1, &four(8192)), (2, &four(1)), (3, &four(0)), (4, &four(7))])];
    assert!(size.0 && value(&size.1, 0x10) == Some(&four(0x50_0000)));
    assert!(given.0 && value(&given.1, 0x10) == Some(&four(7)));
    assert_eq!(value(&given.1, 0x11).unwrap(), [&[1][..], &0xc600_0000u64.to_le_bytes(), &four(8192)].concat());
    // Not for its other programs, nor for its other processor.
    assert!(!ask(0x24, &[(1, &four(2)), (0x10, &four(0))]).0);
    assert!(!ask(0x22, &[(1, &four(4096)), (2, &four(1)), (3, &four(3)), (4, &four(99))]).0);
    assert!(!ask(0x22, &[(1, &four(0x50_0001)), (2, &four(1)), (3, &four(0)), (4, &four(9))]).0);
    assert_eq!((memory.others, memory.wanted, memory.diagnosis()), (2, 0x50_0001, 1 | 1 << 8 | 2 << 24));
}
