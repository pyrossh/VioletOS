//! The modem picks the settings of its radio by the phone's model, revision and region. Android's
//! kernel puts them into the shared memory before it starts the modem (mmi_info.ko), and so does
//! the loader, from what the bootloader says.
use super::bootconfig::settings;
use super::chosen::Chosen;
use super::console::line;
use super::device_tree::{number, text};
use super::machine::{barrier, get, put};
use super::smem::{locked, Fault, Heap, EVERYONE, MEMORY};

const ITEM: u32 = 134;
const SIZE: usize = 1024;

const REVISION: usize = 4;
/// The region as a number: many are none, and their number is 0.
const REGION_NUMBER: usize = 0x138;
/// Texts: where they are, and the room they have with a zero at the end.
type Text = (usize, usize);
const SERIAL: Text = (0x31, 64);
const CARRIER: Text = (0x72, 65);
const BASEBAND: Text = (0xb3, 97);
const DEVICE: Text = (0x114, 32);
const REGION: Text = (0x140, 33);

/// What becomes of it, for the log and USB: it is there; how the shared memory is made; it was
/// there before; and what is known of the phone.
const THERE: u32 = 1 << 0;
const HEAPS: u32 = 1 << 1;
const OLD: u32 = 1 << 2;
const AGAIN: u32 = 1 << 3;

pub struct Phone([u8; SIZE]);
impl Phone {
    /// From the device tree, and the boot configuration behind the ramdisk.
    pub fn of(chosen: &Chosen, configuration: Option<&[u8]>) -> Self {
        let mut phone = Phone([0; SIZE]);
        phone.set_word(0, 3);
        for (name, at) in [("linux,hwrev", REVISION), ("linux,seriallow", 8), ("linux,serialhigh", 12), ("mmi,powerup_reason", 0x13c)] {
            if let Some(v) = chosen.property(name).and_then(|v| number(v, 0, 1)) {
                phone.set_word(at, v as u32);
            }
        }
        // The later one counts.
        let sources = [chosen.property("bootargs"), chosen.property("bootconfig"), configuration, chosen.property("mmi,bootconfig")];
        for source in sources.into_iter().flatten() {
            settings(source, |name, value| {
                for (setting, field) in [("androidboot.serialno", SERIAL), ("androidboot.carrier", CARRIER), ("androidboot.baseband", BASEBAND), ("androidboot.device", DEVICE), ("androidboot.radio", REGION)] {
                    if name.is(setting) {
                        phone.set_text(field, value);
                    }
                }
            });
        }
        if let Some(name) = chosen.property("mmi,baseband").filter(|v| !text(v).is_empty()) {
            phone.set_text(BASEBAND, name);
        }
        let region = core::str::from_utf8(phone.region()).unwrap_or("");
        let digits = region.strip_prefix("0x").or(region.strip_prefix("0X")).unwrap_or(region);
        let number = u32::from_str_radix(digits, 16).unwrap_or(0);
        phone.set_word(REGION_NUMBER, number);
        phone
    }
    fn set_word(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn set_text(&mut self, (at, room): Text, value: &[u8]) {
        let field = &mut self.0[at..at + room];
        field.fill(0);
        field[..room - 1].iter_mut().zip(text(value)).for_each(|(to, from)| *to = *from);
    }
    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes([self.0[at], self.0[at + 1], self.0[at + 2], self.0[at + 3]])
    }
    fn text(&self, (at, room): Text) -> &[u8] {
        text(&self.0[at..at + room])
    }
    pub fn device(&self) -> &[u8] {
        self.text(DEVICE)
    }
    pub fn region(&self) -> &[u8] {
        self.text(REGION)
    }
    pub fn carrier(&self) -> &[u8] {
        self.text(CARRIER)
    }
    pub fn revision(&self) -> u32 {
        self.word(REVISION)
    }
    pub fn region_number(&self) -> u32 {
        self.word(REGION_NUMBER)
    }

    fn write(&self, at: usize) {
        (0..SIZE).step_by(4).for_each(|i| put(at + i, self.word(i)));
    }
    fn into_heap(&self) -> Result<(u32, u32), Fault> {
        let heap = Heap::open(|hosts| hosts == EVERYONE)?;
        match heap.find(ITEM)? {
            Some(item) if item.bytes < SIZE as u32 => Err(Fault::Size),
            Some(item) => {
                self.write(item.at);
                Ok((HEAPS | AGAIN, item.bytes))
            }
            None => heap.add(ITEM, SIZE as u32, |at| self.write(at)).map(|item| (HEAPS, item.bytes)),
        }
    }
    /// Before there were heaps, a table had a place for each number.
    fn into_table(&self) -> Result<(u32, u32), Fault> {
        const FREE: usize = MEMORY + 0xc4;
        const TABLE_END: u32 = 0xd0 + 512 * 16;
        const END: u32 = 0x1f_f000;
        const NEW: u32 = SIZE as u32;
        let entry = MEMORY + 0xd0 + 16 * ITEM as usize;
        let inside = |from: u32, bytes: u32| from >= TABLE_END && bytes <= END && from <= END - bytes;
        if get(entry) != 0 {
            let (from, bytes) = (get(entry + 4), get(entry + 8));
            if from % 4 != 0 || bytes < NEW || !inside(from, bytes) {
                return Err(Fault::Size);
            }
            self.write(MEMORY + from as usize);
            return Ok((OLD | AGAIN, bytes));
        }
        let (from, left) = (get(FREE), get(FREE + 4));
        if from % 8 != 0 || left < NEW || !inside(from, NEW) {
            return Err(Fault::Full);
        }
        self.write(MEMORY + from as usize);
        [(4, from), (8, NEW), (12, 0), (0, 1)].into_iter().for_each(|(at, v)| put(entry + at, v));
        put(FREE, from + NEW);
        put(FREE + 4, left - NEW);
        Ok((OLD, NEW))
    }
    /// Show it to the modem. How that went, in one word.
    pub fn publish(&self) -> u32 {
        let known = |text: &[u8]| !text.is_empty() as u32;
        let mut status = 1 << 4 | known(self.device()) << 5 | known(self.region()) << 6;
        if get(MEMORY + 0xc0) != 1 || get(MEMORY + 0xcc) != 0 {
            line("mmi_smem: uninit  ", status as u64);
            return status;
        }
        let version = get(MEMORY + 0x5c) >> 16;
        status |= (version & 0xff) << 8;
        let result = locked(|| match version {
            12 => self.into_heap(),
            11 => self.into_table(),
            _ => Err(Fault::Table),
        });
        barrier();
        let result = result.unwrap_or(Err(Fault::Locked));
        if let Ok((how, bytes)) = result {
            status |= THERE | how | bytes.min(0xffff) << 16;
        }
        line("mmi_smem: status  ", status as u64);
        match result {
            Ok(_) => {
                line("mmi_smem: hwrev   ", self.revision() as u64);
                line("mmi_smem: radio   ", self.region_number() as u64);
            }
            Err(fault) => line("mmi_smem: err     ", fault as u64),
        }
        status
    }
}
