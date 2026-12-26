//! Packages.tla against the supervisor's own C (parse and update_catalog, supervisor.c here),
//! the package verifier (verify.rs) and the banks on the disk (catalog_volume.rs).
use crate::boot::{p256, sha, sign};
use crate::journal::crc32;
use crate::value::{s, t, Value};
use crate::Row;
use std::cell::RefCell;
use std::collections::HashMap;

#[path = "../../../system/package-manager/catalog_volume.rs"]
mod catalog_volume;
#[path = "../../../system/package-manager/verify.rs"]
mod verify;
use catalog_volume::BANK;
use verify::{Cache, Floors, Trial, KEYS, TARGET};

type Sector = [u8; 512];
/// The sectors of a bank that are used here: the descriptor and the data. The model's first
/// piece of data is the first sector of it, its second the rest.
const SPAN: usize = 8;

// ---- The packages of Packages.tla, and a catalog of them ----

/// The parts every catalog must have besides the display, at their only version.
const FIXED: [(u32, u32); 3] = [(1, 1), (3, 1), (4, 1)];
const DISPLAY: u32 = 5;
const AUDIO: u32 = 22;
fn package(id: u32, version: u32) -> Vec<u8> {
    let size = 200u32;
    let image: Vec<u8> = (0..size).map(|i| (i * 7 + id * 31 + version) as u8).collect();
    // One page of code, of which the package leaves the zeros at the end out.
    let code = 0x1000 | ((4096 - size) & !7) << 20;
    let abi = 0x6400_0000 | if id == 3 { 2 } else { 1 };
    let mut p: Vec<u8> = [u32::from_le_bytes(*b"VPK2"), abi, id, code, size, crc32(&image)].iter().flat_map(|w| w.to_le_bytes()).collect();
    p.extend(image);
    p.extend([u32::from_le_bytes(*b"VSG1"), KEYS[0].0, version, TARGET].iter().flat_map(|w| w.to_le_bytes()));
    let signature = sign(&KEYS[0].1, &sha(&p));
    // The model's version 9 is signed by nobody.
    p.extend(if version == 9 { [1; 64] } else { signature });
    p
}
fn named(name: &str) -> (u32, u32) {
    let (part, version) = name.split_at(name.len() - 1);
    (if part == "display" { DISPLAY } else { AUDIO }, version.parse().unwrap())
}
fn factory() -> Vec<u8> {
    let mut all: Vec<_> = FIXED.to_vec();
    all.extend([(DISPLAY, 2), (AUDIO, 2)]);
    let body: Vec<u8> = all.iter().flat_map(|p| package(p.0, p.1)).collect();
    let mut c: Vec<u8> = [u32::from_le_bytes(*b"VCT1"), body.len() as u32, all.len() as u32, crc32(&body)].iter().flat_map(|w| w.to_le_bytes()).collect();
    c.extend(body);
    c
}
/// What a catalog holds, as the model sees it: its packages byte for byte, and its floor record.
fn contents(c: &[u8]) -> Value {
    let word = |at: usize| u32::from_le_bytes(c[at..at + 4].try_into().unwrap());
    let body = &c[16..];
    assert_eq!((&c[..4], word(4) as usize, word(12)), (&b"VCT1"[..], body.len(), crc32(body)));
    let (mut at, mut found) = (0, HashMap::new());
    for _ in 0..word(8) {
        let id = u32::from_le_bytes(body[at + 8..at + 12].try_into().unwrap());
        let version = u32::from_le_bytes(body[at + 232..at + 236].try_into().unwrap());
        let whole = package(id, version);
        assert!(body[at..].starts_with(&whole), "package {id} is changed");
        assert!(found.insert(id, version).is_none());
        at += whole.len().next_multiple_of(4);
    }
    for (id, version) in FIXED {
        assert_eq!(found.remove(&id), Some(version));
    }
    let record = &body[at..];
    let floor = |id| if record.is_empty() { 0 } else { verify::record_floor(record, id).expect("a floor record") };
    assert!((1..32).all(|id| id == DISPLAY || id == AUDIO || floor(id) == 0));
    let mut name = |part: &str, id| found.remove(&id).map_or(s("none"), |v| s(&format!("{part}{v}")));
    let v = t([name("display", DISPLAY), name("audio", AUDIO), Value::Int(floor(DISPLAY).into()), Value::Int(floor(AUDIO).into())]);
    assert!(found.is_empty());
    v
}
fn nothing() -> Value {
    t([s("none"), s("none"), Value::Int(0), Value::Int(0)])
}

