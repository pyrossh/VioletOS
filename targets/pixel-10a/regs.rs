//! The phone's registers, by physical address. The loader reads them where they are, a service
//! through the pages the supervisor gave it, and a host test through a model of the chip: the
//! drivers in this folder only know this trait.

pub trait Regs {
    fn r32(&mut self, pa: u32) -> u32;
    fn w32(&mut self, pa: u32, value: u32);
    /// Wait at least this many microseconds.
    fn us(&mut self, us: u32);

    /// Change the bits of `mask` to `value`'s, and nothing else.
    fn set(&mut self, pa: u32, mask: u32, value: u32) {
        let was = self.r32(pa);
        self.w32(pa, was & !mask | value & mask);
    }

    /// Read until `done` says so, every `step` microseconds; the last value, or None after `limit` microseconds.
    fn until(&mut self, pa: u32, step: u32, limit: u32, done: impl Fn(u32) -> bool) -> Option<u32>
    where
        Self: Sized,
    {
        let mut waited = 0;
        loop {
            let v = self.r32(pa);
            if done(v) {
                return Some(v);
            }
            if waited >= limit {
                return None;
            }
            self.us(step);
            waited += step.max(1);
        }
    }
}

/// Does a block of the chip have power? `status` is its word at the power controller, which always
/// has. Asked before a block's first register is touched: one without power may never answer, and
/// the phone would stand still without a word.
pub fn powered(r: &mut impl Regs, status: u32) -> bool {
    r.r32(status) & 1 != 0
}

/// In a clock's registers: the hardware decides.
pub const BY_ITSELF: u32 = 1 << 28;
/// Open a clock's gate, and keep it open.
pub fn open_gate(r: &mut impl Regs, gate: u32) {
    const OPEN: u32 = 1 << 21;
    r.set(gate, BY_ITSELF | OPEN, OPEN);
    let _ = r.r32(gate);
}

/// One pin of a bank (Samsung's layout: a 4-bit function for each pin, then its level, pull and strength).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin {
    pub bank: u32,
    pub n: u32,
}

const CON: u32 = 0x0;
const DAT: u32 = 0x4;
const PUD: u32 = 0x8;

impl Pin {
    pub const INPUT: u32 = 0x0;
    pub const OUTPUT: u32 = 0x1;
    pub const INTERRUPT: u32 = 0xf;

    pub fn function(self, r: &mut impl Regs) -> u32 {
        r.r32(self.bank + CON) >> (4 * self.n) & 0xf
    }
    pub fn set_function(self, r: &mut impl Regs, f: u32) {
        r.set(self.bank + CON, 0xf << (4 * self.n), f << (4 * self.n));
    }
    pub const NONE: u32 = 0;
    pub const UP: u32 = 3;
    pub fn pull(self, r: &mut impl Regs, to: u32) {
        r.set(self.bank + PUD, 0xf << (4 * self.n), to << (4 * self.n));
    }
    pub fn high(self, r: &mut impl Regs) -> bool {
        r.r32(self.bank + DAT) >> self.n & 1 != 0
    }
    pub fn drive(self, r: &mut impl Regs, high: bool) {
        r.set(self.bank + DAT, 1 << self.n, (high as u32) << self.n);
    }
}
