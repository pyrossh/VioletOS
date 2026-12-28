//! The Moto G Play's Radio and the audio DSP (targets/moto-g-play-2024/dsp): what they say to each
//! other over their queues, the files the DSP's programs ask for, and the motion sensor's messages.

#[path = "../../../targets/moto-g-play-2024/dsp/mod.rs"]
mod dsp;
#[path = "../../../targets/moto-g-play-2024/wlan/handoff.rs"]
mod handoff;
#[path = "../../../targets/moto-g-play-2024/wlan/qmi.rs"]
mod qmi;
#[path = "../../../targets/moto-g-play-2024/queues.rs"]
mod queues;
#[path = "../../../targets/moto-g-play-2024/word.rs"]
mod shared;
#[allow(dead_code)]
#[path = "../../../targets/moto-g-play-2024/smem.rs"]
mod smem;
#[path = "../../../targets/moto-g-play-2024/text.rs"]
mod text;
#[path = "../../../targets/moto-g-play-2024/wcd937x.rs"]
mod wcd937x;
// Two parts of `dsp` by themselves.
#[path = "../../../targets/moto-g-play-2024/dsp/files.rs"]
mod files;
#[path = "../../../targets/moto-g-play-2024/dsp/fixed_files.rs"]
mod fixed_files;
#[allow(dead_code)]
#[path = "../../../targets/moto-g-play-2024/dsp/sensors.rs"]
mod sensors;
use files::Files;
use sensors::Sensor;
use shared::{characters, Shared};
use queues::*;

/// Radio's memory by its addresses, the sound chip, and a clock that every look moves on.
mod machine {
    use super::Shared;
    use std::cell::RefCell;
    use std::collections::HashMap;

    pub const QUEUES: usize = 0x4601_0000;
    pub const HANDOFF: usize = 0xc680_2000;
    pub const CONTROL: usize = 0x0c00_0000;
    pub const CALLS: usize = 0xc694_0000;
    const MEMORY: [(usize, usize); 4] = [(QUEUES, 0x1_0000), (HANDOFF, 0x1000), (CONTROL, 0x2000), (CALLS, 0x4_0000)];
    const CHIP: usize = 0x0a74_0000;
    pub struct State {
        memory: [&'static [u64]; 4],
        registers: HashMap<usize, u32>,
        pub chip: HashMap<u32, u32>,
        answer: u32,
        pub now: u64,
        pub rings: u32,
    }
    impl Default for State {
        fn default() -> Self {
            // Never freed: Radio keeps references to it for good.
            let memory = MEMORY.map(|(_, bytes)| &*vec![0u64; bytes / 8].leak());
            State { memory, registers: HashMap::new(), chip: HashMap::new(), answer: 0, now: 1 << 40, rings: 0 }
        }
    }
    thread_local!(pub static STATE: RefCell<State> = RefCell::default());

    fn place(at: usize) -> Option<*mut u8> {
        let i = MEMORY.iter().position(|(from, bytes)| (*from..from + bytes).contains(&at))?;
        Some(STATE.with_borrow(|s| s.memory[i].as_ptr() as *mut u8).wrapping_add(at - MEMORY[i].0))
    }
    pub fn get(at: usize) -> u32 {
        assert_eq!(at % 4, 0);
        if let Some(place) = place(at) {
            return unsafe { (place as *const u32).read_volatile() };
        }
        STATE.with_borrow(|s| match at {
            _ if at == CHIP + 0x30c => 1 << 16,
            _ if at == CHIP + 0x318 => s.answer,
            _ => s.registers.get(&at).copied().unwrap_or(0),
        })
    }
    pub fn put(at: usize, v: u32) {
        assert_eq!(at % 4, 0);
        if let Some(place) = place(at) {
            return unsafe { (place as *mut u32).write_volatile(v) };
        }
        STATE.with_borrow_mut(|s| {
            let register = v & 0xffff;
            match at {
                0x0f11_1008 => s.rings += 1,
                _ if at == CHIP + 0x304 => s.answer = (v >> 16 & 15) << 8 | s.chip.get(&register).copied().unwrap_or(0),
                _ if at == CHIP + 0x300 && v >> 20 & 15 == 15 => _ = s.registers.insert(CHIP + 0x104c, register >> 4 & 1),
                _ if at == CHIP + 0x300 => _ = s.chip.insert(register, v >> 24),
                _ => _ = s.registers.insert(at, v),
            }
        })
    }
    pub fn change(at: usize, mask: u32, v: u32) {
        put(at, get(at) & !mask | v & mask)
    }
    pub fn bytes(at: usize, count: usize) -> &'static [Shared<u8>] {
        assert!(count <= 0x4_0000);
        unsafe { core::slice::from_raw_parts(place(at).unwrap() as *const Shared<u8>, count) }
    }
    pub unsafe fn page<T>(at: usize) -> &'static T {
        unsafe { &*(place(at).unwrap() as *const T) }
    }
    pub fn barrier() {}
    pub fn frequency() -> u64 {
        19_200_000
    }
    pub fn ticks() -> u64 {
        STATE.with_borrow_mut(|s| {
            s.now += 20;
            s.now
        })
    }
    pub fn until(us: u64, mut so: impl FnMut() -> bool) -> bool {
        let good = (0..10).any(|_| so());
        STATE.with_borrow_mut(|s| s.now += if good { 0 } else { us * 19 });
        good
    }
    pub fn wait_us(us: u64) {
        until(us, || false);
    }
}
use machine::{get, put, CALLS, CONTROL, HANDOFF, QUEUES, STATE};

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<_> = text.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    digits.chunks(2).map(|d| u8::from_str_radix(std::str::from_utf8(d).unwrap(), 16).unwrap()).collect()
}
fn words(bytes: &[u8]) -> Vec<u32> {
    bytes.chunks(4).map(|b| b.iter().rev().fold(0, |word, b| word << 8 | *b as u32)).collect()
}

