//! Whether a server is who it says: its certificates (X.509, RFC 5280), from its own to one that the
//! authority trusted here signed. The authority is a name and a key, and there is only one.
use super::der::{Der, BITS, BYTES, LIST, NAME, NUMBER, SET};
use super::{alert, Alert};
use crypto::{Curve, Hash, RsaPublic};

/// The shortest RSA key that counts, in bytes. A shorter one is within reach of who can pay for it.
const LEAST: usize = 2048 / 8;
/// rsaEncryption, and before their last byte the signatures with RSA (1.2.840.113549.1.1).
pub const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 1, 1];
/// id-ecPublicKey, and the two curves.
pub const EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 2, 1];
const ECDSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 4];
const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 3, 1, 7];
const P384: &[u8] = &[0x2b, 0x81, 4, 0, 0x22];

pub fn curve(name: &[u8]) -> Option<Curve> {
    match name {
        P256 => Some(Curve::P256),
        P384 => Some(Curve::P384),
        _ => None,
    }
}

/// A public key as it stands in a certificate.
#[derive(Clone, Copy)]
pub enum PublicKey<'a> {
    Rsa { modulus: &'a [u8], exponent: &'a [u8] },
    Ec(Curve, &'a [u8]),
}
impl<'a> PublicKey<'a> {
    fn read(mut key: Der<'a>) -> Option<Self> {
        let mut kind = key.inside(LIST)?;
        let bits = key.bits()?;
        key.end()?;
        match kind.take(NAME)? {
            RSA => {
                let mut whole = Der(bits);
                let mut key = whole.inside(LIST)?;
                let (modulus, exponent) = (key.number()?, key.number()?);
                key.end().and(whole.end())?;
                (modulus.len() >= LEAST).then_some(Self::Rsa { modulus, exponent })
            }
            EC => {
                let curve = curve(kind.take(NAME)?)?;
                kind.end().map(|()| Self::Ec(curve, bits))
            }
            _ => None,
        }
    }
    /// Whether `signature` is one by this key over the digest.
    pub fn verify(&self, hash: Hash, digest: &[u8], signature: &[u8]) -> bool {
        match *self {
            Self::Rsa { modulus, exponent } => RsaPublic::new(modulus, exponent).is_some_and(|key| key.verify(hash, digest, signature)),
            Self::Ec(curve, point) => curve.verify_der(point, digest, signature),
        }
    }
}

/// The authority whose word is enough.
pub struct Anchor<'a> {
    name: &'a [u8],
    key: PublicKey<'a>,
}
impl<'a> Anchor<'a> {
    /// From its certificate, which has to say that it is one.
    pub fn new(certificate: &'a [u8]) -> Option<Self> {
        let own = Certificate::read(certificate)?;
        own.authority.map(|_| Self { name: own.subject, key: own.key })
    }
}

#[derive(Clone)]
pub struct Certificate<'a> {
    /// What the signature is over, how it was made, and it.
    signed: &'a [u8],
    algorithm: &'a [u8],
    signature: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    /// The first and the last second it is for, as `stamp` has them.
    from: u64,
    until: u64,
    pub key: PublicKey<'a>,
    /// Set for an authority: how many others may stand between it and a server.
    authority: Option<usize>,
    /// What the key is for (keyUsage), if it says so: the first byte of it.
    usage: Option<u8>,
    /// The other names (subjectAltName).
    names: Option<Der<'a>>,
    /// Whether it may be a server's, or an authority's that signs for servers (extendedKeyUsage).
    pub server: bool,
    /// Something in it that must be understood is not.
    strange: bool,
    /// Which of the extensions below it had.
    had: u8,
}
/// Bits of `usage`.
pub const SIGNS: u8 = 0x80;
pub const TAKES_KEYS: u8 = 0x20;
const SIGNS_CERTIFICATES: u8 = 0x04;