// ---- The disk of the phone that the code works on now ----

#[derive(Clone)]
struct Banks {
    now: [[Sector; SPAN]; 2],
    /// What each sector written since the last flush held before.
    loose: Vec<(usize, usize, Sector)>,
    /// The writes and flushes; None is a flush.
    log: Vec<Option<(usize, usize)>>,
    works_for: usize,
}
struct Decisions {
    floors: Floors,
    trial: Trial,
}
thread_local! {
    static BANKS: RefCell<Banks> = const { RefCell::new(Banks { now: [[[0; 512]; SPAN]; 2], loose: vec![], log: vec![], works_for: usize::MAX }) };
    static SAYS: RefCell<Decisions> = const { RefCell::new(Decisions { floors: Floors::new(), trial: Trial::new() }) };
    static CACHE: RefCell<Cache> = const { RefCell::new(Cache::new()) };
}
fn banks<T>(f: impl FnOnce(&mut Banks) -> T) -> T {
    BANKS.with_borrow_mut(f)
}
fn says<T>(f: impl FnOnce(&mut Decisions) -> T) -> T {
    SAYS.with_borrow_mut(f)
}
pub struct Disk {
    pub sectors: usize,
}
impl Disk {
    fn open() -> Option<Self> {
        Some(Disk { sectors: 2 * BANK })
    }
    fn read(&mut self, i: usize) -> Result<Sector, ()> {
        Ok(banks(|b| b.now[i / BANK][i % BANK]))
    }
    fn write(&mut self, i: usize, sector: &mut Sector) -> Result<(), ()> {
        banks(|b| {
            b.works_for = b.works_for.checked_sub(1).ok_or(())?;
            let (bank, k) = (i / BANK, i % BANK);
            b.loose.push((bank, k, b.now[bank][k]));
            b.log.push(Some((bank, k)));
            b.now[bank][k] = *sector;
            Ok(())
        })
    }
    fn flush(&mut self) -> Result<(), ()> {
        banks(|b| {
            b.works_for = b.works_for.checked_sub(1).ok_or(())?;
            b.log.push(None);
            b.loose.clear();
            Ok(())
        })
    }
    fn commit(&mut self, i: usize, sector: &mut Sector) -> Result<(), ()> {
        self.write(i, sector)?;
        self.flush()
    }
}

// ---- What the supervisor's C calls ----

