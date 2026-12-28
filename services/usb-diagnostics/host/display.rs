//! Display's status page (services/display/process.rs publish): the frame budget, the hardware
//! layer, and the registers of the display engine and of its memory table as they read now.
use super::libusb::word;
use super::push::Fail;
use super::{told, Done, Host, DISPLAY_STATUS};

const PAGES: u16 = 28;
/// The supervisor's record of the M4U (words 512-518), a page Display cannot write.
const M4U_RECORD: u16 = 64;

impl Host<'_> {
    pub fn display(&self) -> Done {
        let status = self.pages(DISPLAY_STATUS, 0, PAGES)?;
        // An image older than the record answers no such index.
        let mut record = [0; 64];
        let record = (self.phone.read(DISPLAY_STATUS, 0, M4U_RECORD, &mut record, 3000) == Ok(64)).then_some(record);
        match word(&status, 0) {
            0x3153_4456 => {}
            // It shows zeros while it may not say more.
            0 if self.why(false, true).is_some() => {
                self.refused.set(DISPLAY_STATUS);
                return Err(Fail::Refused);
            }
            _ => return Err(told("Display has not written its status page (an older image?)")),
        }
        print!("{}", page(&|i| word(&status, i * 4), record.as_ref().map(|record| |i: usize| word(record, i * 4))));
        Ok(())
    }
}
fn page(w: &dyn Fn(usize) -> u32, record: Option<impl Fn(usize) -> u32>) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    macro_rules! say { ($($what:tt)*) => { let _ = write!(out, $($what)*); } }
    let yes = |bit: u32| if w(2) & bit != 0 { "yes" } else { "no" };
    let microseconds = |ticks: u32| ticks as u64 * 1000 / w(6).max(1) as u64;
    let (flags, frames) = (w(2), w(7));
    say!("sequence {}\noverlay build {}, engine as expected {}, layer {}", w(1), yes(1), yes(2), if flags & 4 != 0 { "on" } else { "off" });
    if flags & 4 != 0 {
        say!(" (OVL0 layer {}, rows {}-{})", flags >> 8 & 15, w(3) >> 16, w(3) & 0xffff);
    }
    if flags >> 16 & 15 != 0 {
        say!("; at start, turned off layer mask {:x} left on over the Open Runtime's surface", flags >> 16 & 15);
    }
    say!("\ncompositions {frames} ({} by the layer, no copy), over 8 ms budget {}\n", w(4), w(8));
    let average = if frames != 0 { w(11) as u64 * 1000 / w(6).max(1) as u64 / frames as u64 } else { 0 };
    say!("last {} us, worst {} us, average {average} us, {} kpixels\n", microseconds(w(9)), microseconds(w(10)), w(12));
    say!("OVL0 EN {:08x} ROI {:08x} DATAPATH {:08x} SRC_CON {:08x}\n", w(16 + 3), w(16 + 8), w(16 + 9), w(16 + 11));
    for n in 0..4 {
        let l = |i: usize| w(i + 8 * n);
        say!("  L{n} CON {:08x} SIZE {:08x} OFFSET {:08x} PITCH {:08x} ADDR {:08x} RDMA {:08x} GMC {:08x}\n",
            l(16 + 12), l(16 + 14), l(16 + 15), l(16 + 17), l(144), l(16 + 48), l(16 + 50));
    }
    let surface = |n: u32| match n & 0xff {
        0 => "0",
        0xff => "none",
        _ => "1",
    };
    say!("front surface {}, waiting {}; flips {} (late {}), end-of-frame interrupts {} (stray {})\n",
        surface(w(15)), surface(w(15) >> 8), w(13) & 0xffff, w(13) >> 16, w(14) & 0xffff, w(14) >> 16);
    say!("M4U PT_BASE {:08x} CTRL {:08x} IVRP {:08x} VLD_PA_RNG {:08x} INT {:08x} {:08x} FAULT {:08x} VA {:08x} PA {:08x} ID {:08x}\n",
        w(272), w(336 + 4), w(336 + 5), w(336 + 6), w(336 + 8), w(336 + 9), w(336 + 13), w(336 + 15), w(336 + 16), w(336 + 20));
    if let Some(r) = record {
        say!("M4U set up by the supervisor: table {:08x}, protect page {:08x}, display ports translated {:x}; DISP_OVL0 {}\n",
            r(0), r(1), r(2), if flags & 8 != 0 { "writable (confined)" } else { "not written by Display (copies)" });
        if r(0) != 0 {
            say!("M4U faults since boot {}, the last: ST1 {:08x} VA {:08x} ID {:08x} (larb {} port {})\n",
                r(3), r(4), r(5), r(6), r(6) >> 7 & 7, r(6) >> 2 & 31);
        }
    } else {
        say!("M4U: no record from the supervisor (an older image?)\n");
    }
    if w(440) != 0 {
        say!("confinement probe of {:08x}: faults before ST1 {:08x} VA {:08x} PA {:08x} ID {:08x}, after ST1 {:08x} VA {:08x} PA {:08x} ID {:08x}\n",
            w(440), w(432), w(433), w(434), w(435), w(436), w(437), w(438), w(439));
    }
    // The backlight Settings asked for last, whether the board drove the panel with it, and how
    // often it was asked (process.rs set_brightness).
    if w(443) >> 16 != 0 {
        let how = if w(443) & 0x100 != 0 { "sent to the panel" } else { "NOT driven on this board yet" };
        say!("backlight asked {}% ({how}), {} times\n", w(443) & 0xff, w(443) >> 16);
    }
    const REGISTERS: [(&str, usize, usize); 10] = [
        ("OVL0 0x000", 16, 128),
        ("OVL0 0xf40", 144, 32),
        ("OVL0 0x200", 176, 64),
        ("larb0 0x000", 240, 16),
        ("larb0 0x380", 256, 16),
        ("M4U 0x000", 272, 64),
        ("M4U 0x100", 336, 32),
        ("at start: M4U 0x000", 368, 32),
        ("at start: sysirq 0xa80", 400, 20),
        ("at start: larb0 0x380", 420, 8),
    ];
    for (name, at, count) in REGISTERS {
        say!("{name}:");
        for i in 0..count {
            say!("{}{:08x}", if i % 8 == 0 { "\n  " } else { " " }, w(at + i));
        }
        say!("\n");
    }
    out
}