impl<'a> Certificate<'a> {
    fn read(certificate: &'a [u8]) -> Option<Self> {
        let mut file = Der(certificate);
        let mut whole = file.inside(LIST)?;
        file.end()?;
        let signed = if whole.tag()? == LIST { whole.next()? } else { return None };
        let algorithm = whole.take(LIST)?;
        let signature = whole.bits()?;
        whole.end()?;
        let mut of = Der(signed.0);
        let version = match of.maybe(0xa0)? {
            Some(mut version) => version.number().filter(|_| version.end().is_some())?,
            None => &[],
        };
        of.take(NUMBER)?;
        // Said twice, and only the inner one is signed.
        if of.take(LIST)? != algorithm {
            return None;
        }
        let issuer = of.take(LIST)?;
        let mut dates = of.inside(LIST)?;
        let (from, until) = (date(&mut dates)?, date(&mut dates)?);
        dates.end()?;
        let subject = of.take(LIST)?;
        let key = PublicKey::read(of.inside(LIST)?)?;
        let mut own = Self {
            signed: signed.1, algorithm, signature, issuer, subject, from, until, key,
            authority: None, usage: None, names: None, server: true, strange: false, had: 0,
        };
        // Two numbers nobody has used since version 2.
        of.maybe(0x81)?;
        of.maybe(0x82)?;
        if let Some(mut extensions) = of.maybe(0xa3)? {
            let mut all = extensions.inside(LIST).filter(|_| version == [2])?;
            extensions.end()?;
            while all.tag().is_some() {
                own.extension(all.inside(LIST)?)?;
            }
        }
        of.end()?;
        Some(own)
    }
    /// None also if it is there twice.
    fn extension(&mut self, mut one: Der<'a>) -> Option<()> {
        let name = one.take(NAME)?;
        let critical = one.yes()?;
        let mut value = Der(one.take(BYTES)?);
        one.end()?;
        let which = match name {
            [0x55, 0x1d, 15] => 1,
            [0x55, 0x1d, 17] => 2,
            [0x55, 0x1d, 19] => 4,
            [0x55, 0x1d, 37] => 8,
            _ => 0,
        };
        if self.had & which != 0 {
            return None;
        }
        self.had |= which;
        match name {
            // basicConstraints
            [0x55, 0x1d, 19] => {
                let mut about = value.inside(LIST)?;
                let authority = about.yes()?;
                let below = if about.tag().is_none() { usize::MAX } else { about.number()?.iter().try_fold(0usize, |all, &byte| all.checked_mul(256)?.checked_add(byte.into()))? };
                about.end()?;
                self.authority = authority.then_some(below);
            }
            // keyUsage
            [0x55, 0x1d, 15] => {
                let (&unused, bits) = value.take(BITS)?.split_first().filter(|(&unused, _)| unused < 8)?;
                let last = bits.last().copied().unwrap_or(0);
                (last & ((1 << unused) - 1) == 0).then_some(())?;
                self.usage = Some(bits.first().copied().unwrap_or(0));
            }
            // subjectAltName
            [0x55, 0x1d, 17] => self.names = Some(value.inside(LIST)?),
            // extendedKeyUsage: serverAuth, or any
            [0x55, 0x1d, 37] => {
                let mut uses = value.inside(LIST)?;
                self.server = false;
                while uses.tag().is_some() {
                    self.server |= matches!(uses.take(NAME)?, [0x2b, 6, 1, 5, 5, 7, 3, 1] | [0x55, 0x1d, 37, 0]);
                }
            }
            // Those say nothing that would change the answer: who the key is by, whose it is, other names of
            // the issuer, about the subject, where to ask whether it was called back, and where there is more.
            [0x55, 0x1d, 35 | 14 | 18 | 9 | 31 | 46] | [0x2b, 6, 1, 5, 5, 7, 1, 1 | 11] => return Some(()),
            // certificatePolicies, if all it adds is where they can be read
            [0x55, 0x1d, 32] => {
                self.strange |= critical && !only_where(value).unwrap_or(false);
                return Some(());
            }
            // nameConstraints: which names an authority may sign for. They need not be marked as critical, and
            // are not read here, so nothing under such an authority counts.
            [0x55, 0x1d, 30] => {
                self.strange = true;
                return Some(());
            }
            _ => {
                self.strange |= critical;
                return Some(());
            }
        }
        value.end()
    }
    /// Not with SHA-1: two certificates with the same one can be made (RFC 9155).
    fn signed_by(&self, key: &PublicKey) -> bool {
        let mut algorithm = Der(self.algorithm);
        let Some(name) = algorithm.take(NAME) else { return false };
        let hash = match (key, name.split_last()) {
            (PublicKey::Rsa { .. }, Some((which, family))) if family == &RSA[..8] => match which {
                14 => Hash::Sha224,
                11 => Hash::Sha256,
                12 => Hash::Sha384,
                13 => Hash::Sha512,
                _ => return false,
            },
            (PublicKey::Ec(..), _) => match name.strip_prefix(ECDSA) {
                Some([3, 1]) => Hash::Sha224,
                Some([3, 2]) => Hash::Sha256,
                Some([3, 3]) => Hash::Sha384,
                Some([3, 4]) => Hash::Sha512,
                _ => return false,
            },
            _ => return false,
        };
        let mut digest = [0; 64];
        let size = hash.of(self.signed, &mut digest);
        key.verify(hash, &digest[..size], self.signature)
    }
    /// Whether this is the certificate of `host`. Its common name counts only if it has no others.
    fn named(&self, host: &[u8]) -> bool {
        if let Some(mut names) = self.names {
            while let Some(tag) = names.tag() {
                let Some((name, _)) = names.next() else { return false };
                if tag == 0x82 && fits(name, host) {
                    return true;
                }
            }
            return false;
        }
        let mut parts = Der(self.subject);
        while let Some(mut part) = parts.inside(SET) {
            while let Some(mut one) = part.inside(LIST) {
                if one.take(NAME) == Some(&[0x55, 4, 3]) && one.next().is_some_and(|(name, _)| fits(name, host)) {
                    return true;
                }
            }
        }
        false
    }
    /// Whether the key may be used for this (`SIGNS`, `TAKES_KEYS`).
    pub fn may(&self, usage: u8) -> bool {
        self.usage.is_none_or(|own| own & usage != 0)
    }
    fn good(&self, now: u64) -> Result<(), Alert> {
        if self.strange {
            return Err(alert::UNSUPPORTED_CERTIFICATE);
        }
        (self.from..=self.until).contains(&now).then_some(()).ok_or(alert::CERTIFICATE_EXPIRED)
    }
}