extern "C" {
    static mut builtin_catalog: [u8; 1 << 14];
    static mut supervisor_catalog: [u8; 1 << 14];
    static mut supervisor_inbox: [u8; 1 << 14];
    fn supervisor_start() -> u32;
    fn supervisor_resume(bank: u32) -> bool;
    fn supervisor_update(id: u32, remove: bool) -> bool;
    fn volume_reject(bank: u32) -> bool;
}
fn put(to: *mut [u8; 1 << 14], bytes: &[u8]) {
    // SAFETY: the C side's own buffers, on the one thread that uses them.
    unsafe { (&mut *to)[..bytes.len()].copy_from_slice(bytes) }
}
/// verify.rs exports these for the one phone it runs on; here every phone has its own.
mod calls {
    use super::*;
    unsafe fn bytes<'a>(p: *const u8, len: u32) -> &'a [u8] {
        std::slice::from_raw_parts(p, len as usize)
    }
    #[no_mangle]
    unsafe extern "C" fn phone_verify(p: *const u8, limit: u32) -> u32 {
        CACHE.with_borrow_mut(|cache| verify::check(bytes(p, limit.min(4096)), TARGET, KEYS, sha, p256, cache).unwrap_or(0))
    }
    #[no_mangle]
    extern "C" fn phone_floor_factory(id: u32, version: u32) {
        says(|d| d.floors.factory(id, version))
    }
    #[no_mangle]
    extern "C" fn phone_floor_begin() {
        says(|d| d.floors.begin())
    }
    #[no_mangle]
    extern "C" fn phone_floor_ran(id: u32, version: u32) {
        says(|d| d.floors.ran(id, version))
    }
    #[no_mangle]
    extern "C" fn phone_floor_boots(id: u32, version: u32) -> bool {
        says(|d| d.floors.boots(id, version))
    }
    #[no_mangle]
    extern "C" fn phone_floor_installs(id: u32, version: u32) -> bool {
        says(|d| d.floors.installs(id, version))
    }
    #[no_mangle]
    unsafe extern "C" fn phone_floor_record_floor(record: *const u8, len: u32, id: u32) -> u32 {
        verify::record_floor(bytes(record, len), id).unwrap_or(u32::MAX)
    }
    #[no_mangle]
    unsafe extern "C" fn phone_floor_load(record: *const u8, len: u32) {
        says(|d| d.floors.load(bytes(record, len)))
    }
    #[no_mangle]
    unsafe extern "C" fn phone_floor_record(out: *mut u8, room: u32, id: u32, version: u32) -> u32 {
        says(|d| d.floors.record(std::slice::from_raw_parts_mut(out, room as usize), id, version) as u32)
    }
    #[no_mangle]
    extern "C" fn phone_trial_installed() {
        says(|d| d.trial.installed())
    }
    #[no_mangle]
    extern "C" fn phone_trial_on() -> bool {
        says(|d| d.trial.on())
    }
    // verify.rs's own exports are not called, but they are linked.
    #[no_mangle]
    unsafe extern "C" fn package_sha256(data: *const u8, len: usize, out: *mut u8) {
        out.copy_from(sha(bytes(data, len as u32)).as_ptr(), 32)
    }
    #[no_mangle]
    unsafe extern "C" fn package_p256_verify(key: *const u8, hash: *const u8, signature: *const u8) -> i32 {
        p256(&*key.cast(), &*hash.cast(), &*signature.cast()) as i32
    }
}

// ---- A phone ----

struct Phone {
    banks: Banks,
    says: Decisions,
    on: bool,
    /// The catalog that runs, and the bank it is from; empty when nothing runs.
    run: Vec<u8>,
    from: u32,
    crashes: u32,
}
impl Phone {
    fn copy(&self) -> Phone {
        const { assert!(!std::mem::needs_drop::<Decisions>()) };
        // SAFETY: plain data (nothing to drop), and the copy is a phone of its own.
        Phone { says: unsafe { std::ptr::read(&self.says) }, banks: self.banks.clone(), run: self.run.clone(), ..*self }
    }
    /// Run `f` with this phone's disk and memory as the ones the code sees.
    fn with<T>(&mut self, f: impl FnOnce(&mut Phone) -> T) -> T {
        BANKS.set(self.banks.clone());
        SAYS.with_borrow_mut(|d| std::mem::swap(d, &mut self.says));
        let out = f(self);
        SAYS.with_borrow_mut(|d| std::mem::swap(d, &mut self.says));
        self.banks = BANKS.with_borrow(Banks::clone);
        out
    }
    /// supervisor.c's restart: everything starts again from what is on the disk.
    fn start(&mut self) {
        // SAFETY: the C side works on its own buffers and calls back into `calls` and `Disk`.
        self.from = unsafe { supervisor_start() };
        assert!(self.from <= 2, "the boot image's catalog is refused");
        self.on = true;
        self.run = if self.from == 0 { factory() } else { running() };
    }
    fn power_on(&mut self) {
        (self.says, self.crashes) = (Decisions { floors: Floors::new(), trial: Trial::new() }, 0);
        self.with(Phone::start);
    }
    fn power_off(&mut self) {
        (self.on, self.from, self.crashes) = (false, 0, 0);
        self.run.clear();
        self.says = Decisions { floors: Floors::new(), trial: Trial::new() };
    }
    /// Make a request, or let the event happen: the answer.
    fn ask(&mut self, ask: &Value) -> &'static str {
        self.banks.log.clear();
        self.with(|p| {
            put(&raw mut supervisor_catalog, &p.run);
            // SAFETY: as in `start`.
            assert!(unsafe { supervisor_resume(p.from) }, "what runs is refused");
            let mut change = |id, remove| {
                if unsafe { supervisor_update(id, remove) } {
                    p.start();
                    "ok"
                } else {
                    "no"
                }
            };
            match ask.at(0).str() {
                "Install" => {
                    let (id, version) = named(ask.at(1).str());
                    put(&raw mut supervisor_inbox, &package(id, version));
                    change(id, false)
                }
                "Remove" => change(if ask.at(1).str() == "display" { DISPLAY } else { AUDIO }, true),
                // The rest is supervisor.c's main loop, written out: a fault, and a healthy period.
                "Crash" => {
                    if p.from != 0 && says(|d| d.trial.fault_rejects()) {
                        assert!(unsafe { volume_reject(p.from) } || banks(|b| b.works_for) == 0);
                    }
                    p.crashes += 1;
                    if p.crashes >= 5 {
                        (p.from, p.crashes) = (0, 0);
                        p.run.clear();
                        says(|d| d.trial = Trial::new());
                        "stops"
                    } else {
                        p.start();
                        "again"
                    }
                }
                "Well" => {
                    p.crashes = 0;
                    says(|d| {
                        d.trial.healthy();
                        d.floors.confirm();
                    });
                    "ok"
                }
                other => panic!("what is {other}?"),
            }
        })
    }
    fn memory(&mut self) -> Value {
        let run = if self.run.is_empty() { nothing() } else { contents(&self.run) };
        t([Value::Bool(self.on), run, Value::Int(self.from.into()), Value::Bool(self.says.trial.on()), Value::Int(self.crashes.into())])
    }
}
/// The catalog in the C side's buffer.
fn running() -> Vec<u8> {
    // SAFETY: as in `put`.
    let c = unsafe { &*(&raw const supervisor_catalog) };
    c[..16 + u32::from_le_bytes(c[4..8].try_into().unwrap()) as usize].to_vec()
}

