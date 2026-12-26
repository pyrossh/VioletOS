//! Vault.tla against services/storage/crypt/keys.rs.
use crate::blockdev::{BlockDev, SECTOR};
use crate::crypt::{self, Error, NewPin, PinSecret, RootKey, Throttle};
use crate::value::{s, t, Value};
use crate::Row;

type Sector = [u8; SECTOR];
const SECTORS: usize = 16;

/// A disk that keeps what was written since the last flush apart, and can stop working.
#[derive(Clone)]
struct Disk {
    safe: [Sector; SECTORS],
    /// A copy of the key block of which only the first half was written when the power went.
    torn: [bool; 2],
    loose: Vec<(usize, Sector)>,
    log: Vec<Value>,
    works_for: usize,
}
impl Disk {
    fn read_now(&self, at: usize) -> Sector {
        self.loose.iter().rev().find(|w| w.0 == at).map_or(self.safe[at], |w| w.1)
    }
    /// A copy of the key block, as the model sees it.
    fn copy(&self, at: usize) -> Value {
        if self.torn[at] { block(&[0; SECTOR]) } else { block(&self.read_now(at)) }
    }
    fn step(&mut self) -> Result<(), ()> {
        self.works_for = self.works_for.checked_sub(1).ok_or(())?;
        Ok(())
    }
}
impl BlockDev for Disk {
    fn sectors(&self) -> u64 {
        SECTORS as u64
    }
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), ()> {
        buf.copy_from_slice(&self.read_now(lba as usize));
        Ok(())
    }
    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), ()> {
        self.step()?;
        let sector: Sector = buf.try_into().unwrap();
        if lba < 2 {
            self.torn[lba as usize] = false;
            self.log.push(t([s("write"), Value::Int(lba as i64), block(&sector)]));
        } else {
            assert!(sector == [0; SECTOR], "only zeros go into the reserved sectors");
        }
        self.loose.push((lba as usize, sector));
        Ok(())
    }
    fn flush(&mut self) -> Result<(), ()> {
        self.step()?;
        self.log.push(t([s("flush")]));
        for (at, sector) in std::mem::take(&mut self.loose) {
            self.safe[at] = sector;
        }
        Ok(())
    }
}

/// A copy of the key block as the model sees it, by the layout keys.rs documents. The salts say
/// which passcode and which volume key it was made with (`run`); that it opens with them is
/// checked by the requests.
fn block(sector: &Sector) -> Value {
    if *sector == [0; SECTOR] {
        return t([Value::Int(0), Value::Int(0), s("none"), Value::Int(0), Value::Bool(false)]);
    }
    let word = |at: usize| u32::from_le_bytes(sector[at..at + 4].try_into().unwrap());
    let code = if word(20) & 1 == 0 { "none".to_string() } else { String::from(sector[32] as char) };
    t([Value::Int(word(8).into()), Value::Int(word(16).into()), s(&code), Value::Int(sector[48].into()), Value::Bool(word(28) & 1 != 0)])
}

/// The key block's code on a phone: the disk, and what Storage remembers.
struct Phone {
    disk: Disk,
    throttle: Throttle,
    now: u64,
}
impl Phone {
    fn copy(&self) -> Phone {
        const { assert!(!std::mem::needs_drop::<Throttle>()) };
        // SAFETY: plain data (nothing to drop), and the copy is a phone of its own.
        Phone { disk: self.disk.clone(), throttle: unsafe { std::ptr::read(&self.throttle) }, now: self.now }
    }
}
fn root() -> RootKey {
    RootKey::new(&[7; 32])
}
fn secret(code: &str) -> Option<PinSecret> {
    (code != "none").then(|| PinSecret::new(&[code.as_bytes()[0]; 32]))
}
/// 32 bytes of volume key and 16 of salt for the model's key `k`.
fn entropy(k: u8) -> [u8; 48] {
    std::array::from_fn(|i| if i < 32 { k.wrapping_mul(37).wrapping_add(i as u8) } else { k })
}

/// Make a request: its answer, and the volume key it gave.
fn run(p: &mut Phone, ask: &Value) -> (&'static str, Option<[u8; 32]>) {
    p.disk.log.clear();
    let now = p.now;
    let newest = p.disk.read_now((p.disk.copy(1).at(0).int() > p.disk.copy(0).at(0).int()) as usize);
    let r = match ask.at(0).str() {
        "Unlock" => crypt::unlock(&mut p.disk, &root(), secret(ask.at(1).str()).as_ref(), &mut p.throttle, now).map(|k| Some(*k.expose())),
        "SetCode" => {
            let new = secret(ask.at(2).str());
            let pin = new.as_ref().map(|secret| NewPin { secret, salt: [ask.at(2).str().as_bytes()[0]; 16], iterations: 100_000, alnum: false });
            crypt::set_pin(&mut p.disk, &root(), secret(ask.at(1).str()).as_ref(), pin.as_ref(), &[newest[48]; 16], &mut p.throttle, now).map(|()| None)
        }
        "SetUsb" => crypt::set_access(&mut p.disk, &root(), ask.at(1).bool()).map(|()| None),
        "Format" => crypt::format(&mut p.disk, &root(), &mut entropy(if newest[48] == 1 { 2 } else { 1 })).map(|k| Some(*k.expose())),
        "Rest" => {
            // Exactly the wait there is: one second less is not enough.
            let wait = waits(p).expect("something is waited for");
            p.now += wait;
            let mut early = p.copy();
            early.now -= 1;
            assert_eq!((waits(&early), waits(p)), (Some(1), None));
            p.disk.log.clear();
            return ("ok", None);
        }
        other => panic!("what is {other}?"),
    };
    match r {
        Ok(key) => ("ok", key),
        // (blank, unless a first or new volume was cut short there: mount.rs makes both again)
        Err(Error::Blank | Error::Damaged) => ("blank", None),
        Err(Error::PinNeeded) => ("needed", None),
        Err(Error::WrongPin { .. }) => ("wrong", None),
        Err(Error::Wait { .. }) => ("wait", None),
        Err(Error::Io) => ("io", None),
        Err(e) => panic!("{ask:?}: {e:?}"),
    }
}
/// The seconds until a passcode is looked at.
fn waits(p: &Phone) -> Option<u64> {
    let mut p = p.copy();
    match crypt::unlock(&mut p.disk, &root(), secret("?").as_ref(), &mut p.throttle, p.now) {
        Err(Error::Wait { secs }) => Some(secs),
        _ => None,
    }
}
/// How long the documentation says that is after `wrong` wrong passcodes: 30 s, doubling to an hour.
fn schedule(wrong: i64) -> u64 {
    if wrong < 5 { 0 } else { (30 << (wrong - 5).min(7)).min(3600) }
}

