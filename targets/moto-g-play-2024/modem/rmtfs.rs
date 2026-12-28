//! The modem's file systems (Qualcomm's remote file system service): it reads and writes sectors of
//! them, through a window of memory that both see. What it writes stays in memory: a restart of the
//! phone begins with the loader's copies of the partitions again.
use super::Refused::{Unreadable, Wrong};
use super::{answer, capped, machine, qmi, shared::copy, word, Refused, Shared};

pub const WINDOW: u32 = 0xc5c0_1000;
const SECTOR: usize = 512;
const NAMES: [&[u8; 15]; 4] = [b"/boot/modem_fs1", b"/boot/modem_fs2", b"/boot/modem_fsc", b"/boot/modem_fsg"];
/// The last of them is what the factory gave the modem to begin with: nobody writes it, and it
/// reads as zeros behind the end of what there is.
const FACTORY: usize = 3;
const FACTORY_BYTES: usize = 64 << 20;

pub struct Storage<'a> {
    pub window: &'a [Shared<u8>],
    pub files: [&'a [Shared<u8>]; 4],
    /// Which are open, a bit for each.
    open: u32,
    // For the diagnosis.
    opened: u32,
    last: u32,
    transfers: u32,
    refused: u32,
}
impl<'a> Storage<'a> {
    pub const NONE: Self =
        Storage { window: &[], files: [&[]; 4], open: 0, opened: 0, last: 0, transfers: 0, refused: 0 };

    /// The length of the answer in `out`, if this gets one.
    pub fn answer(&mut self, request: &[u8], out: &mut [u8]) -> Option<usize> {
        let request = qmi::Message::exactly(request).filter(|m| m.kind == qmi::REQUEST)?;
        let done = request.values.numbered().ok_or(Unreadable).and_then(|values| self.perform(request.id, values));
        self.refused += done.is_err() as u32;
        let answer = answer(out, &request, done.err());
        match done {
            Ok(Some((value, bytes))) => answer.value(0x10, &value.to_le_bytes()[..bytes]),
            _ => answer,
        }
        .finish()
    }

    /// A number to answer with, and how many bytes it takes.
    fn perform(&mut self, what: u16, values: [Option<&[u8]>; 4]) -> Result<Option<(u64, usize)>, Refused> {
        let file = if what == 1 {
            let name = values[1].map(|name| name.strip_suffix(&[0]).unwrap_or(name));
            NAMES.iter().position(|known| name == Some(&known[..]))
        } else {
            // Its number for the file is this one's, from 1.
            let file = word(values[1]).and_then(|number| number.checked_sub(1)).filter(|file| *file < 4);
            file.filter(|file| self.open >> file & 1 != 0).map(|file| file as usize)
        };
        let file = file.ok_or(Wrong)?;
        self.last = file as u32 + 1;
        match what {
            1 => {
                self.open |= 1 << file;
                self.opened |= 1 << file;
                Ok(Some((file as u64 + 1, 4)))
            }
            2 => {
                self.open &= !(1 << file);
                Ok(None)
            }
            3 => {
                self.transfers += 1;
                self.transfer(file, values[2].unwrap_or(&[]), values[3].unwrap_or(&[])).map(|()| None).ok_or(Wrong)
            }
            // It wants memory for what it reads and writes: the window is there already.
            4 => {
                word(values[2]).filter(|bytes| *bytes as usize <= self.window.len()).ok_or(Wrong)?;
                Ok(Some((WINDOW as u64, 8)))
            }
            // Did a device fail? None did.
            5 => Ok(Some((0, 1))),
            _ => Err(Unreadable),
        }
    }

    /// Every piece, or none if one of them is not within the file and the window.
    fn transfer(&self, file: usize, direction: &[u8], pieces: &[u8]) -> Option<()> {
        let &[write @ (0 | 1)] = direction else { return None };
        let (count, pieces) = pieces.split_first()?;
        let (pieces, rest) = pieces.as_chunks::<12>();
        let size = if file == FACTORY { FACTORY_BYTES } else { self.files[file].len() };
        if !rest.is_empty() || pieces.len() != *count as usize || write == 1 && file == FACTORY {
            return None;
        }
        let piece = |piece: &[u8; 12]| {
            let [sector, address, sectors] = [0, 4, 8].map(|at| qmi::u32_at(piece, at).unwrap_or(0));
            let (from, bytes) = (sector as usize * SECTOR, sectors as usize * SECTOR);
            let at = address.checked_sub(WINDOW)? as usize;
            Some((from, self.window.get(at..at + bytes)?)).filter(|_| from + bytes <= size)
        };
        if !pieces.iter().all(|p| piece(p).is_some()) {
            return None;
        }
        machine::barrier();
        for (from, window) in pieces.iter().filter_map(piece) {
            let there = self.files[file].get(from..).unwrap_or(&[]);
            if write == 1 {
                copy(window, &there[..window.len()]);
            } else {
                copy(there, window);
                window.iter().skip(there.len()).for_each(|byte| byte.set(0));
            }
        }
        machine::barrier();
        Some(())
    }

    /// Which files were ever open, and which are (4 bits each); the last one used, how many
    /// transfers there were and how many requests got nothing (8 bits each).
    pub fn diagnosis(&self) -> u32 {
        self.opened | self.open << 4 | self.last << 8 | capped(self.transfers) << 16 | capped(self.refused) << 24
    }
}
