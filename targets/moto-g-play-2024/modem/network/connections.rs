//! The connections (QMI's wireless data service): one for IPv6 and one for IPv4, each a client of
//! its own there.
use super::super::qmi::{u16_at, u32_at};
use super::{result, Address, Desk, Line, Message, Radio, Sim, Status, Wanted, BOTH, V4, V6};

pub const SERVICE: u32 = 1;

const START: u16 = 0x20;
const STOP: u16 = 0x21;
const RATE: u16 = 0x23;
const SETTINGS: u16 = 0x2d;
const FAMILY: u16 = 0x4d;
const BIND: u16 = 0xa2;

/// Packets go through the first end of the data path that is built in, with this number each, and
/// belong to the phone's own programs.
const END: [u8; 8] = [4, 0, 0, 0, 1, 0, 0, 0];
const NUMBER: u8 = 1;
const TETHERED: u32 = 1;
/// Addresses, name servers, gateway, largest packet and what else the operator says.
const WANTED: u32 = 0x3_bf10;
/// Larger packets get lost behind the operator's own headers.
const LARGEST: u16 = 1420;

struct Connection {
    line: Line,
    family: u8,
    bound: bool,
    family_set: bool,
    /// It is up: the modem's name for it.
    up: Option<u32>,
    settled: bool,
    /// It is to come up anew.
    stop: bool,
    /// The network has none of this kind.
    hopeless: bool,
    /// Nothing is asked before then.
    retry: u64,
}
pub struct Connections {
    each: [Connection; 2],
    rate_again: u64,
}

impl Connection {
    const fn new(port: u32, family: u8) -> Self {
        Connection {
            line: Line::new(port),
            family,
            bound: false,
            family_set: false,
            up: None,
            settled: false,
            stop: false,
            hopeless: false,
            retry: 0,
        }
    }
    fn bit(&self) -> u8 {
        if self.family == 4 { 1 } else { 2 }
    }
}
impl Status {
    /// What is known of these connections (a bit each) is nothing any more.
    fn down(&mut self, connections: u8) {
        self.up &= !connections;
        if connections & 1 != 0 {
            self.v4 = V4::NONE;
        }
        if connections & 2 != 0 {
            self.v6 = V6::NONE;
        }
        if self.up == 0 {
            (self.mtu, self.rate) = (0, None);
        }
        self.changed();
    }
    fn settle(&mut self, m: &Message) {
        let mut largest = LARGEST;
        for (number, value) in m.values {
            let word = <[u8; 4]>::try_from(value).ok().map(u32::from_le_bytes);
            let address = value.first_chunk::<16>();
            match (number, word, address) {
                (0x15, Some(server), _) => self.v4.dns[0] = server,
                (0x16, Some(server), _) => self.v4.dns[1] = server,
                (0x1e, Some(address), _) => self.v4.address = address,
                (0x20, Some(gateway), _) => self.v4.gateway = gateway,
                (0x25, _, Some(address)) if value.len() > 16 => (self.v6.address, self.v6.prefix) = (*address, value[16]),
                (0x26, _, Some(gateway)) if value.len() > 16 => self.v6.gateway = *gateway,
                (0x27, _, Some(server)) => self.v6.dns[0] = *server,
                (0x28, _, Some(server)) => self.v6.dns[1] = *server,
                (0x29, Some(bytes), _) => largest = if bytes >= 1280 { bytes.min(LARGEST as u32) as u16 } else { LARGEST },
                // The operator's own: behind its number, where it keeps IPv4, if it is just that.
                (0x2f, _, _) if u16_at(value, 5) == Some(12) => {
                    if let Some(prefix) = value[7..].first_chunk::<12>().filter(|prefix| prefix[..2] != [0; 2]) {
                        self.v6.nat64 = Some(*prefix);
                    }
                }
                _ => {}
            }
        }
        if self.mtu == 0 || largest < self.mtu {
            self.mtu = largest;
        }
        self.changed();
    }
}

impl Connections {
    pub const NEW: Self = Connections { each: [Connection::new(0x7008, 6), Connection::new(0x700b, 4)], rate_again: 0 };

    /// Whatever failed may be tried now.
    pub fn try_again(&mut self) {
        self.each.iter_mut().for_each(|connection| (connection.hopeless, connection.retry) = (false, 0));
    }
    /// Those that are up go down, and come up as they are wanted now.
    pub fn restart(&mut self, status: &mut Status) {
        for connection in self.each.iter_mut().filter(|connection| connection.up.is_some()) {
            (connection.stop, connection.settled) = (true, false);
        }
        self.down(3, status);
    }
    /// The service is gone, and they are with it.
    pub fn gone(&mut self, status: &mut Status) {
        for connection in &mut self.each {
            (connection.line.asked, connection.up) = (None, None);
            (connection.bound, connection.family_set) = (false, false);
        }
        self.down(3, status);
    }
    fn down(&mut self, connections: u8, status: &mut Status) {
        status.down(connections);
        if status.up == 0 {
            self.rate_again = 0;
        }
    }