/// The power went after the first `n` of the model's effects `fx`: the disk that the model says
/// was left must be one that the real writes can leave.
fn cut(p: &Phone, log: usize, wanted: &Value, why: &Value) -> Disk {
    // Every write since the last flush may have reached the disk, or not, or in part; a later one to a sector replaces the earlier.
    let mut disk = p.disk.clone();
    disk.log.truncate(log);
    let loose = std::mem::take(&mut disk.loose);
    for ways in 0..3usize.pow(loose.len() as u32) {
        let mut left = disk.clone();
        for (i, (at, sector)) in loose.iter().enumerate() {
            let (way, was) = (ways / 3usize.pow(i as u32) % 3, left.safe[*at]);
            if way != 0 {
                left.safe[*at] = *sector;
            }
            // The end of what a copy's seal covers, and the seal, are still the old ones.
            if way == 2 && *at < 2 && *sector != [0; SECTOR] {
                left.safe[*at][100..].copy_from_slice(&was[100..]);
                left.torn[*at] = true;
            }
        }
        if t([left.copy(0), left.copy(1)]) == *wanted {
            return left;
        }
    }
    panic!("{why:?}: the writes {:?} cannot leave {wanted:?}", disk.log);
}

pub fn play(rows: &[Row]) -> usize {
    let mut phones: Vec<Phone> = Vec::with_capacity(rows.len());
    let mut requests = 0;
    for row in rows {
        let [disk, on, key, wait] = &row.state[..] else { panic!("a state of the vault: {:?}", row.state) };
        let mut phone = match &row.from {
            None => Phone { disk: Disk { safe: [[0; SECTOR]; SECTORS], torn: [false; 2], loose: vec![], log: vec![], works_for: usize::MAX }, throttle: Throttle::new(), now: 0 },
            Some((before, step)) => {
                let mut p = phones[*before].copy();
                match step.at(0).str() {
                    "power on" => p = Phone { disk: p.disk, throttle: Throttle::new(), now: 100 },
                    "done" => {
                        run(&mut p, step.at(1));
                    }
                    "power cut" => p.disk = cut(&p, 0, disk, step),
                    "power cut in" => {
                        // The first effects of the request, without the check, which is not on the disk.
                        let ask = step.at(1);
                        let does = rows[*before].does.iter().find(|d| d.at(0) == ask).unwrap();
                        let n = step.at(3).int() as usize;
                        let writes = does.at(1).list()[..n].iter().filter(|e| e.at(0).str() != "check").count();
                        // The reserved sectors are zeroed with the second copy, before the flush.
                        p.disk.works_for = if ask.at(0).str() == "Format" && writes >= 2 { writes + 6 } else { writes };
                        run(&mut p, ask);
                        p.disk.works_for = usize::MAX;
                        p.disk = cut(&p, writes, disk, step);
                    }
                    other => panic!("what is {other}?"),
                }
                p
            }
        };
        phone.disk.log.clear();
        assert_eq!(t([phone.disk.copy(0), phone.disk.copy(1)]), *disk, "after {:?}", row.from);
        if on.bool() && wait.int() > 0 {
            assert_eq!(waits(&phone), Some(schedule(wait.int())), "after {:?}", row.from);
        }
        for does in &row.does {
            let [ask, fx, out, gives] = does.list() else { panic!("{does:?}") };
            let mut p = phone.copy();
            let (answer, got) = run(&mut p, ask);
            let real: Vec<Value> = p.disk.log.clone();
            let writes: Vec<Value> = fx.list().iter().filter(|e| e.at(0).str() != "check").cloned().collect();
            assert_eq!((answer, &real), (out.str(), &writes), "{ask:?} after {:?}", row.from);
            if let Some(got) = got {
                assert_eq!(got[..], entropy(gives.int() as u8)[..32], "{ask:?} gives the key of the data");
            }
            // Nobody learns whether a passcode is right before the disk has counted it: with a
            // disk that stops working at any write before the check, there is no answer.
            if let Some(check) = fx.list().iter().position(|e| e.at(0).str() == "check") {
                for works_for in 0..check {
                    let mut p = phone.copy();
                    p.disk.works_for = works_for;
                    assert_eq!(run(&mut p, ask).0, "io", "{ask:?} with a disk that stops after {works_for} writes, after {:?}", row.from);
                }
            }
            requests += 1;
        }
        let _ = key;
        phones.push(phone);
    }
    requests
}
