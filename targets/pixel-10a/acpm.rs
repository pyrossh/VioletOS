//! Messages to the phone's power controller, a processor of its own ("ACPM") that owns the power
//! chips. Two rings of short messages in its SRAM, and a doorbell; used by the loader alone, for
//! the two supplies of the touchscreen and for the time.

use super::regs::Regs;

pub const SRAM: u32 = 0x1570_0000;
pub const SRAM_BYTES: u32 = 0x5_8000;
/// The firmware's table of channels, and the words in it: where the channels are, how many.
const TABLE: u32 = SRAM + 0xa000;
const TABLE_CHANNELS: u32 = 2;
const TABLE_COUNT: u32 = 6;
/// One channel: 18 words, every address in them an offset into the SRAM.
const CHANNEL_BYTES: u32 = 72;
const DOORBELL: u32 = 0x1511_0040;

/// The channel of the power chips, and the first of them (S2MPG14). Its registers are numbered
/// with their page in the high byte: 1 the supplies, 2 the clock.
pub const PMIC: u32 = 2;
const CHIP: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The table in the SRAM does not look like one.
    Table,
    /// No room in the ring, or no answer in time.
    Silent,
    /// The power chip's own error.
    Refused(u8),
}

/// A ring of messages: whose turn it is to read (rear) and to write (front).
#[derive(Clone, Copy)]
struct Ring {
    rear: u32,
    front: u32,
    base: u32,
}

pub struct Channel {
    n: u32,
    to: Ring,
    from: Ring,
    len: u32,
    message: u32,
    sequence: u32,
}

const WORDS: usize = 4;

impl Channel {
    /// Find channel `n` in the firmware's table; nothing is written.
    pub fn open(r: &mut impl Regs, n: u32) -> Result<Channel, Error> {
        let table = r.r32(TABLE + 4 * TABLE_CHANNELS);
        let count = r.r32(TABLE + 4 * TABLE_COUNT);
        if n >= count || count > 64 || table % 4 != 0 || table as u64 + (count * CHANNEL_BYTES) as u64 > SRAM_BYTES as u64 {
            return Err(Error::Table);
        }
        let mut word = |i: u32| r.r32(SRAM + table + n * CHANNEL_BYTES + 4 * i);
        let to = Ring { rear: word(4), front: word(5), base: word(6) };
        let from = Ring { rear: word(10), front: word(11), base: word(12) };
        let (len, message) = (word(13), word(14));
        let sane = (2..=64).contains(&len)
            && (4 * WORDS as u32..=256).contains(&message)
            && message % 4 == 0
            && [to, from].iter().all(|q| {
                q.rear % 4 == 0 && q.front % 4 == 0 && q.base % 4 == 0 && q.rear < SRAM_BYTES && q.front < SRAM_BYTES
                    && q.base as u64 + (len * message) as u64 <= SRAM_BYTES as u64
            });
        if !sane {
            return Err(Error::Table);
        }
        Ok(Channel { n, to, from, len, message, sequence: 0 })
    }

    /// Send one message and wait for its answer, at most 100 ms.
    fn ask(&mut self, r: &mut impl Regs, mut m: [u32; WORDS]) -> Result<[u32; WORDS], Error> {
        // What was left unread is not an answer to this.
        let newest = r.r32(SRAM + self.from.front);
        r.w32(SRAM + self.from.rear, newest);
        self.sequence = self.sequence % 63 + 1;
        m[0] = m[0] & !(0x3f << 16) | self.sequence << 16;
        let front = r.r32(SRAM + self.to.front);
        if front >= self.len {
            return Err(Error::Table);
        }
        let next = (front + 1) % self.len;
        r.until(SRAM + self.to.rear, 10, 10_000, |rear| rear != next).ok_or(Error::Silent)?;
        for (i, w) in m.iter().enumerate() {
            r.w32(SRAM + self.to.base + front * self.message + 4 * i as u32, *w);
        }
        for i in WORDS as u32..self.message / 4 {
            r.w32(SRAM + self.to.base + front * self.message + 4 * i, 0);
        }
        r.w32(SRAM + self.to.front, next);
        r.w32(DOORBELL, 1 << self.n);
        let mut waited = 0;
        loop {
            let mut rear = r.r32(SRAM + self.from.rear);
            let front = r.r32(SRAM + self.from.front);
            if rear >= self.len || front >= self.len {
                return Err(Error::Table);
            }
            while rear != front {
                let at = SRAM + self.from.base + rear * self.message;
                let answer = core::array::from_fn(|i| r.r32(at + 4 * i as u32));
                rear = (rear + 1) % self.len;
                r.w32(SRAM + self.from.rear, rear);
                if answer[0] >> 16 & 0x3f == self.sequence {
                    return Ok(answer);
                }
            }
            if waited >= 100_000 {
                return Err(Error::Silent);
            }
            r.us(20);
            waited += 20;
        }
    }

    fn pmic(&mut self, r: &mut impl Regs, reg: u16, command: u32) -> Result<u8, Error> {
        let answer = self.ask(r, [CHIP << 12 | reg as u32, command, 0, 0])?;
        match (answer[1] >> 24) as u8 {
            0 => Ok((answer[1] >> 8) as u8),
            e => Err(Error::Refused(e)),
        }
    }
    /// A register of the first power chip.
    pub fn read(&mut self, r: &mut impl Regs, reg: u16) -> Result<u8, Error> {
        self.pmic(r, reg, 0)
    }
    /// Change the bits of `mask` in it.
    pub fn update(&mut self, r: &mut impl Regs, reg: u16, mask: u8, value: u8) -> Result<(), Error> {
        self.pmic(r, reg, 2 | (value as u32) << 8 | (mask as u32) << 16).map(|_| ())
    }
}

/// One supply of the first power chip: its register holds the voltage (bits 5:0, 25 mV a step
/// from `from_mv`) and the switch (bit 7).
#[derive(Clone, Copy, Debug)]
pub struct Supply {
    pub reg: u16,
    pub from_mv: u32,
    /// The voltage the phone's device tree asks for.
    pub mv: u32,
}

const ON: u8 = 1 << 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupplyError {
    Message(Error),
    /// Set to this many millivolts, not to what the part needs: it stays as it is.
    Voltage(u32),
}

impl Supply {
    /// Switch the supply on. The voltage is only ever read: a supply set to another one is left
    /// alone, so that a mistake here cannot put a wrong voltage on a chip.
    pub fn on(&self, r: &mut impl Regs, chip: &mut Channel) -> Result<(), SupplyError> {
        let read = |r: &mut _, chip: &mut Channel| chip.read(r, self.reg).map_err(SupplyError::Message);
        let was = read(r, chip)?;
        let mv = self.from_mv + 25 * (was & 0x3f) as u32;
        if mv != self.mv {
            return Err(SupplyError::Voltage(mv));
        }
        if was & ON == 0 {
            chip.update(r, self.reg, ON, ON).map_err(SupplyError::Message)?;
            if read(r, chip)? != was | ON {
                return Err(SupplyError::Message(Error::Silent));
            }
        }
        Ok(())
    }
}
