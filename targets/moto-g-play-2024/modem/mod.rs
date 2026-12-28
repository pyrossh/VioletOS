//! The modem: what its own programs want from this processor. They have no storage, so they ask for
//! the pieces of their file systems (rmtfs.rs), for files by name (tftp.rs), and for more memory
//! (memshare.rs). And mobile data, which goes to it and comes from it (data/).
use super::{handoff, machine, qmi, queues, report, report::page, shared, shared::Shared, smem, text};

pub mod crash;
pub mod data;
pub mod domains;
pub mod files;
pub mod link;
pub mod location;
pub mod memshare;
pub mod network;
pub mod packets;
pub mod rmtfs;
pub mod rooms;
pub mod signals;
pub mod tftp;
use packets::MODEM;

/// Where what happened is noted: the last of it shows over USB.
pub type Log = fn(&str, u64);

/// A program on one of the phone's processors.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Address {
    pub node: u32,
    pub port: u32,
}
/// What the parts of this need of the rest of Radio. None of it comes back here, but `take`.
pub trait Radio {
    /// Note what happened: the last of it shows over USB.
    fn note(&self, what: &str, detail: u64);
    /// A message from one of the ports here. False if it cannot go now.
    fn send(&self, from: u32, to: Address, message: &[u8]) -> bool;
    /// Where a service is, if one of the processors has it.
    fn service(&self, service: u32) -> Option<Address>;
    /// The modem hears that the data path runs, and what it says of its side.
    fn data_clock(&self, on: bool);
    fn data_signal(&self) -> u32;
    /// What the power processor said when it was to turn the data path on.
    fn data_power(&self) -> u32;
    /// So many bytes more may go to the mobile network.
    fn may_send(&self, bytes: usize) -> bool;
    /// A packet from the mobile network. False if nobody wants it.
    fn take(&self, connection: u8, packet: &[u8]) -> bool;
}

/// Why a request got nothing, in QMI's numbers.
#[derive(Clone, Copy)]
#[repr(u16)]
enum Refused {
    Wrong = 1,
    Unreadable = 2,
}
/// The beginning of every answer: how it went.
fn answer<'o>(out: &'o mut [u8], to: &qmi::Message, refused: Option<Refused>) -> qmi::Writer<'o> {
    let error = refused.map_or(0, |why| why as u16);
    qmi::Writer::new(out, qmi::RESPONSE, to.transaction, to.id)
        .pieces(2, &[&(refused.is_some() as u16).to_le_bytes(), &error.to_le_bytes()])
}
fn word(value: Option<&[u8]>) -> Option<u32> {
    Some(u32::from_le_bytes(value?.try_into().ok()?))
}
/// How a request went, from its answer: the refusal has a number.
fn result(m: &qmi::Message) -> Option<Result<(), u16>> {
    let value = m.values.filter(|(number, _)| *number == 2).find_map(|(_, value)| <[u8; 4]>::try_from(value).ok())?;
    let [result, error] = [[value[0], value[1]], [value[2], value[3]]].map(u16::from_le_bytes);
    Some(if result == 0 { Ok(()) } else { Err(error) })
}
/// What a count shows as in eight bits.
fn capped(count: u32) -> u32 {
    count.min(0xff)
}
