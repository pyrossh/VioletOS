//! The audio DSP: sound (sound.rs), and what its own programs have for this processor and want
//! from it, the motion sensor (motion.rs) and files (calls.rs). The loader started it and opened
//! the channel for sound; Radio owns the queues to it from then on, and all it is told.
use super::queues::{self, Broken, Queues};
use super::shared::{characters, Shared};
use super::{handoff, handoff::Handoff, machine, qmi, smem::Item, text};

mod calls;
mod codec;
mod files;
mod fixed_files;
mod motion;
mod sensors;
mod sound;

/// Shared with Audio (audio.rs) and with the supervisor (power.rs), in Radio's memory.
const CONTROL: usize = 0x0c00_0000;
const MOTION: usize = 0x0c00_1000;
/// The DSP's doorbell.
const BELL: u32 = 8;

/// The names of the channels for messages between programs, and for remote calls.
const MESSAGES: &str = "IPCRTR";
const REMOTE: &str = "fastrpcglink-apps-dsp";

/// What takes much memory: the programs' files, and one message. All zeros at first, so that it
/// takes no room in the image.
pub struct Room {
    files: files::Files<'static>,
    message: motion::Room,
}
impl Room {
    pub const NONE: Self = Room { files: files::Files::NONE, message: [0; _] };
}

pub struct Dsp {
    link: Option<Queues>,
    sound: sound::Sound,
    motion: motion::Motion,
    calls: calls::Calls,
}

impl Dsp {
    pub const fn new(room: &'static mut Room) -> Self {
        let Room { files, message } = room;
        Dsp { link: None, sound: sound::Sound::new(), motion: motion::Motion::new(message), calls: calls::Calls::new(files) }
    }

    /// What there is to do now. `supply`: turn the headphones' supply on or off.
    pub fn poll(&mut self, page: &Handoff, supply: fn(bool) -> bool) {
        if page.dsp_ready.get() != handoff::DSP_READY {
            return;
        }
        // SAFETY: the supervisor maps both pages into Radio before it starts, and all their
        // words are `Shared`.
        let (control, motion): (&sound::Control, &motion::Page) = unsafe { (machine::page(CONTROL), machine::page(MOTION)) };
        let link = match self.link {
            Some(link) => link,
            None => self.start(page, motion),
        };
        self.sound.look(page, control, supply);
        if control.failed.get() == 0 && self.talk(&link, page, control, motion).is_err() {
            page.audio_errors.set(1);
            control.failed.set(1);
        }
    }

    fn start(&mut self, page: &Handoff, motion: &motion::Page) -> Queues {
        let queue = |queue: &handoff::Queue| Item { at: queue.at.get() as usize, bytes: queue.bytes.get() };
        let dsp = &page.dsp;
        let places = dsp.places.get() as usize;
        let link = Queues { places: [places, places + 8], send: queue(&dsp.send), receive: queue(&dsp.receive), bell: Some(BELL) };
        self.link = Some(link);
        self.sound.start(page);
        self.motion.start(motion);
        self.calls.start();
        self.motion.channel.theirs = dsp.questions.get();
        self.calls.channel.theirs = dsp.requests.get();
        let ours = self.motion.channel.ours;
        if link.open(ours, MESSAGES) {
            (1..=10).for_each(|number| {
                link.offer(ours, if number <= 8 { 2048 } else { 4096 }, number);
            });
            self.motion.offered = 10;
        }
        let ours = self.calls.channel.ours;
        if link.open(ours, REMOTE) {
            (1..=4).for_each(|number| {
                link.offer(ours, 2048, number);
            });
        }
        link
    }

    fn talk(&mut self, link: &Queues, page: &Handoff, control: &sound::Control, motion: &motion::Page) -> Result<(), Broken> {
        self.sound.on_time(control)?;
        for _ in 0..32 {
            // Each message may need an answer or two. What there is no room for stays unread.
            if link.room() < 128 {
                break;
            }
            let Some(m) = link.next()? else { break };
            self.hear(link, &m, page, control, motion)?;
            link.taken(&m);
        }
        self.calls.go_on(link);
        self.motion.go_on(link, self.calls.settled());
        self.motion.show(motion, &self.calls);
        self.sound.go_on(link, page, control)
    }

    fn hear(&mut self, link: &Queues, m: &queues::Message, page: &Handoff, control: &sound::Control, motion: &motion::Page) -> Result<(), Broken> {
        let is = |theirs: u32| theirs != 0 && theirs == m.channel;
        let (for_sound, for_motion, for_calls) = (is(self.sound.channel.theirs), is(self.motion.channel.theirs), is(self.calls.channel.theirs));
        match m.what {
            queues::OPEN => {
                let channel = if m.names(MESSAGES) {
                    &mut self.motion.channel.theirs
                } else if m.names(REMOTE) {
                    &mut self.calls.channel.theirs
                } else {
                    return Ok(());
                };
                *channel = m.channel;
                link.send(queues::OPENED, m.channel, 0, &[]);
            }
            queues::OPENED if m.channel == self.motion.channel.ours => self.motion.channel.opened = true,
            queues::OPENED if m.channel == self.calls.channel.ours => self.calls.channel.opened = true,
            queues::OFFERS if for_sound => {
                if self.sound.channel.offered(m, sound::COMMAND) {
                    self.sound.channel.asked = false;
                }
            }
            queues::OFFERS if for_motion => {
                self.motion.channel.offered(m, 64);
                self.motion.channel.asked = false;
            }
            queues::OFFERS if for_calls => {
                self.calls.channel.offered(m, 64);
            }
            queues::DATA | queues::MORE_DATA if for_sound => self.sound.hear(link, m, page, control)?,
            queues::DATA | queues::MORE_DATA if for_motion => {
                self.motion.hear(link, m, motion);
                link.send(queues::DONE_AGAIN, self.motion.channel.ours, m.value, &[]);
            }
            queues::DATA | queues::MORE_DATA if for_calls => {
                self.calls.hear(m);
                link.send(queues::DONE_AGAIN, self.calls.channel.ours, m.value, &[]);
            }
            queues::DONE | queues::DONE_AGAIN if for_sound => self.sound.channel.done(m),
            queues::DONE | queues::DONE_AGAIN if for_motion => {
                self.motion.done = self.motion.done.wrapping_add(1);
                self.motion.channel.done(m);
            }
            queues::DONE | queues::DONE_AGAIN if for_calls => self.calls.channel.done(m),
            // It has no room for something. Only the sensors' answers get more.
            queues::ASK_OFFER if for_motion => {
                let ours = self.motion.channel.ours;
                link.send(queues::OFFER_ANSWER, ours, 0, &[]);
                if m.value != 0 {
                    self.motion.offered += 1;
                    link.offer(ours, m.value.min(link.receive.bytes - 32), self.motion.offered);
                }
            }
            queues::ASK_OFFER if for_sound || for_calls => {
                let ours = if for_sound { self.sound.channel.ours } else { self.calls.channel.ours };
                link.send(queues::OFFER_ANSWER, ours, 0, &[]);
            }
            queues::OFFER_ANSWER if m.value == 0 && for_sound => self.sound.channel.asked = false,
            queues::OFFER_ANSWER if m.value == 0 && for_motion => self.motion.channel.asked = false,
            queues::VERSION..=queues::OPEN | queues::OPENED..=queues::DATA | queues::MORE_DATA..=queues::SIGNALS => {}
            // Such as that a channel is closed.
            _ => return Err(Broken::Message),
        }
        Ok(())
    }
}