// ---- the motion sensor's messages ----

const SENSOR: Sensor = Sensor { low: 0x1111_2222_3333_4444, high: 0x5555_6666_7777_8888 };
const FROM_SENSOR: &str = "0a12 09 4444333322221111 11 8888777766665555";
/// 0, -0.5 and 9.80665 m/s², reliability 3, at time 20.
const READING: &str = "1221 0d01040000 11 1400000000000000 1a11 0d00000000 0d000000bf 0d0ae81c41 1003";
/// Something that is told, in QMI.
fn told(report: &[u8]) -> Vec<u8> {
    let mut out = [0; 512];
    let long = qmi::Writer::new(&mut out, qmi::INDICATION, 0, 0x21)
        .value(1, &1u64.to_le_bytes())
        .pieces(2, &[&(report.len() as u16).to_le_bytes(), report])
        .finish()
        .unwrap();
    out[..long].to_vec()
}

#[test]
fn the_sensor_is_found_among_others_and_tells_its_name() {
    let mut out = [0; 256];
    let long = sensors::find(&mut out, 7, b"accel").unwrap();
    assert_eq!(out[..12], hex("00 0700 2000") .into_iter().chain(((long - 7) as u16).to_le_bytes()).chain([1]).chain(((long - 10) as u16).to_le_bytes()).chain(((long - 12) as u16).to_le_bytes()).collect::<Vec<_>>());
    assert!(sensors::find(&mut out[..long - 1], 7, b"accel").is_none(), "no room");
    let answer = sensors::answer(&hex("02 0700 2000 1900 02 0400 00000000 10 0800 8877665544332211 11 0400 00000000")).unwrap();
    assert_eq!((answer.transaction, answer.error, answer.refusal), (7, 0, 0));

    let report = hex("0a12 09 abababababababab 11 abababababababab
        122b 0d00030000 11 0100000000000000 1a1b 0a05 616363656c 1212 09 1122334455667788 11 99aabbccddeeff01
        1210 0d01030000 11 0200000000000000 1a00");
    let packet = told(&report);
    assert_eq!(sensors::report(&packet), Ok(&report[..]));
    assert_eq!(sensors::found(&report, b"accel"), Ok(Sensor { low: 0x8877_6655_4433_2211, high: 0x01ff_eedd_ccbb_aa99 }));
    assert_eq!(sensors::found(&report, b"gyro"), Err(sensors::Error::OtherKind));

    let name = hex(&format!("{FROM_SENSOR} 1220 0d80000000 11 0500000000000000 1a10 0a0e 0800 120a 0a08 1206 73746b383300"));
    assert_eq!(&sensors::name(&name).unwrap()[..6], b"stk83\0");
}

#[test]
fn each_reading_is_taken_once_and_a_bad_report_changes_nothing() {
    use sensors::{Error::*, Readings};
    let good = hex(&format!("{FROM_SENSOR} 1210 0d00030000 11 0a00000000000000 1a00 {READING}"));
    let mut readings = Readings::of(SENSOR);
    for cut in 0..good.len() {
        assert!(readings.take(&good[..cut]).is_err(), "{cut} bytes");
    }
    let mut other = good.clone();
    other[3] ^= 1;
    assert_eq!(readings.take(&other), Err(OtherSensor));
    assert_eq!(readings.take(&[&good[..], &[0]].concat()), Err(Malformed));
    assert_eq!(readings.take(&good[20..]), Err(Malformed), "from no sensor");
    let reading = readings.take(&good).unwrap();
    assert_eq!((reading.xyz, reading.reliability, reading.time), ([0, -500_000, 9_806_650], 3, 20));
    assert_eq!(readings.take(&good), Err(Old));

    // One that is out of range, before or behind a good one.
    let ordinary = hex(READING);
    let mut endless = ordinary.clone();
    (endless[8], endless[21], endless[22]) = (21, 0x80, 0x7f);
    for both in [[&ordinary, &endless], [&endless, &ordinary]] {
        let mut readings = Readings::of(SENSOR);
        let report = [&hex(FROM_SENSOR), both[0], both[1]].map(|b| b.as_slice()).concat();
        assert_eq!(readings.take(&report).unwrap().time, 20);
    }
}

// ---- files ----

const FILES: u32 = 0x1001;
fn shared(bytes: &[u8]) -> Vec<Shared<u8>> {
    // SAFETY: a `Shared<u8>` is a byte.
    bytes.iter().map(|b| unsafe { std::mem::transmute(*b) }).collect()
}
/// What the DSP's programs send for a call: what they give, and how much room there is for each
/// piece of the answer.
fn call(what: u32, given: &[&[u8]], room: &[usize]) -> (u32, Vec<u8>) {
    let mut out = Vec::new();
    for piece in given {
        out.extend((piece.len() as u32).to_le_bytes());
        if !piece.is_empty() {
            out.resize(out.len().next_multiple_of(8), 0);
        }
        out.extend(*piece);
    }
    room.iter().for_each(|bytes| out.extend((*bytes as u32).to_le_bytes()));
    (what << 24 | (given.len() as u32) << 16 | (room.len() as u32) << 8, out)
}
fn ask(files: &mut Files, whom: u32, what: u32, given: &[&[u8]], room: &[usize]) -> Result<Vec<Vec<u8>>, u32> {
    let (call, bytes) = call(what, given, room);
    let out = shared(&[0xee; 8192]);
    let (error, used) = files.answer(whom, call, &shared(&bytes), &out);
    if error != 0 {
        return Err(error);
    }
    let (mut at, mut pieces) = (0, Vec::new());
    for bytes in room {
        let long = u32::from_le_bytes([0, 1, 2, 3].map(|i| out[at + i].get()));
        assert_eq!(long as usize, *bytes);
        at += 4;
        if *bytes != 0 {
            at = at.next_multiple_of(8);
        }
        pieces.push(out[at..at + bytes].iter().map(Shared::get).collect());
        at += bytes;
    }
    assert_eq!(at, used as usize);
    Ok(pieces)
}
fn le(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}
fn open(files: &mut Files, path: &str, mode: &str) -> Result<u32, u32> {
    let [path, mode] = [path, mode].map(|text| format!("{text}\0").into_bytes());
    ask(files, FILES, 0, &[&le(&[path.len() as u32, mode.len() as u32]), &path, &mode], &[4]).map(|out| words(&out[0])[0])
}
fn write(files: &mut Files, file: u32, bytes: &[u8]) -> Result<u32, u32> {
    ask(files, FILES, 5, &[&le(&[file, bytes.len() as u32]), bytes], &[8]).map(|out| words(&out[0])[0])
}
fn read(files: &mut Files, file: u32, bytes: usize) -> (Vec<u8>, bool) {
    let out = ask(files, FILES, 4, &[&le(&[file, bytes as u32])], &[8, bytes]).unwrap();
    let count = words(&out[0]);
    (out[1][..count[0] as usize].to_vec(), count[1] != 0)
}
fn close(files: &mut Files, file: u32) {
    ask(files, FILES, 3, &[&le(&[file])], &[]).unwrap();
}
fn rename(files: &mut Files, from: &str, to: &str) -> Result<(), u32> {
    let [from, to] = [from, to].map(|text| format!("{text}\0").into_bytes());
    ask(files, FILES, 31, &[&le(&[33, from.len() as u32, to.len() as u32]), &from, &to], &[]).map(|_| ())
}
fn names(files: &mut Files, folder: &str) -> Vec<String> {
    let folder = format!("{folder}\0").into_bytes();
    let listing = ask(files, FILES, 26, &[&le(&[folder.len() as u32]), &folder], &[8]).unwrap().remove(0);
    let mut names = Vec::new();
    loop {
        let entry = ask(files, FILES, 28, &[&listing], &[264]).unwrap().remove(0);
        if words(&entry[260..]) != [0] {
            break;
        }
        names.push(entry[4..].iter().take_while(|c| **c != 0).map(|c| *c as char).collect());
    }
    ask(files, FILES, 27, &[&listing], &[]).unwrap();
    names
}
fn disk() -> Box<Files<'static>> {
    let mut files = Box::new(Files::NONE);
    files.start(shared(&[0; files::MEMORY_BYTES]).leak().first_chunk().unwrap());
    files
}

