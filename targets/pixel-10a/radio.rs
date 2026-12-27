//! The Pixel 10a's Radio: there, and offline. Its Wi-Fi chip (BCM4383) and its modem run firmware
//! only the phone's owner may copy from Google's factory image (README.md, "What is missing").

use crate::protocol::*;

pub fn run() -> ! {
    serve(|m| match (m.op, m.key) {
        (GET, RADIO) => {
            let mut reply = Message::result(0);
            reply.arg = RADIO_DIAGNOSTIC;
            reply.put_text(b"NO WI-FI DRIVER YET");
            reply
        }
        (GET, PROFILE | NETWORK) => Message::result(0),
        _ => Message::error(OFFLINE),
    })
}
