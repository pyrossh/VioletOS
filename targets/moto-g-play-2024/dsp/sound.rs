//! Sound out and in. Audio (audio.rs) and the DSP share memory with the sound itself; the DSP is
//! told here which block to play and which to fill, and Audio how far that is.
use super::super::machine::{barrier, frequency, get, ticks};
use super::super::queues::{Broken, Channel, Message, Offer, Queues, DATA, DONE_AGAIN};
use super::super::{handoff::Handoff, shared::Shared, wcd937x::Chip};

type Word = Shared<u32>;
/// The page that Audio and Radio share. Audio.rs knows the words by their numbers.
#[repr(C)]
pub struct Control {
    /// 0: the loader's word for Audio that there is sound.
    pub ready: Word,
    /// Blocks to play: how many Audio wrote, and how many the DSP is done with.
    written: Word,
    played: Word,
    /// Nothing goes any more until the phone restarts.
    pub failed: Word,
    _4: [Word; 4],
    /// Audio takes back what it wrote before this block.
    dropped: Word,
    _9: [Word; 4],
    volume: Word,
    /// What the chip says of the plug (Chip::plug).
    plug: Word,
    headphones: Word,
    /// 16: what of the sound chip works. Bit 0: the microphone, bit 1: headphones.
    _16: Word,
    /// Audio's number for this use of the microphone; 0: it is off.
    listen: Word,
    /// Its blocks, as above, and how many samples each has.
    heard: Word,
    taken: Word,
    samples: [Word; 2],
    /// 22: what Audio tells of the microphone, for the page the computer reads over USB.
    listen_mode: Word,
    listen_peak: Word,
    /// A request from the computer, and its number.
    request_number: Word,
    request: Word,
    bands: [Word; 6],
    /// 32: how many samples each block has, and the loudest.
    frames: [Word; 8],
    peaks: [Word; 8],
    /// 48: when each was played, and its number then; when each of the microphone's was full.
    played_at: [Word; 8],
    heard_at: [Word; 2],
    played_number: [Word; 8],
}
const BLOCKS: u32 = 8;
/// More at a time would only make a sound that Audio takes back play on.
const AT_ONCE: u32 = 3;
const BLOCK_SAMPLES: u32 = 1024;
/// The memory with the sound, by the DSP's addresses.
const TO_PLAY: u32 = 0x1000_0000;
const HEARD: u32 = 0x1001_0000;
const HEARD_BYTES: u32 = 2048;

// What the DSP is told, and what it says (Qualcomm's GPR and APM).
const PLAY: u32 = 0x0400_100a;
const PLAYED: u32 = 0x0500_1004;
const FILL: u32 = 0x0400_100b;
const FILLED: u32 = 0x0500_1005;
const PREPARE: u32 = 0x0100_1001;
const START: u32 = 0x0100_1002;
const STOP: u32 = 0x0100_1003;
const ANSWER: u32 = 0x0200_1005;

/// When there is no answer any more.
const PATIENCE: u64 = 2;
fn deadline() -> u64 {
    ticks() + PATIENCE * frequency()
}
/// The clock that sound is told in: 16 kHz.
fn clock() -> u32 {
    (ticks() / (frequency() / 16_000)) as u32
}

pub struct Sound {
    pub channel: Channel<32>,
    /// The sound's memory by the DSP's number for it.
    memory: u32,
    /// Blocks the DSP was told to play.
    told: u32,
    deadline: u64,
    chip: Chip,
    look_at: u64,
    headphones: bool,
    microphone: Microphone,
}
#[derive(PartialEq)]
enum Graph {
    Stopped,
    Prepared,
    Running,
}
struct Microphone {
    graph: Graph,
    /// What it was told and did not answer: that, its number and until when it has time.
    told: Option<(u32, u32, u64)>,
    told_number: u32,
    on: bool,
    /// The use it is on for, and one that failed: nothing is tried again for that.
    use_: u32,
    failed: u32,
    filling: Option<Filling>,
    filling_number: u32,
}
/// A block that the DSP is filling.
struct Filling {
    block: u32,
    use_: u32,
    deadline: u64,
}

impl Sound {
    pub const fn new() -> Self {
        Sound {
            channel: Channel::new(1),
            memory: 0,
            told: 0,
            deadline: 0,
            chip: Chip(0),
            look_at: 0,
            headphones: false,
            microphone: Microphone {
                graph: Graph::Prepared,
                told: None,
                told_number: 0,
                on: false,
                use_: 0,
                failed: 0,
                filling: None,
                filling_number: 0,
            },
        }
    }
    /// The loader opened the channel, and has the DSP's first offers.
    pub fn start(&mut self, page: &Handoff) {
        let dsp = &page.dsp;
        self.channel.theirs = dsp.channel.get();
        self.memory = dsp.sound.get();
        for number in &dsp.offer[..(dsp.offers.get() as usize).min(dsp.offer.len())] {
            self.channel.add(Offer { number: number.get(), bytes: COMMAND });
        }
    }