#[test]
fn the_dsps_programs_find_the_sensors_settings() {
    let files = &mut *disk();
    let library = |name: &[u8]| {
        let head = le(&[name.len() as u32, 255]);
        call(0, &[&head, name], &[8, 255]).1.len()
    };
    assert_eq!(library(b"apps_std\0"), 41, "as a phone's DSP sends it");
    let mut library = |name: &[u8]| words(&ask(files, 0, 0, &[&le(&[name.len() as u32, 255]), name], &[8, 255]).unwrap()[0]);
    assert_eq!(library(b"apps_std\0"), [FILES, 0]);
    let none = library(b"nope_mod\0");
    assert!(none[0] == 0 && none[1] != 0);
    ask(files, 0, 1, &[&le(&[FILES, 64])], &[4, 64]).unwrap();

    let file = open(files, "/vendor/etc/sensors/./sns_reg_config", "r").unwrap();
    assert_eq!(ask(files, FILES, 10, &[&le(&[file])], &[8]).unwrap()[0], 599u64.to_le_bytes());
    let line = ask(files, FILES, 20, &[&le(&[file, 64])], &[4, 64]).unwrap();
    assert!(line[0] == [0; 4] && line[1].starts_with(b"version=11\n\0"));
    ask(files, FILES, 9, &[&le(&[file, 0, 0])], &[]).unwrap();
    let (all, ended) = read(files, file, 1024);
    assert!(all.len() == 599 && all.starts_with(b"version=11") && ended);
    assert_eq!(write(files, file, b"x"), Err(13), "it is part of the image");
    close(files, file);
    assert_eq!(ask(files, FILES, 4, &[&le(&[file, 8])], &[8, 8]), Err(9), "it is closed");

    let path = b"/vendor/etc/sensors/config/stk83xx_0.json\0";
    assert_eq!(ask(files, FILES, 22, &[&le(&[path.len() as u32]), path], &[1]).unwrap()[0], [1]);
    let about = ask(files, FILES, 31, &[&le(&[31, path.len() as u32]), path], &[96]).unwrap();
    assert_eq!(about[0][40..48], 2868u64.to_le_bytes());
    let names = names(files, "/vendor/etc/sensors/config");
    assert!(names.len() >= 44 && ["bengal_default_sensors.json", "stk83xx_0.json"].iter().all(|n| names.iter().any(|name| name == n)));

    let setting = b"ADSP_LIBRARY_PATH\0";
    let value = ask(files, FILES, 16, &[&le(&[setting.len() as u32, 128]), setting], &[4, 128]).unwrap();
    assert!(String::from_utf8_lossy(&value[1]).contains("/vendor/etc/sensors/config"));
    let name = b"stk83xx_0.json\0";
    ask(files, FILES, 19, &[&le(&[setting.len() as u32, 2, name.len() as u32, 2]), setting, b";\0", name, b"r\0"], &[4]).unwrap();
}

