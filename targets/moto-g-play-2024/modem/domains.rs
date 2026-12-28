//! Which of the modem's programs has which service. The modem asks this side for the list (Qualcomm
//! calls the programs protection domains), and tells it when the one with Wi-Fi stops.
use super::qmi::{Message, Writer, INDICATION, REQUEST, RESPONSE};
use super::report::note;
use super::Refused::Unreadable;
use super::{answer, word};

/// Where the modem asks.
pub const PORT: u32 = 64;
/// Where it tells, and its service that does.
pub const LISTENER: u32 = 0x7000;
pub const NOTIFIER: (u32, u32) = (0x42, 0xb401);

const WIFI: &[u8] = b"msm/modem/wlan_pd";
const ROOT: &[u8] = b"msm/modem/root_pd";
const NUMBER: u32 = 180;

/// The answer to the modem's question.
pub fn tell(message: &[u8], out: &mut [u8]) -> Option<usize> {
    let m = Message::exactly(message).filter(|m| m.kind == REQUEST && matches!(m.id, 0x21 | 0x24))?;
    let values = m.values.numbered::<0x11>()?;
    let skip = word(values[0x10]).unwrap_or(0);
    let Some(service) = values[1].filter(|name| (1..=64).contains(&name.len())) else {
        return answer(out, &m, Some(Unreadable)).finish();
    };
    let answer = answer(out, &m, None);
    if m.id != 0x21 {
        return answer.finish();
    }
    let program = match service {
        b"kernel/elf_loader" | b"wlan/fw" | b"tms/servreg" => Some(WIFI),
        b"gps/gps_service" => Some(ROOT),
        _ => None,
    };
    // How many there are, and which version of the list this is.
    let answer = answer.value(0x10, &(program.is_some() as u16).to_le_bytes()).value(0x11, &1u16.to_le_bytes());
    match program.filter(|_| skip == 0) {
        Some(program) => answer.pieces(0x12, &[&[1, program.len() as u8], program, &NUMBER.to_le_bytes(), &[0; 5]]),
        None => answer,
    }
    .finish()
}

/// This side wants to hear of the program with Wi-Fi.
pub fn listen(out: &mut [u8]) -> Option<usize> {
    Writer::new(out, REQUEST, 1, 0x20).value(1, &[1]).value(2, WIFI).finish()
}
/// What the modem tells of it. What this side answers, if it does.
pub fn hear(message: &[u8], out: &mut [u8]) -> Option<usize> {
    let m = Message::exactly(message)?;
    let values = m.values.numbered::<0x11>()?;
    match (m.kind, m.id) {
        (RESPONSE, _) => {
            match (word(values[0x10]), word(values[2])) {
                (Some(state), _) => note("modem: WLAN PDR current state ", state as u64),
                (None, Some(result)) => note("modem: WLAN PDR response result ", result as u64),
                _ => {}
            }
            None
        }
        (INDICATION, 0x22) => {
            note("modem: WLAN PDR indication state ", word(values[1]).unwrap_or(0) as u64);
            let number = values[3].filter(|number| number.len() == 2)?;
            values[2].filter(|name| *name == WIFI)?;
            Writer::new(out, REQUEST, 2, 0x23).value(1, WIFI).value(2, number).finish()
        }
        _ => None,
    }
}
