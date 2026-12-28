//! One step of the talk with the modem: what waits goes, and what came goes to whom it is for.
use super::super::modem::link::{LONGEST, ROOMS};
use super::super::modem::packets::{self, News, Packet, CONTROL, KIND_DATA, KIND_GO_ON, KIND_HELLO, KIND_NEW_SERVICE, MODEM};
use super::super::modem::{crash, data, domains, location, tftp, Address};
use super::super::queues::{self, Broken, Message};
use super::super::report::note;
use super::super::wifi::firmware;
use super::{frequency, now_ms, ticks, Driver};

/// Where the modem's programs ask, by the services' own numbers.
const STORAGE: u32 = 14;
const MEMORY: u32 = 52;
/// This side's services, in the order in which the modem hears of them: number, version and port.
const SERVICES: [(u32, u32, u32); 5] = [
    (domains::PORT, 0x101, domains::PORT),
    (data::DRIVER, 0x101, data::DRIVER_PORT),
    (tftp::SERVICE, 1, tftp::SERVICE),
    (MEMORY, 0x101, MEMORY),
    (STORAGE, 1, STORAGE),
];
const EVERYONE: Address = Address { node: MODEM, port: CONTROL };

/// The modem is gone. How that was heard of, if it said so.
pub type Gone = Option<u32>;

impl Driver {
    pub fn step(&self) -> Result<(), Gone> {
        self.rooms.borrow_mut().answer(&mut self.link.borrow_mut());
        self.wifi.borrow_mut().poll(&self.mail, &mut self.message.borrow_mut());
        if !self.give_back() {
            return Ok(());
        }
        self.say();
        self.files.borrow_mut().answer(&mut self.link.borrow_mut());
        self.files.borrow_mut().send(&mut self.link.borrow_mut());
        for _ in 0..16 {
            if !self.give_back() {
                break;
            }
            let next = self.link.borrow_mut().next();
            let m = match next {
                Ok(Some(m)) => m,
                Err(Broken::Message) => return Err(None),
                Ok(None) | Err(Broken::Places) => break,
            };
            if !self.message(&m)? {
                break;
            }
            self.link.borrow_mut().taken(&m);
        }
        self.give_back();
        if self.said.hello.get() {
            self.files.borrow_mut().answer(&mut self.link.borrow_mut());
        }
        Ok(())
    }
    fn give_back(&self) -> bool {
        self.rooms.borrow_mut().give_back(&self.link.borrow())
    }

    /// What this side has to say by itself.
    fn say(&self) {
        let (said, link) = (&self.said, || self.link.borrow_mut());
        if !said.hello.get() {
            said.hello.set(link().send_kind(KIND_HELLO, CONTROL, EVERYONE, &packets::list([KIND_HELLO, 0, 0, 0, 0])));
        }
        self.location.borrow_mut().poll(ticks(), frequency(), self);
        self.firmware.borrow_mut().poll(&mut link(), || self.rpm.borrow_mut().wifi());
        let all = said.services.get() == SERVICES.len();
        if let Some(port) = said.notifier.get().filter(|_| all && !said.listens.get()) {
            let mut out = [0; 40];
            let to = Address { node: MODEM, port };
            let sent = domains::listen(&mut out).is_some_and(|bytes| link().send(domains::LISTENER, to, &out[..bytes]));
            said.listens.set(sent);
        }
        while let Some((service, version, port)) = SERVICES.get(said.services.get()).filter(|_| said.hello.get()) {
            let news = packets::service(*service, *version, *port);
            if !link().send_kind(KIND_NEW_SERVICE, CONTROL, EVERYONE, &news) {
                break;
            }
            said.services.set(said.services.get() + 1);
        }
    }

    /// Something came. False: it stays in the queue until there is room for what has to be said to
    /// it.
    fn message(&self, m: &Message) -> Result<bool, Gone> {
        let mut link = self.link.borrow_mut();
        let ours = link.is_ours(m);
        match m.what {
            queues::OFFERS if ours => link.offered(m),
            queues::DATA | queues::MORE_DATA if ours && (1..=ROOMS).contains(&m.value) => {
                drop(link);
                if let Some(packet) = self.inbox.borrow_mut().add(m) {
                    self.packet(packet, m.value);
                }
                // More of it follows in the same room.
                if m.word(1) == 0 {
                    self.rooms.borrow_mut().read(m.value);
                }
            }
            queues::ASK_OFFER if ours => return Ok(link.no_more()),
            queues::OFFER_ANSWER if ours && m.value == 0 => {
                note("modem: TFTP receive intent rejected, bytes ", self.files.borrow_mut().refused() as u64);
                link.ask_again();
            }
            queues::OPEN => link.other(m),
            queues::DONE | queues::DONE_AGAIN if ours => link.read(m),
            queues::CLOSE => {
                if !link.closed(m) {
                    return Ok(false);
                }
                let how = if ours { crash::CHANNEL } else { crash::RESTART };
                if ours || link.is_restarts(m) {
                    link.taken(m);
                    return Err(Some(how));
                }
            }
            queues::OFFERS..=queues::DATA | queues::MORE_DATA..=queues::SIGNALS | queues::OPENED | queues::CLOSED => {}
            _ => {
                note("modem: QRTR transport stopped ", 2);
                return Err(None);
            }
        }
        Ok(true)
    }