    /// The plug, the headphones and the microphone, and what is passed on between Audio and the
    /// page that the computer reads.
    pub fn look(&mut self, page: &Handoff, control: &Control, supply: fn(bool) -> bool) {
        if page.codec_ready.get() & 2 != 0 && ticks() >= self.look_at {
            page.jack_sample.set(self.chip.plug());
            page.hp_wcd_irq.set(self.chip.complaints());
            page.hp_lane.set(lane(0x0a7c_5004));
            if control.listen.get() != 0 {
                page.mic_lane.set(lane(0x0a7c_1004));
            }
            self.look_at = ticks() + frequency() / 5;
        }
        control.plug.set(page.jack_sample.get());
        let headphones = control.headphones.get() != 0 && control.plug.get() & 0x110 == 0x100;
        if headphones != self.headphones {
            self.headphones = headphones;
            let on = headphones && supply(true) && self.chip.headphones_on();
            if !on {
                self.chip.headphones_off();
                supply(false);
            }
            page.headphone_on.set(on as u32);
        }
        self.microphone.look(page, control, &mut self.chip);
        control.request.set(page.audio_request.get());
        barrier();
        control.request_number.set(page.audio_serial.get());
        page.mic_band.iter().zip(&control.bands).for_each(|(to, band)| to.set(band.get()));
        page.mic_peak.set(control.listen_peak.get());
        page.mic_mode.set(control.listen_mode.get());
        page.audio_volume.set(control.volume.get());
    }
    /// The DSP has not forgotten what it was told.
    pub fn on_time(&self, control: &Control) -> Result<(), Broken> {
        let waits = self.told != control.played.get() || self.channel.asked;
        if waits && ticks() > self.deadline { Err(Broken::Message) } else { Ok(()) }
    }

    pub fn hear(&mut self, link: &Queues, m: &Message, page: &Handoff, control: &Control) -> Result<(), Broken> {
        let (bytes, number) = (m.word(0), m.word(6));
        let played = control.played.get();
        match (bytes, m.word(7)) {
            _ if !(1..=4).contains(&m.value) || m.word(1) != 0 || m.what != DATA => return Err(Broken::Message),
            (56, PLAYED) if self.told != played && number == played.wrapping_add(1) => {
                let block = played % BLOCKS;
                if [8, 9, 10, 11].map(|i| m.word(i)) != [TO_PLAY + block * 4 * BLOCK_SAMPLES, 1, self.memory, 0] {
                    return Err(Broken::Message);
                }
                let block = block as usize;
                add(&page.audio_frames, control.frames[block].get());
                control.played_at[block].set(clock());
                control.played_number[block].set(number);
                page.audio_peak.set(page.audio_peak.get().max(control.peaks[block].get()));
                barrier();
                control.played.set(number);
                if self.told != number {
                    self.deadline = deadline();
                }
            }
            (32, ANSWER) => self.microphone.answered(number, m.word(8), m.word(9), page, &mut self.chip),
            (80, FILLED) => self.microphone.filled(m, self.memory, page, control),
            _ => {}
        }
        // The DSP may use its place for the next.
        if link.send(DONE_AGAIN, self.channel.ours, m.value, &[]) { Ok(()) } else { Err(Broken::Message) }
    }

    /// Tell the DSP what comes next.
    pub fn go_on(&mut self, link: &Queues, page: &Handoff, control: &Control) -> Result<(), Broken> {
        if self.microphone.go_on(link, &mut self.channel, self.memory, control, &mut self.chip) {
            self.ask(link);
        }
        let (written, mut played) = (control.written.get(), control.played.get());
        barrier();
        if written.wrapping_sub(played) > BLOCKS {
            return Err(Broken::Message);
        }
        let dropped = control.dropped.get();
        let mut drops = dropped != played && dropped.wrapping_sub(played) <= written.wrapping_sub(played);
        if drops && self.told == played {
            control.played.set(dropped);
            (self.told, played, drops) = (dropped, dropped, false);
        }
        while self.told.wrapping_sub(played) < AT_ONCE && self.told != written {
            if drops && dropped.wrapping_sub(played) > self.told.wrapping_sub(played) {
                break;
            }
            let block = self.told % BLOCKS;
            let samples = control.frames[block as usize].get();
            if !(1..=BLOCK_SAMPLES).contains(&samples) {
                return Err(Broken::Message);
            }
            let number = self.told.wrapping_add(1);
            let play = [
                0x4460, 0x302, 0x2003, 0x4001, number, PLAY, TO_PLAY + block * 4 * BLOCK_SAMPLES, 1, self.memory, samples * 4, 0, 0,
                0x10, 0, 0, 0, 0,
            ];
            if !self.channel.send(link, &play) {
                self.ask(link);
                break;
            }
            if self.told == played {
                self.deadline = deadline();
            }
            self.told = number;
            add(&page.audio_blocks, 1);
        }
        Ok(())
    }
    fn ask(&mut self, link: &Queues) {
        if self.channel.ask(link, COMMAND) {
            self.deadline = deadline();
        }
    }
}
/// The longest of the commands here, in bytes. What the DSP offers has to be as long.
pub const COMMAND: u32 = 72;