#[test]
fn what_the_dsps_programs_write_stays_until_the_disk_is_full() {
    let files = &mut *disk();
    const FOLDER: &str = "/mnt/vendor/persist/sensors/registry/registry";
    let path = |name: &str| format!("{FOLDER}/{name}");
    let mut long = vec![b'A'; 2500];
    long[2499] = b'Z';
    let file = open(files, &path("temp.json"), "w").unwrap();
    assert_eq!(write(files, file, &long), Ok(2500));
    close(files, file);
    rename(files, &path("temp.json"), &path("sensors_list.txt")).unwrap();
    let file = open(files, &path("sensors_list.txt"), "r").unwrap();
    assert_eq!(read(files, file, 2500).0, long);
    close(files, file);
    for i in 0..120 {
        let file = open(files, &path(&format!("tmp_{i}")), "w").unwrap();
        assert_eq!(write(files, file, &[i; 16]), Ok(16));
        close(files, file);
        rename(files, &path(&format!("tmp_{i}")), &path(&format!("grp_{i}"))).unwrap();
    }
    assert_eq!(names(files, FOLDER).iter().filter(|name| *name != "." && *name != "..").count(), 121);
    let delete = |files: &mut Files, name: &str| {
        let name = format!("{}\0", path(name)).into_bytes();
        ask(files, FILES, 24, &[&le(&[name.len() as u32]), &name], &[]).unwrap();
    };
    (0..60).for_each(|i| delete(files, &format!("grp_{i}")));
    assert_eq!(names(files, FOLDER).iter().filter(|name| *name != "." && *name != "..").count(), 61);

    let file = open(files, &path("everything"), "w").unwrap();
    let written = (0..).take_while(|_| write(files, file, &[7; 4000]) == Ok(4000)).count();
    assert!((38..48).contains(&written), "{written} pieces of 4000 bytes");
    assert_eq!(write(files, file, &[7; 4000]), Err(28));
    close(files, file);
    delete(files, "everything");
    let file = open(files, &path("another"), "w").unwrap();
    assert_eq!(write(files, file, &long), Ok(2500), "there is room again");
}