/// Every catalog the code has written, by what the model calls it.
type Known = HashMap<Value, Vec<u8>>;

/// The request's writes as the model names them; the catalog it wrote becomes known.
fn effects(b: &Banks, known: &mut Known) -> Vec<Value> {
    let mut fx: Vec<Value> = vec![];
    let word = |x: &Sector, at: usize| u32::from_le_bytes(x[at..at + 4].try_into().unwrap());
    for (n, e) in b.log.iter().enumerate() {
        match *e {
            None => fx.push(t([s("flush")])),
            Some((bank, 0)) => {
                let d = &b.now[bank][0];
                let of = if *d == [0; 512] { nothing() } else { contents(&data(b, bank)) };
                fx.push(t([s("put"), Value::Int(bank as i64 + 1), Value::Int(3), Value::Int(word(d, 4).into()), of]));
            }
            Some((bank, k)) => {
                let c = data(b, bank);
                let of = contents(&c);
                known.insert(of.clone(), c);
                if k <= 2 {
                    fx.push(t([s("put"), Value::Int(bank as i64 + 1), Value::Int(k as i64), of]));
                } else {
                    assert!(b.log[n - 1] == Some((bank, k - 1)), "the data is written in order");
                }
            }
        }
    }
    fx
}
/// The catalog in a bank's data, as long as it says it is.
fn data(b: &Banks, bank: usize) -> Vec<u8> {
    let all: Vec<u8> = b.now[bank][1..].concat();
    all[..16 + u32::from_le_bytes(all[4..8].try_into().unwrap()) as usize].to_vec()
}
/// Is this what the model says is on the disk?
fn holds(now: &[[Sector; SPAN]; 2], wanted: &[Value], known: &Known) -> bool {
    (0..2).all(|bank| {
        let [one, two, generation, of] = wanted[bank].list() else { panic!("{:?}", wanted[bank]) };
        let piece = |v: &Value, from: usize, to: usize| {
            if *v == nothing() {
                return (from..to).all(|k| now[bank][k] == [0; 512]);
            }
            let c = &known[v];
            c.chunks(512).enumerate().skip(from - 1).take(to - from).all(|(n, chunk)| now[bank][n + 1][..chunk.len()] == *chunk)
        };
        let d = &now[bank][0];
        let word = |at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap());
        // (erased, or not all of it was written)
        let descriptor = if generation.int() == 0 {
            word(16) != crc32(&d[..16])
        } else {
            let c = &known[of];
            (word(4), word(8) as usize, word(12)) == (generation.int() as u32, c.len(), crc32(c))
        };
        descriptor && piece(one, 1, 2) && piece(two, 2, SPAN)
    })
}
/// The power went: each sector written since the last flush keeps what it held or has what was
/// written, and one of these ways must leave what the model says.
fn cut(p: &mut Phone, wanted: &[Value], known: &Known, why: &Value) {
    let loose = std::mem::take(&mut p.banks.loose);
    // Sector by sector within a piece would be more ways; the checksum refuses all of those.
    // The descriptor may also be left with its first half written only.
    let groups: Vec<Vec<&(usize, usize, Sector)>> = [0..1, 1..2, 2..SPAN].iter().map(|r| loose.iter().filter(|l| r.contains(&l.1)).collect()).collect();
    for undo in 0..16 {
        let mut now = p.banks.now;
        if undo >= 8 {
            for (bank, k, before) in &groups[0] {
                now[*bank][*k][8..].copy_from_slice(&before[8..]);
            }
        }
        for (g, group) in groups.iter().enumerate() {
            if undo >> g & 1 != 0 && (g != 0 || undo < 8) {
                for (bank, k, before) in group.iter().rev() {
                    now[*bank][*k] = *before;
                }
            }
        }
        if holds(&now, wanted, known) {
            p.banks.now = now;
            p.power_off();
            return;
        }
    }
    panic!("{why:?}: the writes {:?} cannot leave {wanted:?}", p.banks.log);
}