    /// A packet, in this room.
    fn packet(&self, packet: &[u8], room: u32) {
        let Some(packet) = Packet::read(packet) else { return };
        if packet.kind != KIND_DATA {
            if let Some(news) = packet.news() {
                self.news(news);
            }
            return;
        }
        let Packet { from, port, body, .. } = packet;
        // Ports of programs that ask, and of those that are asked: only the modem asks those.
        let asks = (0x7000..0x8000).contains(&port);
        let asked = matches!(port, STORAGE | MEMORY | domains::PORT | tftp::SERVICE | tftp::TRANSFER);
        if !asks && !asked {
            return self.services.borrow_mut().drop(port);
        }
        if !(2..=LONGEST).contains(&body.len()) || !asks && from.node != MODEM {
            return;
        }
        if packet.confirm {
            self.said.confirms.set(true);
            let to = Address { node: from.node, port: CONTROL };
            let good = packets::list([KIND_GO_ON, packets::HERE, port, 0, 0]);
            self.link.borrow_mut().send_kind(KIND_GO_ON, CONTROL, to, &good);
        }
        let back = Address { node: MODEM, port: from.port };
        let mut out = [0; 80];
        match port {
            location::PORT => self.location.borrow_mut().hear(from, body, ticks()),
            firmware::DRIVER_PORT | firmware::DAEMON_PORT => {
                if self.firmware.borrow_mut().hear(from, body) {
                    self.wifi.borrow_mut().open();
                }
            }
            domains::PORT => {
                if let Some(bytes) = domains::tell(body, &mut out) {
                    self.said.asked.set(true);
                    self.link.borrow_mut().send(port, back, &out[..bytes]);
                }
            }
            domains::LISTENER if Some(from.port) == self.said.notifier.get() => {
                if let Some(bytes) = domains::hear(body, &mut out) {
                    let sent = self.link.borrow_mut().send(port, back, &out[..bytes]);
                    self.said.told.set(self.said.told.get() || sent);
                }
            }
            domains::LISTENER => {}
            tftp::SERVICE | tftp::TRANSFER => self.files.borrow_mut().hear(port, from.port, body, note),
            0x7004..=0x7008 | 0x700b => self.network.borrow_mut().hear(port, body, now_ms(), self),
            data::WDA_PORT | data::DRIVER_PORT | data::DPM_PORT => self.data.hear(port, from, body, self),
            STORAGE | MEMORY => {
                let answer = match port {
                    STORAGE => self.storage.borrow_mut().answer(body, &mut out),
                    _ => self.memory.borrow_mut().answer(body, &mut out),
                };
                let Some(answer) = answer.map(|bytes| &out[..bytes]) else { return };
                if !self.link.borrow_mut().send(port, back, answer) {
                    self.rooms.borrow_mut().keep(room, port, from.port, answer);
                }
            }
            _ => self.services.borrow_mut().drop(port),
        }
    }

    /// One of the modem's services is there, or is gone.
    fn news(&self, news: News) {
        let (service, at, there) = match news {
            News::Lookup { service } => return self.services.borrow_mut().wanted(service),
            News::Service { service, instance, at } => {
                self.services.borrow_mut().add(service, at);
                note("modem: QRTR service ", service as u64);
                if (service, instance) == domains::NOTIFIER && at.node == MODEM {
                    self.said.notifier.set(Some(at.port));
                }
                (service, at, true)
            }
            News::Gone { service, at } => {
                self.services.borrow_mut().remove(service, at);
                note("modem: QRTR del server ", (service as u64) << 32 | at.port as u64);
                if service == domains::NOTIFIER.0 && at.node == MODEM && self.said.notifier.get() == Some(at.port) {
                    self.said.notifier.set(None);
                }
                (service, at, false)
            }
        };
        if at.node == MODEM {
            let mut firmware = self.firmware.borrow_mut();
            let mut location = self.location.borrow_mut();
            match (service, there) {
                (location::SERVICE, true) => location.service(Some(at)),
                (location::SERVICE, false) if location.is_at(at) => location.service(None),
                (firmware::SERVICE, true) => firmware.at = Some(at),
                (firmware::SERVICE, false) if firmware.at == Some(at) => firmware.at = None,
                _ => {}
            }
        }
        self.network.borrow_mut().service(service, at, there, self);
        self.data.service(service, there.then_some(at), self);
    }
}