#[test]
fn a_call_that_claims_more_than_there_is_gets_nothing() {
    let files = &mut *disk();
    let given = shared(&le(&[8, 0, 1, 0xffff_fff8]));
    let out = shared(&[0xee; 64]);
    for call in [0x0401_0200, 0x0402_0200, 0x04ff_ff00, 0x0400_0100] {
        for long in 0..given.len() {
            assert_ne!(files.answer(FILES, call, &given[..long], &out).0, 0);
        }
    }
    let huge = shared(&le(&[0xffff_fff8]));
    assert_eq!(files.answer(FILES, 0x0400_0100, &huge, &out), (14, 0));
    assert!(out[16..].iter().all(|b| b.get() == 0xee));
}

// ---- the DSP itself ----

const PLACES: usize = QUEUES;
const TO_DSP: usize = QUEUES + 0x1000;
const FROM_DSP: usize = QUEUES + 0x6000;
const QUEUE: u32 = 16384;
const SOUND: u32 = 9;
const MESSAGES: u32 = 17;
const REMOTE: u32 = 21;
const MEMORY: u32 = 0x1234_5678;

/// The DSP, as the loader left it, and Radio's side.
struct Phone {
    radio: Box<dsp::Dsp>,
    page: &'static handoff::Handoff,
}
fn phone() -> Phone {
    STATE.with_borrow_mut(|s| *s = Default::default());
    let page: &handoff::Handoff = unsafe { machine::page(HANDOFF) };
    let dsp = &page.dsp;
    dsp.places.set(PLACES as u64);
    for (queue, at) in [(&dsp.send, TO_DSP), (&dsp.receive, FROM_DSP)] {
        queue.at.set(at as u64);
        queue.bytes.set(QUEUE);
    }
    // Close to the queues' ends, so that messages go around them.
    [0, 4, 8, 12].iter().for_each(|i| put(PLACES + i, QUEUE - 64));
    dsp.channel.set(SOUND);
    dsp.sound.set(MEMORY);
    dsp.offers.set(4);
    (0..4).for_each(|i| dsp.offer[i].set(100 + i as u32));
    dsp.questions.set(MESSAGES);
    dsp.requests.set(REMOTE);
    page.dsp_ready.set(handoff::DSP_READY);
    Phone { radio: Box::new(dsp::Dsp::new(Box::leak(Box::new(dsp::Room::NONE)))), page }
}
impl Phone {
    /// One turn of Radio's, and what it sent: what, channel, value and the rest.
    fn turn(&mut self) -> Vec<(u32, u32, u32, Vec<u32>)> {
        self.radio.poll(self.page, |_| true);
        let mut sent = Vec::new();
        let (mut at, end) = (get(PLACES), get(PLACES + 4));
        while at != end {
            let word = |i: u32| get(TO_DSP + ((at + 4 * i) % QUEUE) as usize);
            let (what, value) = (word(0) & 0xffff, word(1));
            let bytes = match what {
                OPEN => value.next_multiple_of(8),
                OFFERS => 8 * value,
                DATA => 8 + word(2).next_multiple_of(8),
                _ => 0,
            };
            sent.push((what, word(0) >> 16, value, (2..2 + bytes / 4).map(word).collect()));
            at = (at + 8 + bytes) % QUEUE;
        }
        put(PLACES, at);
        sent
    }
    fn say(&self, what: u32, channel: u32, value: u32, body: &[u32]) {
        let mut at = get(PLACES + 12);
        for word in [channel << 16 | what, value].iter().chain(body).chain(if body.len() % 2 == 1 { &[0][..] } else { &[] }) {
            put(FROM_DSP + at as usize, *word);
            at = (at + 4) % QUEUE;
        }
        put(PLACES + 12, at);
    }
    fn data(&self, channel: u32, message: &[u32]) {
        self.say(DATA, channel, 1, &[&[4 * message.len() as u32, 0], message].concat());
    }
    /// The messages Radio sent on one of its channels.
    fn sent(&mut self, channel: u32) -> Vec<Vec<u32>> {
        let sent = self.turn().into_iter().filter(|m| m.0 == DATA && m.1 == channel);
        sent.map(|m| m.3[2..2 + m.3[0] as usize / 4].to_vec()).collect()
    }
    /// The word of the page that Radio shares with Audio.
    fn audio(&self, word: usize) -> u32 {
        get(CONTROL + 4 * word)
    }
    fn set_audio(&self, word: usize, value: u32) {
        put(CONTROL + 4 * word, value);
    }
    /// Channels for messages and calls are open, with room for some.
    fn open(&mut self) {
        let sent = self.turn();
        let opened: Vec<_> = sent.iter().filter(|m| m.0 == OPEN).map(|m| (m.1, m.2)).collect();
        assert_eq!(opened, [(2, 7), (3, 22)]);
        for (ours, theirs) in opened.iter().map(|m| m.0).zip([MESSAGES, REMOTE]) {
            self.say(OPENED, ours, 0, &[]);
            self.say(OFFERS, theirs, 3, &[1024, 1, 1024, 2, 1024, 3]);
        }
    }
    fn later(&self, ms: u64) {
        STATE.with_borrow_mut(|s| s.now += ms * 19_200);
    }
}
/// The DSP's word that a block was played.
fn played(number: u32) -> [u32; 14] {
    let place = 0x1000_0000 + (number - 1) % 8 * 4096;
    [0, 0, 0, 0, number, 0x0500_1004, place, 1, MEMORY, 0, 0, 0, 0, 0]
}

