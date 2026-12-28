//! Moto G Play (2024) Radio service.
#[cfg(fogona_wlan)]
#[path = "wlan/service.rs"]
mod wlan;
#[cfg(fogona_wlan)]
pub use wlan::run;
#[cfg(fogona_wlan)]
#[path = "wlan/processors.rs"]
mod processors;

#[cfg(not(fogona_wlan))]
#[path = "radio_diagnostic.rs"]
mod diagnostic;
#[cfg(not(fogona_wlan))]
pub use diagnostic::run;
/// The network stack. wlan/ calls it by the names in its exports.rs.
#[cfg(fogona_wlan)]
#[path = "../../services/radio/ip/mod.rs"]
mod ip;
#[cfg(fogona_wlan)]
#[path = "../../services/radio/tls/mod.rs"]
mod tls;
/// Agreeing on keys with an access point.
#[cfg(fogona_wlan)]
#[path = "../../services/radio/handshake/mod.rs"]
mod handshake;
