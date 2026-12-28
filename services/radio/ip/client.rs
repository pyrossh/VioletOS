//! Radio's own HTTPS connection: what its TLS (../tls) reads and writes through, and how it comes to be. It
//! waits, unlike the rest, and polls meanwhile. A phone that is another one's network goes
//! through that one's relay, which also knows the time.
use super::links::Way;
use super::names::{Answer, Want, RADIO};
use super::packet::v4;
use super::sockets::{Relay, RELAY_MESSAGE, RELAY_PORT};
use super::streams::Role;
use super::{dhcp, Net};
use smoltcp::socket::tcp::State;
use smoltcp::wire::IpAddress;

const HTTPS: u16 = 443;
/// For how long one read or write may wait, and a whole exchange.
const WAIT_MS: i64 = 5_000;
const WHOLE_MS: i64 = 15_000;
const RESOLVE_MS: i64 = 5_000;
const CONNECT_MS: i64 = 8_000;
/// The relay's app may still be starting: tries, and how long each waits.
const RELAY_TRIES: u32 = 5;
const RELAY_MS: i64 = 2_000;

impl Net {
    fn ended(&self) -> bool {
        self.links.wifi.lost || self.links.now - self.began >= WHOLE_MS
    }
    /// End the connection.
    pub fn hang_up(&mut self) {
        self.streams.release(Role::Radio, self.links.now);
    }
    fn dial(&mut self, to: IpAddress, port: u16, wait: i64) -> bool {
        let until = self.links.now + wait;
        self.hang_up();
        if self.streams.connect(Role::Radio, to, port, &mut self.links).is_err() {
            return false;
        }
        while self.links.now < until && !self.links.wifi.lost {
            match self.streams.find(Role::Radio).map(|line| line.state()) {
                Some(State::SynSent | State::SynReceived) => self.poll(),
                Some(State::Closed) | None => return false,
                Some(_) => return true,
            }
        }
        false
    }
    /// What has arrived, up to so much; none if nothing comes.
    pub fn read(&mut self, out: &mut [u8]) -> Option<usize> {
        let until = self.links.now + WAIT_MS;
        loop {
            let line = self.streams.find(Role::Radio)?;
            let mut taken = 0;
            while taken < out.len() {
                let more = line.receive(|bytes| {
                    let more = bytes.len().min(out.len() - taken);
                    out[taken..taken + more].copy_from_slice(&bytes[..more]);
                    more
                });
                if more == 0 {
                    break;
                }
                taken += more;
            }
            if taken > 0 {
                return Some(taken);
            }
            if line.ended || line.state() == State::Closed || self.ended() || self.links.now >= until {
                return None;
            }
            self.poll();
        }
    }
    /// Send as much of this as there is room for.
    pub fn write(&mut self, bytes: &[u8]) -> Option<usize> {
        let until = self.links.now + WAIT_MS;
        while !self.ended() && self.links.now < until {
            let line = self.streams.find(Role::Radio).filter(|line| line.state() != State::Closed)?;
            let given = line.send(|room| {
                let given = room.len().min(bytes.len());
                room[..given].copy_from_slice(&bytes[..given]);
                given
            });
            if given > 0 {
                self.streams.send(&mut self.links);
                return Some(given);
            }
            self.poll();
        }
        None
    }
    fn read_all(&mut self, out: &mut [u8]) -> Option<()> {
        let mut done = 0;
        while done < out.len() {
            done += self.read(&mut out[done..])?;
        }
        Some(())
    }
    fn write_all(&mut self, bytes: &[u8]) -> Option<()> {
        let mut done = 0;
        while done < bytes.len() {
            done += self.write(&bytes[done..])?;
        }
        Some(())
    }

    /// A connection to a computer by name, through the other phone's relay.
    fn relayed(&mut self, name: &[u8], port: u16, tries: u32) -> Option<()> {
        let password = self.relay()?;
        (0..tries).find(|_| self.dial(v4(dhcp::GUEST), RELAY_PORT, RELAY_MS))?;
        self.began = self.links.now;
        let mut step = Some(Relay::Hello);
        while let Some(now) = step {
            let mut message = [0; RELAY_MESSAGE];
            let bytes = now.message(&password, 0, port, name, &mut message);
            self.write_all(&message[..bytes])?;
            // Never more than the answer: what follows the last one is the connection's.
            let mut had = 0;
            while now.answer(&message[..had]).ok()?.is_none() {
                self.read_all(&mut message[had..=had])?;
                had += 1;
            }
            step = now.next();
        }
        Some(())
    }
    /// A connection for HTTPS with this computer.
    pub fn call(&mut self, name: &[u8]) -> bool {
        self.tick();
        self.settle();
        let wifi = &self.links.wifi;
        if wifi.hosting && !wifi.leased || !wifi.hosting && wifi.joined().is_none() && self.links.cell.bearer.is_none() {
            return false;
        }
        self.began = self.links.now;
        if self.links.wifi.hosting {
            return self.relayed(name, HTTPS, RELAY_TRIES).is_some();
        }
        let six = self.present.0 == Some(Way::Cell) && self.links.cell.address6().is_some();
        let want = if six { Want::SixThenFour } else { Want::Four };
        let address = loop {
            match self.names.ask(name, want, RADIO, self.links.now) {
                Answer::Address(address) => break address,
                Answer::Wait if !self.links.wifi.lost && self.links.now - self.began < RESOLVE_MS => self.poll(),
                _ => return false,
            }
        };
        self.dial(address, HTTPS, CONNECT_MS)
    }
    /// The other phone's clock, in Unix time: what its relay answers for "time.violet".
    pub fn relayed_time(&mut self) -> Option<u32> {
        self.tick();
        self.began = self.links.now;
        let mut time = [0; 4];
        let known = self.relayed(b"time.violet", 1, 1).and_then(|()| self.read_all(&mut time));
        self.hang_up();
        known.map(|()| u32::from_be_bytes(time))
    }

    /// Be the other phone's network, and wait up to so long for it to take its address.
    pub fn host(&mut self, mac: [u8; 6], wait: u32) -> bool {
        self.enter(mac, true);
        let until = self.links.now + i64::from(wait);
        while !self.links.wifi.lost && !self.links.wifi.leased && self.links.now < until {
            self.poll();
        }
        !self.links.wifi.lost
    }
    /// Whether the phone has its address on the network it joins. None: the network is lost.
    pub fn joined(&mut self) -> Option<bool> {
        if !self.links.wifi.attached || self.links.wifi.lost {
            return None;
        }
        self.poll();
        (!self.links.wifi.lost).then(|| self.links.wifi.joined().is_some())
    }
    /// Join, and wait for the address.
    pub fn join(&mut self, mac: [u8; 6]) -> bool {
        self.enter(mac, false);
        let until = self.links.now + 30_000;
        while self.links.now < until {
            match self.joined() {
                Some(true) => return true,
                Some(false) => {}
                None => break,
            }
        }
        self.leave();
        false
    }
}
