//! More memory for the modem (Qualcomm's memory share service): 5 MiB are kept free for it, and the
//! loader gave them to it alone. Its other programs (GPS, FTM) ask as well, and get none.
use super::Refused::Unreadable;
use super::{answer, capped, qmi, word};

const MEMORY: u64 = 0xc600_0000;
const BYTES: u32 = 0x50_0000;
/// Its radio's own number, on its first processor.
const RADIO: u32 = 1;

pub struct Memory {
    // For the diagnosis.
    given: u32,
    questions: u32,
    pub others: u32,
    client: u32,
    processor: u32,
    pub wanted: u32,
}
impl Memory {
    pub const NONE: Self = Memory { given: 0, questions: 0, others: 0, client: 0, processor: 0, wanted: 0 };

    /// The length of the answer in `out`, if this gets one.
    pub fn answer(&mut self, request: &[u8], out: &mut [u8]) -> Option<usize> {
        let request = qmi::Message::exactly(request).filter(|m| m.kind == qmi::REQUEST)?;
        let values = request.values.numbered::<5>()?;
        let bytes = BYTES.to_le_bytes();
        match (request.id, values.map(word)) {
            // How much could there be?
            (0x24, [_, Some(client), ..]) => {
                let processor = request.values.filter(|value| value.0 == 0x10).last();
                self.questions += 1;
                if self.is_radio(client, processor.map_or(0, |value| word(Some(value.1)).unwrap_or(u32::MAX))) {
                    return answer(out, &request, None).value(0x10, &bytes).finish();
                }
            }
            // Give me that much.
            (0x22, [_, Some(wanted), Some(client), Some(processor), Some(sequence)]) => {
                self.wanted = wanted;
                if self.is_radio(client, processor) && (1..=BYTES).contains(&wanted) {
                    self.given += 1;
                    return answer(out, &request, None)
                        .value(0x10, &sequence.to_le_bytes())
                        .pieces(0x11, &[&[1], &MEMORY.to_le_bytes(), &wanted.to_le_bytes()])
                        .finish();
                }
            }
            _ => {}
        }
        answer(out, &request, Some(Unreadable)).finish()
    }
    fn is_radio(&mut self, client: u32, processor: u32) -> bool {
        (self.client, self.processor) = (client, processor);
        let radio = client == RADIO && processor == 0;
        self.others += !radio as u32;
        radio
    }

    /// How often it got memory, who asked last (client and processor) and how often one asked how
    /// much there is: 8 bits each.
    pub fn diagnosis(&self) -> u32 {
        capped(self.given) | (self.client & 0xff) << 8 | (self.processor & 0xff) << 16 | capped(self.questions) << 24
    }
}
