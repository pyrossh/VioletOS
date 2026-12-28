//! This side's rooms for packets from the modem. It gets one back once the packet in it is read
//! and answered: an answer that cannot go yet keeps its room, so there is always a place for it.
use super::link::{Link, ROOMS};
use super::{Address, MODEM};

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// The modem may use it.
    Free,
    /// An answer waits.
    Answer,
    /// The modem has to hear that the packet was read, and then that there is room again.
    Read,
    Told,
}
#[derive(Clone, Copy)]
struct Room {
    state: State,
    from: u32,
    to: u32,
    bytes: usize,
    answer: [u8; 80],
}
pub struct Rooms {
    rooms: [Room; ROOMS as usize],
    /// The room of the last packet, if it is not given back yet: before that no other is read.
    last: Option<u32>,
}
impl Rooms {
    pub const NEW: Self =
        Rooms { rooms: [Room { state: State::Free, from: 0, to: 0, bytes: 0, answer: [0; 80] }; ROOMS as usize], last: None };

    /// The packet in this room was read. An answer may still be in it.
    pub fn read(&mut self, number: u32) {
        let room = &mut self.rooms[number as usize - 1];
        if room.state != State::Answer {
            room.state = State::Read;
            self.last = Some(number);
        }
    }
    /// The answer to the packet in this room has to wait.
    pub fn keep(&mut self, number: u32, from: u32, to: u32, answer: &[u8]) {
        let Some(room) = (number as usize).checked_sub(1).and_then(|i| self.rooms.get_mut(i)) else { return };
        if let Some(place) = room.answer.get_mut(..answer.len()) {
            place.copy_from_slice(answer);
            (room.state, room.from, room.to, room.bytes) = (State::Answer, from, to, answer.len());
        }
    }
    /// The answers that waited go, if they can now.
    pub fn answer(&mut self, link: &mut Link) {
        for (number, room) in (1..).zip(&mut self.rooms) {
            if room.state == State::Answer {
                let to = Address { node: MODEM, port: room.to };
                if link.send(room.from, to, &room.answer[..room.bytes]) {
                    room.state = State::Read;
                }
            }
            if self.last != Some(number) {
                room.give_back(number, link);
            }
        }
    }
    /// The modem gets the last room back. False if that cannot be said now.
    pub fn give_back(&mut self, link: &Link) -> bool {
        let Some(number) = self.last else { return true };
        let done = self.rooms[number as usize - 1].give_back(number, link);
        if done {
            self.last = None;
        }
        done
    }
}
impl Room {
    fn give_back(&mut self, number: u32, link: &Link) -> bool {
        if self.state == State::Read && link.done(number) {
            self.state = State::Told;
        }
        if self.state == State::Told && link.offer(number) {
            self.state = State::Free;
        }
        self.state == State::Free
    }
}