pub fn play(rows: &[Row]) -> usize {
    put(&raw mut builtin_catalog, &factory());
    let mut known = Known::from([(contents(&factory()), factory())]);
    let mut phones: Vec<Phone> = Vec::with_capacity(rows.len());
    let mut requests = 0;
    for row in rows {
        let (disk, memory) = (&row.state[..2], &row.state[2]);
        let mut phone = match &row.from {
            None => Phone {
                banks: Banks { now: [[[0; 512]; SPAN]; 2], loose: vec![], log: vec![], works_for: usize::MAX },
                says: Decisions { floors: Floors::new(), trial: Trial::new() },
                on: false,
                run: vec![],
                from: 0,
                crashes: 0,
            },
            Some((before, step)) => {
                let mut p = phones[*before].copy();
                match step.at(0).str() {
                    "power on" => p.power_on(),
                    "power cut" => cut(&mut p, disk, &known, step),
                    "power cut in" => {
                        // The disk stops taking writes after the model's first n: the data's second
                        // piece is several sectors.
                        let n = step.at(3).int() as usize;
                        let mut whole = p.copy();
                        whole.ask(step.at(1));
                        let pieces = whole.banks.log.iter().scan(0, |seen, e| {
                            *seen += e.is_none_or(|(_, k)| k <= 2) as usize;
                            Some(*seen)
                        });
                        p.banks.works_for = pieces.take_while(|seen| *seen <= n).count();
                        p.ask(step.at(1));
                        p.banks.works_for = usize::MAX;
                        cut(&mut p, disk, &known, step);
                    }
                    _ => {
                        p.ask(step);
                    }
                }
                p
            }
        };
        assert!(holds(&phone.banks.now, disk, &known), "the disk is not {disk:?} after {:?}", row.from);
        assert_eq!(phone.memory(), *memory, "after {:?}", row.from);
        for does in &row.does {
            let [ask, fx, out, then] = does.list() else { panic!("{does:?}") };
            let mut p = phone.copy();
            let answer = p.ask(ask);
            let real = effects(&p.banks, &mut known);
            assert_eq!((answer, &real[..]), (out.str(), fx.list()), "{ask:?} after {:?}", row.from);
            assert_eq!(p.memory(), *then, "{ask:?} after {:?}", row.from);
            requests += 1;
        }
        phones.push(phone);
    }
    requests
}
