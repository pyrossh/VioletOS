//! What the modem says when it stops: one line of why, and a long report of where. It leaves them
//! in the shared memory, and may take a while for the report. USB shows both.
use super::handoff::{self, Crash};
use super::machine::bytes;
use super::report::{note_crash, now_ms, page};
use super::shared::{write, Shared};
use super::smem::Heap;
use super::text::Text;

const LINE: u32 = 421;
const REPORT: u32 = 611;

// What is known of the end, on the page.
const HAS_LINE: u32 = 1;
const HAS_REPORT: u32 = 2;
/// The report was in the modem's cache: it may not be whole.
const CACHED: u32 = 4;
/// How it was heard of: the modem's signal, its channel for restarts, or the packets' channel.
pub const SIGNAL: u32 = 8;
pub const RESTART: u32 = 16;
pub const CHANNEL: u32 = 64;

pub struct End {
    /// The line is there, and is not the one with which the modem begins.
    known: bool,
    pub line: Text<127>,
    looks: u32,
    /// The modem is gone.
    over: bool,
}
impl End {
    pub const NONE: Self = End { known: false, line: Text::EMPTY, looks: 0, over: false };

    pub fn begin(&self) {
        let Crash { magic, flags, smem611_len, uptime_ms, smem421, smem611 } = &page().crash;
        [magic, flags, smem611_len, uptime_ms].into_iter().for_each(|word| word.set(0));
        write(&[], smem421);
        write(&[], smem611);
    }
    /// The modem is gone.
    pub fn came(&mut self, how: u32) {
        let to = &page().crash;
        if to.uptime_ms.get() == 0 {
            to.uptime_ms.set(now_ms() as u32);
        }
        self.over = true;
        self.found(how);
        self.look();
    }
    fn found(&self, what: u32) {
        let to = &page().crash;
        to.magic.set(handoff::CRASH);
        to.flags.set(to.flags.get() | what);
    }
    /// The report may still come.
    pub fn wants(&self) -> bool {
        self.over && page().crash.flags.get() & HAS_REPORT == 0 && self.looks < 64
    }
    pub fn look(&mut self) {
        let to = &page().crash;
        let find = |number| Heap::search(number).map(|(item, cached)| (bytes(item.at, item.bytes as usize), cached));
        if let Some((text, _)) = find(LINE).filter(|_| !self.known) {
            let line = Text::cut(text.iter().map(Shared::get).take_while(|c| *c != 0).map(clean));
            if !line.get().is_empty() {
                self.known = !line.get().starts_with(b"SFR Init:");
                self.line = line;
                self.found(HAS_LINE);
                write(&line.get()[..line.get().len().min(to.smem421.len() - 1)], &to.smem421);
                note_crash(line.get());
            }
        }
        if !self.wants() {
            return;
        }
        self.looks += 1;
        if let Some((text, cached)) = find(REPORT) {
            let short = shorten(text);
            if !short.get().is_empty() {
                to.smem611_len.set(text.len() as u32);
                write(short.get(), &to.smem611);
                self.found(if cached { HAS_REPORT | CACHED } else { HAS_REPORT });
            }
        }
    }
}

fn clean(c: u8) -> u8 {
    if matches!(c, b' '..=b'~') { c } else { b'.' }
}
/// What matters of a report: the error, the registers and the stack. Or its beginning.
fn shorten(text: &[Shared<u8>]) -> Text<231> {
    let text = &text[..text.len().min(4096)];
    let text = &text[..text.iter().position(|c| c.get() == 0).unwrap_or(text.len())];
    let find = |what: &[u8]| (0..text.len()).find(|at| starts(&text[*at..], what));
    let [error, registers, stack] = [&b"EF:"[..], b"Registers:", b"StackDump"].map(find);
    let mut out = Text::EMPTY;
    let all = text.len();
    if let Some(from) = error {
        let end = registers.filter(|end| *end > from).unwrap_or(all);
        add(&mut out, &text[from..end], if registers.is_some() { 72 } else { 231 });
    }
    if let Some(from) = registers {
        add(&mut out, &text[from..stack.filter(|end| *end > from).unwrap_or(all)], 231);
    }
    if let Some(from) = stack {
        add(&mut out, &text[from..], 231);
    }
    if out.get().is_empty() {
        add(&mut out, text, 231);
    }
    out
}
fn starts(text: &[Shared<u8>], with: &[u8]) -> bool {
    text.len() >= with.len() && text.iter().zip(with).all(|(c, with)| c.get() == *with)
}
/// Some of it as one line: one space for any number of them and for the ends of lines.
fn add(out: &mut Text<231>, text: &[Shared<u8>], most: usize) {
    if out.get().len() + 8 > most {
        return;
    }
    if !out.get().is_empty() {
        out.add(b" | ");
    }
    let mut space = true;
    for c in text.iter().map(Shared::get) {
        if out.get().len() == most {
            break;
        }
        let was = core::mem::replace(&mut space, matches!(c, b' ' | b'\r' | b'\n' | b'\t'));
        if !(space && was) {
            out.add(&[if space { b' ' } else { clean(c) }]);
        }
    }
    if out.get().ends_with(b" ") {
        out.pop();
    }
}
