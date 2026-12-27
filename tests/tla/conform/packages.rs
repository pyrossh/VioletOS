//! Packages.tla against the supervisor's rules for packages and catalogs (catalog.rs), the
//! package verifier (verify.rs) and the banks on the disk (catalog_volume.rs).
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
use catalog_volume::{BANK, LIMIT};
use verify::{catalog, Cache, Floors, Trial, KEYS, TARGET};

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

// ---- What the supervisor does (supervisor.rs calls the same functions) ----

const BOARD: catalog::Board = catalog::Board { moto: false, wlan_loader: false, bluetooth: true, touch_assets: None };
fn signed(p: &[u8]) -> bool {
    CACHE.with_borrow_mut(|cache| verify::check(p, TARGET, KEYS, sha, p256, cache).is_ok())
}
extern "C" {
    fn volume_load(to: *mut u8) -> u32;
    fn volume_commit(catalog: *const u8, length: u32, active: u32) -> bool;
    fn volume_reject(bank: u32) -> bool;
}
fn reads<'a>(c: &'a [u8], is_factory: bool, d: &mut Decisions) -> Option<catalog::Catalog<'a>> {
    catalog::parse(c, is_factory, &BOARD, &mut d.floors, &mut signed)
}
/// A generation begins (build_group and wire, in short): the boot image's catalog, then the
/// installed one over it if there is one that may start. Answers that catalog and its bank.
fn begin(d: &mut Decisions) -> (Vec<u8>, u32) {
    let own = factory();
    let own_catalog = reads(&own, true, d).expect("the boot image's catalog is refused");
    let mut installed = vec![0; LIMIT];
    // SAFETY: LIMIT is the most a bank holds.
    let bank = unsafe { volume_load(installed.as_mut_ptr()) };
    if let Some(c) = (bank != 0).then(|| reads(&installed, false, d)).flatten() {
        c.begin(&mut d.floors);
        installed.truncate(16 + u32::from_le_bytes(installed[4..8].try_into().unwrap()) as usize);
        return (installed, bank);
    }
    own_catalog.begin(&mut d.floors);
    (own, 0)
}
/// An install or a removal while the catalog `run`, of this bank, runs.
fn update(run: &[u8], bank: u32, id: u32, new: Option<&[u8]>, d: &mut Decisions) -> bool {
    let now = reads(run, bank == 0, d).expect("what runs is refused").packages;
    let mut out = vec![0; LIMIT];
    // SAFETY: the catalog is `c`, whole.
    catalog::update(&now, id, new, &BOARD, &d.floors, &mut d.trial, &mut signed, &mut out, &mut |c| unsafe { volume_commit(c.as_ptr(), c.len() as u32, bank) })
}
/// verify.rs's own exports are not called, but they are linked.
mod calls {
    use super::*;
    #[no_mangle]
    unsafe extern "C" fn package_sha256(data: *const u8, len: usize, out: *mut u8) {
        out.copy_from(sha(std::slice::from_raw_parts(data, len)).as_ptr(), 32)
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
    /// supervisor.rs's restart: everything starts again from what is on the disk.
    fn start(&mut self) {
        (self.run, self.from) = says(begin);
        self.on = true;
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
            let mut change = |id, new: Option<&[u8]>| {
                if says(|d| update(&p.run, p.from, id, new, d)) {
                    p.start();
                    "ok"
                } else {
                    "no"
                }
            };
            match ask.at(0).str() {
                "Install" => {
                    let (id, version) = named(ask.at(1).str());
                    change(id, Some(&package(id, version)))
                }
                "Remove" => change(if ask.at(1).str() == "display" { DISPLAY } else { AUDIO }, None),
                // The rest is supervisor.rs's main loop, written out: a fault, and a healthy period.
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