#[test]
fn blocks_are_played_three_at_a_time_and_one_after_the_other() {
    let mut phone = phone();
    (0..5).for_each(|block| {
        phone.set_audio(32 + block, 1024 - block as u32);
        phone.set_audio(40 + block, 100 + block as u32);
    });
    phone.set_audio(1, 5);
    let told = phone.sent(1);
    assert_eq!(told.iter().map(|m| (m[4], m[5], m[6], m[9])).collect::<Vec<_>>(), [
        (1, 0x0400_100a, 0x1000_0000, 4096),
        (2, 0x0400_100a, 0x1000_1000, 4092),
        (3, 0x0400_100a, 0x1000_2000, 4088),
    ]);
    phone.data(SOUND, &played(1));
    assert_eq!(phone.sent(1).iter().map(|m| m[4]).collect::<Vec<_>>(), [4]);
    assert_eq!((phone.audio(2), phone.page.audio_frames.get(), phone.page.audio_peak.get()), (1, 1024, 100));
    // It has no more room; it is asked once, and nothing else happens until it has.
    phone.data(SOUND, &played(2));
    assert!(phone.turn().iter().any(|m| (m.0, m.1, m.2) == (ASK_OFFER, 1, 72)));
    assert!(phone.turn().is_empty());
    phone.say(DONE_AGAIN, SOUND, 100, &[]);
    assert_eq!(phone.sent(1).iter().map(|m| m[4]).collect::<Vec<_>>(), [5]);
    // Audio takes the rest back; what the DSP was told already plays on.
    phone.set_audio(1, 8);
    phone.set_audio(8, 8);
    (3..=5).for_each(|number| phone.data(SOUND, &played(number)));
    phone.say(DONE_AGAIN, SOUND, 101, &[]);
    assert!(phone.sent(1).is_empty());
    assert_eq!((phone.audio(2), phone.audio(3)), (8, 0));
}

