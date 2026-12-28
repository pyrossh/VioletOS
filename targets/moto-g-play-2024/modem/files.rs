//! What goes to the modem of the files that it asks for (tftp.rs), as fast as it has room for it.
use super::link::Link;
use super::tftp::{Server, PACKET, SERVICE, TRANSFER};
use super::{Address, Log, MODEM};

const LONGEST: usize = 256;
#[derive(Clone, Copy)]
struct Answer {
    from: u32,
    to: u32,
    bytes: usize,
    answer: [u8; LONGEST],
}
const WAITING: usize = 16;

pub struct Files {
    pub server: Server<'static>,
    waiting: [Answer; WAITING],
    first: usize,
    count: usize,
    /// An answer found no place among those.
    pub dropped: bool,
    /// The next block of a file: for whom, and its length.
    next: Option<(u32, usize)>,
    block: [u8; PACKET],
}
impl Files {
    pub const NEW: Self = Files {
        server: Server::NONE,
        waiting: [Answer { from: 0, to: 0, bytes: 0, answer: [0; LONGEST] }; WAITING],
        first: 0,
        count: 0,
        dropped: false,
        next: None,
        block: [0; PACKET],
    };
    /// A packet from the modem.
    pub fn hear(&mut self, port: u32, from: u32, packet: &[u8], log: Log) {
        // It wants something else, or nothing more.
        let ends = port == SERVICE || packet.len() >= 4 && packet[..2] == [0, 5];
        if ends && self.next.is_some_and(|(client, _)| client == from) {
            self.next = None;
        }
        // An answer for which there is no place is made there, but nobody sees it.
        let full = self.count == WAITING;
        let mut spare = [0; LONGEST];
        let place = &mut self.waiting[(self.first + self.count) % WAITING];
        let out = if full { &mut spare } else { &mut place.answer };
        let Some((own, bytes)) = self.server.answer(port, from, packet, out, log) else { return };
        if full {
            self.dropped = true;
            log("modem: TFTP ctrl reply dropped ", bytes as u64);
        } else {
            (place.from, place.to, place.bytes) = (own, from, bytes);
            self.count += 1;
        }
    }
    /// The answers go.
    pub fn answer(&mut self, link: &mut Link) {
        while self.count > 0 {
            let Answer { from, to, bytes, answer } = &self.waiting[self.first];
            if !link.send_or_ask(*from, Address { node: MODEM, port: *to }, &answer[..*bytes]) {
                break;
            }
            link.ask_again();
            self.first = (self.first + 1) % WAITING;
            self.count -= 1;
        }
    }
    /// And a block of a file.
    pub fn send(&mut self, link: &mut Link) {
        self.next = self.next.or_else(|| self.server.next(&mut self.block));
        let Some((client, bytes)) = self.next else { return };
        let block = &self.block[..bytes];
        if link.send_or_ask(TRANSFER, Address { node: MODEM, port: client }, block) {
            self.server.sent(client, block);
            link.ask_again();
            self.next = None;
        }
    }
    /// The modem will have no room for the block: it asks again. How long the block was.
    pub fn refused(&mut self) -> usize {
        self.next.take().map_or(0, |(_, bytes)| bytes)
    }
    /// The modem is gone.
    pub fn restart(&mut self) {
        (self.first, self.count, self.next, self.dropped) = (0, 0, None, false);
        self.server.restart();
    }
}
