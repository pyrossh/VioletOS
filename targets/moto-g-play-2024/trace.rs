//! A heartbeat in numbers, in the last bytes of the 64 KiB the console's log has across a restart:
//! what the phone was doing when it stopped, for the next start to show (the loader and
//! violet-pstore read it too, by reset_trace.h). Each word is written alone, so a watchdog that
//! bites between two leaves neighbouring samples.
use crate::board::shared::Shared;

/// From the start of the log.
pub const OFFSET: u64 = 0xffc0;
pub const MAGIC: u32 = 0x4654_5231;
/// The first version had no words about USB, nor `wire_stage`.
pub const VERSION: u32 = 2;

/// `Field` is a word of the log, or a plain one in a copy.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Trace<Field> {
    pub magic: Field,
    pub version: Field,
    /// The timekeeper's ticks, and the USB worker's rounds.
    pub ticks: Field,
    pub usb: Field,
    /// Radio's last poll of the modem: begun, and ended. Its stage; the modem's state.
    pub enter: Field,
    pub exit: Field,
    pub stage: Field,
    pub modem: Field,
    pub console_bytes: Field,
    /// Counts the starts.
    pub epoch: Field,
    pub usb_phase: Field,
    pub usb_reset: Field,
    pub usb_connect: Field,
    pub usb_setup: Field,
    /// The first command the USB controller refused.
    pub usb_command_error: Field,
    pub wire_stage: Field,
}
const _: () = assert!(size_of::<Trace<Shared<u32>>>() as u64 == 0x1_0000 - OFFSET, "the log's reservation");

impl Trace<u32> {
    pub const NONE: Trace<u32> = Trace {
        magic: 0, version: 0, ticks: 0, usb: 0, enter: 0, exit: 0, stage: 0, modem: 0, console_bytes: 0, epoch: 0,
        usb_phase: 0, usb_reset: 0, usb_connect: 0, usb_setup: 0, usb_command_error: 0, wire_stage: 0,
    };
}
impl Trace<Shared<u32>> {
    /// What the last start left, if it left something.
    fn last(&self) -> Trace<u32> {
        if self.magic.get() != MAGIC || !(1..=VERSION).contains(&self.version.get()) {
            return Trace::NONE;
        }
        Trace {
            magic: MAGIC,
            version: self.version.get(),
            ticks: self.ticks.get(),
            usb: self.usb.get(),
            enter: self.enter.get(),
            exit: self.exit.get(),
            stage: self.stage.get(),
            modem: self.modem.get(),
            console_bytes: self.console_bytes.get(),
            epoch: self.epoch.get(),
            usb_phase: self.usb_phase.get(),
            usb_reset: self.usb_reset.get(),
            usb_connect: self.usb_connect.get(),
            usb_setup: self.usb_setup.get(),
            usb_command_error: self.usb_command_error.get(),
            wire_stage: self.wire_stage.get(),
        }
    }
    /// Take what the last start left, and begin this one's. `arrived`: the words so far are in
    /// memory, before the magic says that they are whole.
    pub fn begin(&self, wire_stage: u32, arrived: impl Fn()) -> Trace<u32> {
        let last = self.last();
        self.magic.set(0);
        self.version.set(VERSION);
        for word in [
            &self.ticks, &self.usb, &self.enter, &self.exit, &self.modem, &self.stage, &self.console_bytes,
            &self.usb_phase, &self.usb_reset, &self.usb_connect, &self.usb_setup, &self.usb_command_error,
        ] {
            word.set(0);
        }
        self.epoch.set(last.epoch.wrapping_add(1));
        self.wire_stage.set(wire_stage);
        arrived();
        self.magic.set(MAGIC);
        last
    }
}
/// One more of what this word counts.
pub fn count(word: &Shared<u32>) {
    word.set(word.get().wrapping_add(1));
}