/// Policies whose qualifiers are only the address of their text (id-qt-cps).
fn only_where(mut value: Der) -> Option<bool> {
    let mut all = value.inside(LIST)?;
    while all.tag().is_some() {
        let mut one = all.inside(LIST)?;
        one.take(NAME)?;
        if let Some(mut more) = one.maybe(LIST)? {
            while more.tag().is_some() {
                if more.inside(LIST)?.take(NAME)? != [0x2b, 6, 1, 5, 5, 7, 2, 1] {
                    return Some(false);
                }
            }
        }
    }
    Some(true)
}

/// `*.` at the start of a name in a certificate stands for one part of a host's.
fn fits(name: &[u8], host: &[u8]) -> bool {
    let part = host.iter().position(|&byte| byte == b'.').filter(|&at| at > 0);
    let whole = !name.is_empty() && name.eq_ignore_ascii_case(host);
    whole || name.strip_prefix(b"*").is_some_and(|rest| rest.len() > 1 && part.is_some_and(|at| rest.eq_ignore_ascii_case(&host[at..])))
}

/// A date as a number that reads year, month, day, hour, minute, second.
fn date(dates: &mut Der) -> Option<u64> {
    let tag = dates.tag()?;
    let text = dates.next()?.0.strip_suffix(b"Z")?;
    let number = text.iter().take(14).try_fold(0u64, |all, byte| byte.is_ascii_digit().then(|| all * 10 + u64::from(byte - b'0')))?;
    let part = |place: u64| number / place % 100;
    if !(1..=12).contains(&part(100_000_000)) || !(1..=31).contains(&part(1_000_000)) || part(10_000) > 23 || part(100) > 59 || part(1) > 59 {
        return None;
    }
    match (tag, text.len()) {
        // Two digits of the year, from 1950 on.
        (0x17, 12) => Some(number + if number < 500_000_000_000 { 20_000_000_000_000 } else { 19_000_000_000_000 }),
        (0x18, 14) => Some(number),
        _ => None,
    }
}
/// Seconds since 1970 as such a number.
fn stamp(unix: u64) -> u64 {
    let (days, seconds) = (unix / 86_400, unix % 86_400);
    // Counted from 1 March of year 0, in which a leap day is the last day of its year.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (day, month) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    let year = year + 400 * era + u64::from(month < 3);
    let clock = seconds / 3_600 * 10_000 + seconds / 60 % 60 * 100 + seconds % 60;
    ((year * 100 + month) * 100 + day) * 1_000_000 + clock
}

/// The next certificate of those a server sent.
fn next<'a>(chain: &mut &'a [u8]) -> Result<Option<Certificate<'a>>, Alert> {
    let Some((size, rest)) = chain.split_first_chunk::<3>() else {
        return if chain.is_empty() { Ok(None) } else { Err(alert::DECODE_ERROR) };
    };
    let size = usize::from(size[0]) << 16 | usize::from(size[1]) << 8 | usize::from(size[2]);
    let (one, rest) = rest.split_at_checked(size).ok_or(alert::DECODE_ERROR)?;
    *chain = rest;
    Certificate::read(one).map(Some).ok_or(alert::BAD_CERTIFICATE)
}

/// The certificate of `host`, if `chain` (three bytes of length before each) leads from it to `anchor`
/// at `unix` seconds. What comes after the one the authority signed does not matter.
pub fn check<'a>(mut chain: &'a [u8], anchor: &Anchor, host: &[u8], unix: u64) -> Result<Certificate<'a>, Alert> {
    let now = stamp(unix);
    let leaf = next(&mut chain)?.ok_or(alert::DECODE_ERROR)?;
    leaf.good(now)?;
    if !leaf.named(host) {
        return Err(alert::BAD_CERTIFICATE);
    }
    let (mut last, mut between) = (leaf.clone(), 0);
    loop {
        if last.issuer == anchor.name && last.signed_by(&anchor.key) {
            return Ok(leaf);
        }
        let above = next(&mut chain)?.filter(|above| above.subject == last.issuer).ok_or(alert::UNKNOWN_CA)?;
        above.good(now)?;
        if above.authority.is_none_or(|most| most < between) || !above.may(SIGNS_CERTIFICATES) || !above.server || !last.signed_by(&above.key) {
            return Err(alert::BAD_CERTIFICATE);
        }
        // One that an authority gave itself, for a new key, does not count.
        between += usize::from(above.subject != above.issuer);
        last = above;
    }
}
