//! How a station and an access point agree on keys: the 4-way handshake and the handshake of the group's
//! keys (IEEE 802.11-2020, 12.7), with AES-CCMP. The phone is the station on both handsets (station.rs);
//! the Moto G Pure's own network has the access point's side (access_point.rs).
//!
//! Who has the secret both sides start from is not decided here: a password makes it, or SAE (sae.rs), or
//! 802.1X (eap.rs). Nor is anything sent or installed here: that is the driver's, behind `Link`.
//!
//! It takes no memory and has no clock. Whatever comes from the air is data until its code (MIC) is right.
#[cfg(any(not(fogona_wlan), test))]
pub mod access_point;
pub mod frame;
pub mod station;
#[cfg(test)]
#[path = "tests/authenticator.rs"]
pub mod authenticator;

pub use station::{Begin, Heard, Station};

/// How the secret came about: it says how keys are made from it, and how packets are signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Password,
    PasswordSha256,
    Sae,
    Enterprise,
    EnterpriseSha256,
}
impl Way {
    /// By its number in an RSN element (00-0F-AC and this).
    pub fn new(number: u8) -> Option<Self> {
        match number {
            1 => Some(Self::Enterprise),
            2 => Some(Self::Password),
            5 => Some(Self::EnterpriseSha256),
            6 => Some(Self::PasswordSha256),
            8 => Some(Self::Sae),
            _ => None,
        }
    }
    /// Whether keys are made with SHA-256, and not with SHA-1.
    pub fn sha256(self) -> bool {
        !matches!(self, Self::Password | Self::Enterprise)
    }
}

/// What the driver does for a handshake: false, or nothing, if it could not.
pub trait Link {
    /// Numbers nobody can guess.
    fn random(&mut self, out: &mut [u8]) -> bool;
    /// Sends a packet of kind 0x888e to the other side.
    fn send(&mut self, packet: &[u8]) -> bool;
    /// The key for what goes between the two.
    fn pairwise(&mut self, key: &[u8; 16]) -> bool;
    /// The key for what goes to all: its number (0 to 3), and the packet number it has come to.
    fn group(&mut self, number: u8, key: &[u8; 16], from: &[u8; 6]) -> bool;
    /// The key that signs management frames to all (802.11w): its number (4 or 5), and the packet number.
    fn integrity(&mut self, number: u8, key: &[u8; 16], from: &[u8; 6]) -> bool;
}