impl Microphone {
    fn look(&mut self, page: &Handoff, control: &Control, chip: &mut Chip) {
        if let Some(filling) = self.filling.as_ref().filter(|filling| ticks() > filling.deadline) {
            page.mic_error.set(2);
            self.failed = filling.use_;
        }
        if self.told.is_some_and(|(_, _, deadline)| ticks() > deadline) {
            self.off(chip);
            self.failed = self.use_;
            page.mic_error.set(4);
        }
        let wanted = control.listen.get();
        if wanted != 0 && wanted != self.failed && !self.on && self.told.is_none() && self.filling.is_none() {
            self.use_ = wanted;
            self.on = chip.microphone_on();
            if !self.on {
                self.failed = wanted;
                chip.microphone_off();
            }
            page.mic_error.set(!self.on as u32);
        }
    }
    fn off(&mut self, chip: &mut Chip) {
        if core::mem::take(&mut self.on) {
            chip.microphone_off();
        }
    }
    fn answered(&mut self, number: u32, what: u32, error: u32, page: &Handoff, chip: &mut Chip) {
        if self.told.filter(|told| (told.0, told.1) == (what, number)).is_none() {
            return;
        }
        self.told = None;
        if error != 0 {
            self.failed = self.use_;
            page.mic_error.set(0x100 | error);
            self.off(chip);
        } else if what == STOP {
            self.graph = Graph::Stopped;
            self.filling = None;
            self.off(chip);
        } else {
            self.graph = if what == PREPARE { Graph::Prepared } else { Graph::Running };
        }
    }
    fn filled(&mut self, m: &Message, memory: u32, page: &Handoff, control: &Control) {
        if m.word(6) != self.filling_number {
            return;
        }
        let Some(filling) = self.filling.take() else { return };
        let bytes = m.word(12);
        let right = [8, 9, 10, 11].map(|i| m.word(i)) == [0, HEARD + filling.block * HEARD_BYTES, 1, memory];
        if !right || !(1..=HEARD_BYTES).contains(&bytes) || bytes % 2 != 0 {
            page.mic_error.set(3);
            self.failed = filling.use_;
        } else if self.on && filling.use_ == control.listen.get() && self.failed != filling.use_ {
            control.samples[filling.block as usize].set(bytes / 2);
            control.heard_at[filling.block as usize].set(clock());
            barrier();
            add(&control.heard, 1);
            add(&page.mic_frames, bytes / 2);
        }
    }
    /// True if it has something to say, or could have.
    fn go_on(&mut self, link: &Queues, channel: &mut Channel<32>, memory: u32, control: &Control, chip: &mut Chip) -> bool {
        let wanted = control.listen.get();
        let keep = self.on && wanted == self.use_ && wanted != self.failed;
        let next = match self.graph {
            Graph::Stopped if keep => Some(PREPARE),
            Graph::Prepared if keep => Some(START),
            Graph::Running if !keep && self.filling.as_ref().is_none_or(|filling| ticks() > filling.deadline) => Some(STOP),
            _ => None,
        };
        if !keep && self.graph != Graph::Running && self.told.is_none() {
            self.off(chip);
        }
        if let Some(what) = next.filter(|_| self.told.is_none()) {
            let number = 0xc000_0000 | self.told_number.wrapping_add(1) & 0x0fff_ffff;
            let tell = [0x4860, 0x302, 0x2003, 1, number, what, 0, 0, 0, 32, 1, 0x0800_1005, 12, 0, 2, 0xb000_0039, 0xb000_00ce, 0];
            if channel.send(link, &tell) {
                self.told_number = number;
                self.told = Some((what, number, deadline()));
            }
        }
        let room = control.heard.get().wrapping_sub(control.taken.get()) < 2;
        if keep && self.graph == Graph::Running && self.told.is_none() && self.filling.is_none() && room && channel.count()[0] > 0 {
            let block = control.heard.get() % 2;
            self.filling_number = self.filling_number.wrapping_add(1);
            let place = HEARD + block * HEARD_BYTES;
            let fill = [0x3860, 0x302, 0x2003, 0x4547, self.filling_number, FILL, place, 1, memory, HEARD_BYTES, 0, 0, 0, 0];
            if channel.send(link, &fill) {
                self.filling = Some(Filling { block, use_: self.use_, deadline: deadline() });
            }
        }
        next.is_some() || keep && self.filling.is_none()
    }
}

fn add(word: &Word, more: u32) {
    word.set(word.get().wrapping_add(more));
}
/// Whether something goes over a pin: of 512 looks, how many differ from the one before, and how
/// many are high.
fn lane(pin: usize) -> u32 {
    let mut last = get(pin) & 1;
    let (mut changes, mut high) = (0, 0);
    for _ in 0..512 {
        let now = get(pin) & 1;
        changes += (now != last) as u32;
        high += now;
        last = now;
    }
    changes << 16 | high
}
