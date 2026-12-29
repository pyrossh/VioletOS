//! Agreeing on keys with an access point (services/radio/handshake) over Radio's driver: the last step of
//! a join, and the group's new keys later. wpa.rs has the one link of Radio, and host tests have theirs.
use super::handshake::{Begin, Heard, Link, Station, Way};
use super::{passive_scan::AccessPoint, radio_io, station, wlan_axi::Axi};
use crate::protocol::{JOIN_AUTH, JOIN_HANDSHAKE_TIMEOUT};

/// The driver, and where Radio's random numbers come from.
pub struct Driver<'a> {
    pub axi: &'a mut Axi,
    pub random: fn(&mut [u8]) -> bool,
}
impl Link for Driver<'_> {
    fn random(&mut self, out: &mut [u8]) -> bool {
        (self.random)(out)
    }
    fn send(&mut self, packet: &[u8]) -> bool {
        self.axi.transmit_eapol(packet).is_ok()
    }
    fn pairwise(&mut self, key: &[u8; 16]) -> bool {
        self.axi.install_ccmp(true, 0, key, &[]).is_ok()
    }
    fn group(&mut self, number: u8, key: &[u8; 16], from: &[u8; 6]) -> bool {
        self.axi.install_ccmp(false, number, key, from).is_ok()
    }
    fn integrity(&mut self, number: u8, key: &[u8; 16], from: &[u8; 6]) -> bool {
        self.axi.install_igtk(number, key, from).is_ok()
    }
}

/// The 4-way handshake on the link `ap` describes (its `akm` and `mfp` as join.rs chose them), whose
/// station stays in `slot`: later packets are for it. If it fails there is none, and no key.
pub fn agree(driver: &mut Driver, ap: &AccessPoint, secret: &[u8; 32], slot: &mut Option<Station>) -> Result<(), u32> {
    // The same elements as in the association request.
    let mut rsn = [0; station::RSN_MAX];
    let size = station::rsne(ap, &mut rsn);
    let more = station::rsnxe(ap);
    let own = driver.axi.station;
    *slot = Way::new(ap.akm).and_then(|way| {
        Station::new(&Begin {
            way,
            own: &own,
            access_point: &ap.bssid,
            secret,
            theirs: &ap.rsne[..ap.rsne_len],
            their_more: &ap.rsnxe[..ap.rsnxe_len],
            ours: &rsn[..size],
            our_more: more.as_ref().map_or(&[], |more| more),
            protects: ap.mfp != 0,
        })
    });
    radio_io::trace(4, u32::from(slot.is_some()));
    let Some(station) = slot else { return Err(JOIN_HANDSHAKE_TIMEOUT) };
    let result = exchange(driver, station);
    if result.is_err() {
        *slot = None;
        // Keys this handshake may already have installed are of no more use.
        driver.axi.leave();
    }
    result
}

/// With another password the access point never sends the third packet: it repeats the first after our
/// second. Only that (the first at least three times) is `JOIN_AUTH`, which makes Settings ask for the
/// password again; silence or one lost packet is `JOIN_HANDSHAKE_TIMEOUT`. Neither costs a saved password.
#[inline(never)]
fn exchange(driver: &mut Driver, station: &mut Station) -> Result<(), u32> {
    let start = radio_io::now();
    let mut packet = [0; 1536];
    let mut received = 0;
    while !radio_io::expired(start, 8000) {
        let size = driver.axi.receive_eapol(&mut packet)?;
        if size == 0 {
            continue;
        }
        let about = packet[6];
        let heard = station.hear(&mut packet[..size], driver);
        let seen = match heard {
            Heard::Done => 1,
            Heard::Nothing => 0,
            Heard::Refused => 0xfe,
            Heard::GaveUp => 0xff,
        };
        radio_io::trace(4, 0x10000 | seen << 8 | u32::from(about));
        match heard {
            Heard::Done => return Ok(()),
            Heard::Nothing => received += 1,
            // Anybody can send that: signed wrong, sent again.
            Heard::Refused => {}
            Heard::GaveUp => return Err(JOIN_AUTH),
        }
    }
    Err(if received >= 3 { JOIN_AUTH } else { JOIN_HANDSHAKE_TIMEOUT })
}
