//! Files for a phone: in blocks of 64 KiB, each of which its Open Runtime takes or refuses; an
//! empty one ends them.
use super::libusb::{pause, word, Error, Phone};
use std::io::Read;
use std::time::Duration;

const DATA: u8 = 0x4a;
const DATA_ON_ENDPOINT: u8 = 0x4b;
const COMMIT: u8 = 0x49;
const STATE: u8 = 0x48;
pub const BLOCK: usize = 65536;

/// Where a file goes, as the Open Runtime reads it: for `NAME[:TITLE]`, a bundle's name and title.
pub fn bundle(what: &str) -> Option<String> {
    let (name, title) = what.split_once(':').map_or((what, None), |(name, title)| (name, Some(title)));
    let full = format!("bundle/{name}{}{}", if title.is_some() { "\t" } else { "" }, title.unwrap_or(""));
    (!name.is_empty() && full.len() < 192).then_some(full)
}
/// A path below /data. The two files that give a phone its publishing key are the only hidden ones.
pub fn data(path: &str) -> Option<String> {
    let key = [".publish-code", ".publish-key"].contains(&path);
    let plain = !path.starts_with('.') && path.split('/').all(|part| !["", ".", ".."].contains(&part));
    let full = format!("data/{path}");
    ((key || plain) && full.len() < 192).then_some(full)
}

pub enum Fail {
    /// The Open Runtime does not allow it, or the phone refused a request.
    Refused,
    Usb(Error),
    /// Told already.
    Told(#[allow(dead_code)] Error),
}
impl From<Error> for Fail {
    fn from(error: Error) -> Fail {
        if error == Error::REFUSED { Fail::Refused } else { Fail::Usb(error) }
    }
}

pub struct Push<'p, 'u> {
    pub phone: &'p Phone<'u>,
    pub to: String,
    /// The phone has an endpoint for large writes, and we took it.
    pub bulk: bool,
    /// The phone's controller ends a shorter block at a packet that is not full.
    pub ends_short: bool,
    /// Between two looks whether the phone took the block.
    pub look: Duration,
    /// So much is on the phone.
    pub sent: usize,
}
impl Push<'_, '_> {
    /// One block (at most `BLOCK`), or the end.
    pub fn block(&mut self, data: &[u8]) -> Result<(), Fail> {
        if self.bulk && !data.is_empty() {
            self.phone.write(DATA_ON_ENDPOINT, 0, 0, &[], 3000)?;
            self.phone.bulk(data, 5000).map_err(|(error, sent)| self.lost(error, &format!("bulk transfer failed ({error}, {sent} of {})", data.len())))?;
            if self.ends_short && data.len() < BLOCK && data.len() % 512 == 0 {
                self.phone.bulk(&[], 5000).map_err(|(error, _)| self.lost(error, &format!("bulk end packet failed ({error})")))?;
            }
        } else {
            for (i, part) in data.chunks(4096).enumerate() {
                let at = i * 4096;
                self.phone.write(DATA, at as u16, (at >> 16) as u16, part, 3000)?;
            }
        }
        let serial = word(&self.state()?, 0).wrapping_add(1);
        let mut commit = [(self.sent as u32).to_le_bytes(), (data.len() as u32).to_le_bytes()].concat();
        commit.extend(self.to.as_bytes());
        self.phone.write(COMMIT, 0, 0, &commit, 3000)?;
        let mut waited = Duration::ZERO;
        loop {
            match self.state() {
                Ok(state) if word(&state, 4) == serial => match word(&state, 8) {
                    0 => break,
                    2 => return Err(Fail::Refused),
                    _ => return Err(self.lost(Error::IO, &format!("The Open Runtime refused the block at {}", self.sent))),
                },
                // USB access went off before the block was taken: it never will be.
                Err(Error::REFUSED) => return Err(Fail::Refused),
                _ => {}
            }
            if waited > Duration::from_secs(30) {
                return Err(self.lost(Error::TIMEOUT, &format!("The Open Runtime did not take the block at {}", self.sent)));
            }
            pause(self.look);
            waited += self.look;
        }
        self.sent += data.len();
        Ok(())
    }
    /// How many blocks it was asked to take, how many it took, and what it said to the last.
    fn state(&self) -> Result<[u8; 12], Error> {
        let mut state = [0; 12];
        if self.phone.read(STATE, 0, 0, &mut state, 3000)? == 12 { Ok(state) } else { Err(Error::IO) }
    }
    fn lost(&self, error: Error, why: &str) -> Fail {
        if error == Error::REFUSED {
            return Fail::Refused;
        }
        eprintln!("\n{why}");
        Fail::Told(error)
    }
}

/// The next block of a file; shorter only at its end.
pub fn next_block(from: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut block = Vec::with_capacity(BLOCK);
    from.take(BLOCK as u64).read_to_end(&mut block)?;
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_files_may_go() {
        assert_eq!(bundle("notes").as_deref(), Some("bundle/notes"));
        assert_eq!(bundle("notes:My notes: all").as_deref(), Some("bundle/notes\tMy notes: all"));
        assert_eq!((bundle(""), bundle(":Notes"), bundle(&"n".repeat(185))), (None, None, None));
        assert!(bundle(&"n".repeat(184)).is_some());
        for good in ["a", "music/a.mp3", "a/.b", ".publish-key", ".publish-code", "a/..b"] {
            assert_eq!(data(good), Some(format!("data/{good}")));
        }
        for bad in ["", "/a", ".a", "..", "a/..", "a//b", "a/", "a/./b", "../a", ".publish-key/a", ".publish-keys"] {
            assert_eq!(data(bad), None, "{bad}");
        }
    }
    #[test]
    fn blocks_of_a_file() {
        let file = vec![7; 2 * BLOCK + 5];
        let mut from = &file[..];
        let sizes: Vec<_> = (0..4).map(|_| next_block(&mut from).unwrap().len()).collect();
        assert_eq!(sizes, [BLOCK, BLOCK, 5, 0]);
    }
}