#[test]
fn sound_ends_for_good_when_the_dsp_forgets_or_says_nonsense() {
    let wrong: [fn(&mut Phone); 4] = [
        |phone| phone.later(2100),
        |phone| {
            let mut other = played(1);
            other[6] += 4096;
            phone.data(SOUND, &other);
        },
        |phone| phone.say(3, SOUND, 0, &[]),
        |_| put(PLACES + 12, 4),
    ];
    for wrong in wrong {
        let mut phone = phone();
        phone.set_audio(32, 1024);
        phone.set_audio(1, 1);
        assert_eq!(phone.sent(1).len(), 1);
        wrong(&mut phone);
        phone.turn();
        assert_eq!((phone.audio(3), phone.page.audio_errors.get()), (1, 1));
        phone.data(SOUND, &played(1));
        assert!(phone.turn().is_empty());
        assert_eq!(phone.audio(2), 0);
    }
}

#[test]
fn the_microphone_runs_while_audio_listens() {
    let mut phone = phone();
    let answer = |phone: &Phone, m: &[u32], error| phone.data(SOUND, &[0, 0, 0, 0, m[4], 0x0200_1005, m[5], error]);
    phone.set_audio(17, 1);
    let start = phone.sent(1);
    assert_eq!(start[0][5], 0x0100_1002);
    assert_eq!(get(0x0a62_0400) & 0x30, 0x20, "it is on, and not muted");
    answer(&phone, &start[0], 0);
    for block in 0..2 {
        let fill = phone.sent(1).remove(0);
        assert_eq!((fill[5], fill[6]), (0x0400_100b, 0x1001_0000 + 2048 * block));
        let mut filled = vec![0, 0, 0, 0, fill[4], 0x0500_1005, 0, fill[6], 1, MEMORY, 640];
        filled.resize(20, 0);
        phone.data(SOUND, &filled);
        (100..104).for_each(|offer| phone.say(DONE_AGAIN, SOUND, offer, &[]));
    }
    // Both blocks are full until Audio took one.
    assert!(phone.sent(1).is_empty());
    assert_eq!((phone.audio(18), phone.audio(20), phone.audio(21), phone.page.mic_frames.get()), (2, 320, 320, 640));
    phone.set_audio(17, 0);
    let stop = phone.sent(1);
    assert_eq!(stop[0][5], 0x0100_1003);
    answer(&phone, &stop[0], 0);
    phone.turn();
    assert_eq!(get(0x0a62_0400) & 0x30, 0x10, "it is off");
    // The next use fails: it is not tried again for that one.
    phone.set_audio(17, 2);
    let prepare = phone.sent(1);
    assert_eq!(prepare[0][5], 0x0100_1001);
    answer(&phone, &prepare[0], 5);
    assert!(phone.sent(1).is_empty() && phone.sent(1).is_empty());
    assert_eq!(phone.page.mic_error.get(), 0x105);
}

#[test]
fn headphones_go_on_when_they_are_plugged_in() {
    let mut phone = phone();
    phone.page.codec_ready.set(3);
    phone.set_audio(15, 1);
    STATE.with_borrow_mut(|s| s.chip.insert(0x3019, 0x10));
    phone.turn();
    assert_eq!((phone.audio(14), phone.page.headphone_on.get()), (0x110, 0));
    STATE.with_borrow_mut(|s| s.chip.insert(0x3019, 0));
    phone.turn();
    assert_eq!(phone.page.headphone_on.get(), 0, "the chip is asked five times a second");
    phone.later(250);
    phone.turn();
    assert_eq!((phone.audio(14), phone.page.headphone_on.get()), (0x100, 1));
    let amplifiers = || STATE.with_borrow(|s| s.chip[&0x3009] & 0xc0);
    assert_eq!(amplifiers(), 0xc0);
    phone.set_audio(15, 0);
    phone.turn();
    assert_eq!((phone.page.headphone_on.get(), amplifiers()), (0, 0));
}