    pub fn ask<R: Radio>(&mut self, to: Address, status: &Status, desk: &mut Desk<R>) {
        let now = desk.now;
        for i in 0..2 {
            // One of them is enough to ask how fast it goes.
            let asks_rate = (i == 0 || self.each[0].up.is_none()) && now >= self.rate_again;
            let connection = &mut self.each[i];
            if !connection.line.free(now, 5000) || now < connection.retry {
                continue;
            }
            let wanted = status.wanted == Wanted::On && [connection.family, BOTH].contains(&status.family);
            let question = if !wanted || connection.stop {
                connection.stop &= connection.up.is_some();
                if connection.up.is_none() {
                    continue;
                }
                STOP
            } else if connection.hopeless || status.sim != Sim::Ready || status.registered != 1 || !status.attached {
                continue;
            } else {
                match connection.up {
                    _ if !connection.bound => BIND,
                    _ if !connection.family_set => FAMILY,
                    None => START,
                    _ if !connection.settled => SETTINGS,
                    _ if asks_rate => RATE,
                    _ => continue,
                }
            };
            connection.retry = now + 1000;
            if question == RATE {
                self.rate_again = now + 3000;
            }
            let (family, handle, name) = ([connection.family], connection.up.unwrap_or(0), status.apn.get());
            connection.line.ask(to, desk, question, |m| match question {
                BIND => m.value(0x10, &END).value(0x11, &[NUMBER]).value(0x13, &TETHERED.to_le_bytes()),
                FAMILY => m.value(1, &family),
                START if name.is_empty() => m.value(0x19, &family),
                START => m.value(0x14, name).value(0x19, &family),
                SETTINGS => m.value(0x10, &WANTED.to_le_bytes()),
                STOP => m.value(1, &handle.to_le_bytes()),
                _ => m,
            });
        }
    }

    /// A message for one of the two ports here.
    pub fn hear<R: Radio>(&mut self, port: u32, m: &Message, status: &mut Status, desk: &mut Desk<R>) {
        let Some(connection) = self.each.iter_mut().find(|connection| connection.line.port == port) else { return };
        let Some(asked) = connection.line.answered(m) else { return };
        let result = result(m).unwrap_or(Err(0xffff));
        let family = connection.family as u32;
        // All but stopping and the rate: this did not go, and is tried again then.
        let mut failed = |connection: &mut Connection, error: u16, status: &mut Status, pause: u64| {
            desk.counts.failed += 1;
            (status.refused, connection.retry) = (error, asked + pause);
        };
        match (m.id, result) {
            (BIND, Ok(())) => {
                connection.bound = true;
                desk.note("cell: WDS mux bound fam ", family);
            }
            (FAMILY, Ok(())) => connection.family_set = true,
            (BIND | FAMILY, Err(error)) => failed(connection, error, status, 3000),
            (START, result) => {
                let handle = m.values.filter(|(n, value)| *n == 1 && value.len() == 4).find_map(|(_, value)| u32_at(value, 0));
                match result.and_then(|()| handle.ok_or(0)) {
                    Ok(handle) => {
                        (connection.up, connection.settled) = (Some(handle), false);
                        (status.refused, status.up) = (0, status.up | connection.bit());
                        if status.mtu == 0 {
                            status.mtu = LARGEST;
                        }
                        status.changed();
                        desk.note("cell: WDS session up fam ", family);
                    }
                    Err(error) => {
                        // Many networks have one kind only: with the other up that is no failure.
                        connection.hopeless |= status.family == BOTH && (connection.family == 4 || status.up != 0);
                        let error = if status.up == 0 { error } else { status.refused };
                        failed(connection, error, status, 5000);
                        desk.note("cell: WDS start err ", family << 16 | result.err().unwrap_or(0) as u32);
                    }
                }
            }
            (SETTINGS, Ok(())) => {
                connection.settled = true;
                status.settle(m);
                desk.note("cell: WDS settings mtu ", status.mtu);
            }
            (SETTINGS, Err(error)) => failed(connection, error, status, 2000),
            (STOP, _) => {
                (connection.up, connection.stop, connection.settled) = (None, false, false);
                let bit = connection.bit();
                self.down(bit, status);
                desk.note("cell: WDS stopped fam ", family);
            }
            _ => match result {
                Ok(()) => {
                    let rate = m.values.filter(|(n, value)| *n == 1 && value.len() >= 8).next();
                    if let Some((_, rate)) = rate {
                        let most = if rate.len() >= 16 { [8, 12] } else { [16, 16] };
                        let at = [0, 4, most[0], most[1]];
                        status.rate = Some(at.map(|at| u32_at(rate, at).unwrap_or(0)));
                    }
                }
                Err(0) => {}
                Err(_) => self.rate_again = asked + 15_000,
            },
        }
    }
}
