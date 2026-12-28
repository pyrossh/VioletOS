//! Signed packages: into the phone's inbox, then into its catalog.
use super::libusb::word;
use super::push::Fail;
use super::{is, told, Done, Host, OTHER_FORM};

const BEGIN: u8 = 0x60;
const PART: u8 = 0x61;
const STATUS: u8 = 0x62;
const SIGNATURE: u8 = 0x66;
const SIGNATURE_END: u8 = 0x67;
const ACTIVATE: u8 = 0x68;
const TRIAL: u8 = 0x6d;
const CONFIRM: u8 = 0x6e;

/// Before the code: a name, the version, the component, the target, the code's length and CRC.
const HEADER: usize = 24;
/// Behind it: a name, the key, the version, the target and the signature, which the phone checks.
const SIGNED: usize = 80;
const LONGEST: usize = 0x80000 + HEADER + SIGNED;

fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |sum, byte| (0..8).fold(sum ^ *byte as u32, |sum, _| sum >> 1 ^ (sum & 1) * 0xedb8_8320))
}
/// Whether the phone can take `file` at all.
fn check(file: &[u8]) -> Result<(), &'static str> {
    if file.starts_with(b"VPK1") {
        return Err("Unsigned VPK1 package: rebuild it to get a signed VPK2");
    }
    let whole = file.starts_with(b"VPK2") && (HEADER + SIGNED..=LONGEST).contains(&file.len());
    let good = whole && {
        let (code, signed) = file[HEADER..].split_at(file.len() - HEADER - SIGNED);
        word(file, 16) as usize == code.len() && word(file, 20) == crc(code) && signed.starts_with(b"VSG1")
    };
    if good { Ok(()) } else { Err("Invalid VioletOS package") }
}

impl Host<'_> {
    /// What the inbox holds.
    pub fn status(&self) -> Result<[u8; 24], Fail> {
        let mut status = [0; 24];
        self.read(STATUS, 0, &mut status)?;
        is(&status, b"VPKS", OTHER_FORM)?;
        let w = |i: usize| word(&status, i * 4);
        println!("Radio CRC {:08x}, catalog bank {}, inbox ID {}, {}/{} bytes", w(3), w(5), w(4), w(2), w(1));
        Ok(status)
    }
    pub fn stage(&self, path: &str) -> Done {
        let file = std::fs::read(path).map_err(|error| told(&format!("{path}: {error}")))?;
        check(&file).map_err(told)?;
        self.write(BEGIN, file.len() as u32, &crc(&file).to_le_bytes())?;
        for (i, part) in file.chunks(40).enumerate() {
            self.write(PART, i as u32 * 40, part)?;
        }
        let status = self.status()?;
        if (word(&status, 4), word(&status, 8), word(&status, 16)) != (file.len() as u32, file.len() as u32, word(&file, 8)) {
            return Err(told("The phone did not get all of the package."));
        }
        println!("Staged package CRC {:08x}.", word(&file, 20));
        Ok(())
    }
    /// The package in the inbox, if it is `component`'s, with its P-256 signature in a file.
    pub fn activate(&self, component: u32, path: &str) -> Done {
        if word(&self.status()?, 16) != component {
            return Err(told("The inbox holds another package."));
        }
        let signature = std::fs::read(path).map_err(|error| told(&format!("{path}: {error}")))?;
        if !(41..=72).contains(&signature.len()) {
            return Err(told("Invalid P-256 signature length"));
        }
        self.write(SIGNATURE, 0, &signature[..40])?;
        self.write(SIGNATURE_END, 0, &signature[40..])?;
        self.write(ACTIVATE, 0, &[])
    }
    pub fn diagnostics(&self) -> Done {
        let mut status = [0; 12];
        self.read(TRIAL, 0, &mut status)?;
        is(&status, b"VUD1", OTHER_FORM)?;
        println!("Diagnostics CRC {:08x}, trial {}", word(&status, 4), word(&status, 8));
        Ok(())
    }
    pub fn last_failure(&self) -> Done {
        let mut status = [0; 16];
        self.read(TRIAL, 0, &mut status)?;
        is(&status, b"VUD1", OTHER_FORM)?;
        let why = ["none", "Diagnostics fault", "confirmation timeout", "dependency fault"];
        println!("Last trial failure: {}", why.get(word(&status, 12) as usize).unwrap_or(&"unknown"));
        Ok(())
    }
    pub fn confirm(&self, trial: &str) -> Done {
        let trial = trial.parse().ok().filter(|trial| *trial != 0).ok_or_else(|| told("Not a trial's number"))?;
        self.write(CONFIRM, trial, &[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_and_signed_packages() {
        assert_eq!(crc(b"123456789"), 0xcbf4_3926);
        let mut file = b"VPK2".to_vec();
        file.extend([1u32, 7, 0, 5, crc(b"hello")].map(u32::to_le_bytes).concat());
        file.extend(b"helloVSG1");
        file.resize(HEADER + 5 + SIGNED, 0);
        assert_eq!(check(&file), Ok(()));
        for at in [0, 16, 20, HEADER, HEADER + 5] {
            let mut other = file.clone();
            other[at] ^= 1;
            assert_eq!(check(&other), Err("Invalid VioletOS package"), "{at}");
        }
        assert!(check(&file[..file.len() - 1]).is_err() && check(b"VPK2").is_err() && check(b"").is_err());
        assert!(check(b"VPK1").unwrap_err().starts_with("Unsigned"));
    }
}