#[test]
fn the_motion_sensor_comes_up_with_its_files() {
    let mut phone = phone();
    phone.open();
    let to_service = |m: &Vec<u32>| m[1] == 1 && (m[6], m[7]) == (5, 0x33);
    let hello = phone.turn();
    let at = |page: u32| CALLS + page as usize;
    let call = |phone: &mut Phone, sent: Vec<Vec<u32>>, error: u32| {
        let m = sent.last().expect("a call").clone();
        phone.say(DONE_AGAIN, REMOTE, 1, &[]);
        (1..=3).for_each(|n| phone.say(DONE_AGAIN, REMOTE, n, &[]));
        phone.data(REMOTE, &[m[2], 0, error, 0]);
        (m[2] >> 6, m[6] - 0x8000_0000)
    };
    let pick = |sent: &[(u32, u32, u32, Vec<u32>)], channel: u32| -> Vec<Vec<u32>> {
        sent.iter().filter(|m| m.0 == DATA && m.1 == channel).map(|m| m.3[2..2 + m.3[0] as usize / 4].to_vec()).collect()
    };
    assert_eq!(pick(&hello, 2)[0][..2], [1, 2]);
    assert_eq!(call(&mut phone, pick(&hello, 3), 0), (1, 0), "attach");
    let sent = phone.sent(3);
    assert_eq!(call(&mut phone, sent, 0).0, 2, "listen");
    // The DSP offers its services. Nobody is asked for the sensor before that has its files.
    let service = |number: u32, port: u32| [1, 4, 5, 0xffff_fffe, 0, 20, 1, 0xffff_fffe, 4, number, 1, 5, port];
    phone.data(MESSAGES, &service(48, 0x11));
    phone.data(MESSAGES, &service(400, 0x33));
    let sent = phone.turn();
    assert!(!pick(&sent, 2).iter().any(to_service));
    let calls = pick(&sent, 3);
    assert_eq!(calls.iter().map(|m| m[2] >> 6).collect::<Vec<_>>(), [4, 3], "open the library, and the first request");
    // Page of the first: its third piece is where the library's number goes.
    let library = get(at(0x5000) + 32) - 0x8000_0000;
    put(at(library), 77);
    put(at(library) + 4, 0);
    // The first request: the size of a file that nobody opened.
    let (what, request) = self::call(10, &[&le(&[1])], &[8]);
    machine::bytes(at(0xa000), request.len()).iter().zip(&request).for_each(|(to, b)| to.set(*b));
    let place = at(get(at(0x2000) + 32) - 0x8000_0000);
    [55, FILES, what, request.len() as u32].iter().enumerate().for_each(|(i, word)| put(place + 4 * i, *word));
    (1..=3).for_each(|n| phone.say(DONE_AGAIN, REMOTE, n, &[]));
    phone.data(REMOTE, &[calls[0][2], 0, 0, 0]);
    phone.data(REMOTE, &[calls[1][2], 0, 0, 0]);
    let sent = phone.sent(3);
    assert_eq!(sent.iter().map(|m| (m[2] >> 6, m[4])).collect::<Vec<_>>(), [(5, 77), (3, 3)]);
    let result = at(get(at(0x2000)) - 0x8000_0000);
    assert_eq!([0, 4].map(|i| get(result + i)), [55, 9], "the file was not open");
    // The library runs: now the sensor is asked for.
    phone.data(REMOTE, &[sent[0][2], 0, 0, 0]);
    let mut find = phone.sent(2);
    find.retain(to_service);
    assert_eq!((find.len(), find[0][3]), (1, 0x5001));
    let from_service = |port: u32, packet: &[u8]| [&[1, 1, 5, 0x33, 1, packet.len() as u32, 1, port], &words(packet)[..]].concat();
    let found = hex("0a12 09 abababababababab 11 abababababababab 122b 0d00030000 11 0100000000000000 1a1b 0a05 616363656c 1212 09 4444333322221111 11 8888777766665555");
    phone.data(MESSAGES, &from_service(0x5001, &told(&found)));
    let sent = phone.sent(2);
    // The message wanted a word that more can come; and the sensor is asked for readings and name.
    assert_eq!(sent.iter().map(|m| (m[1], m[3])).collect::<Vec<_>>()[0], (7, 0x5001));
    (1..=3).for_each(|n| phone.say(DONE_AGAIN, MESSAGES, n, &[]));
    let rest = [sent, phone.sent(2)].concat();
    assert!([0x5003, 0x5004].iter().all(|port| rest.iter().any(|m| to_service(m) && m[3] == *port)), "{rest:x?}");
    phone.data(MESSAGES, &from_service(0x5003, &told(&hex(&format!("{FROM_SENSOR} {READING}")))));
    phone.turn();
    let motion = |word: usize| get(CONTROL + 0x1000 + 4 * word);
    assert_eq!([0, 1, 2, 3].map(motion), [0x4343_4156, 1, 0x403, 1]);
    assert_eq!([4, 5, 6].map(|i| motion(i) as i32), [0, -500_000, 9_806_650]);
    assert_eq!([8, 9, 10].map(motion), [48 << 16 | 0x11, 400 << 16 | 0x33, 0], "its services");
}

#[test]
fn a_radio_that_was_started_again_leaves_the_dsp_alone() {
    let mut phone = phone();
    phone.page.dsp_ready.set(0);
    phone.set_audio(1, 1);
    assert!(phone.turn().is_empty());
    assert_eq!((STATE.with_borrow(|s| s.rings), get(CONTROL + 0x1000)), (0, 0));
}
