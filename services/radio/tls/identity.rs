//! What this phone signs in with where a network asks for it: a certificate and its private key.
use super::certificate::{curve, EC, RSA};
use super::der::{Der, BYTES, LIST, NAME, NUMBER};
use crypto::{Curve, Hash, Key, RsaPrivate, RsaPublic};

pub enum Private {
    Rsa(RsaPrivate),
    Ec(Key),
}
#[derive(Clone, Copy)]
pub struct Identity<'a> {
    pub certificate: &'a [u8],
    /// As it came: a key that is ready to sign is 1.5 KB, and needed only once.
    key: &'a [u8],
}
impl<'a> Identity<'a> {
    /// None if the key cannot be read.
    pub fn new(certificate: &'a [u8], key: &'a [u8]) -> Option<Self> {
        Private::read(key).map(|_| Self { certificate, key })
    }
    pub fn private(&self) -> Option<Private> {
        Private::read(self.key)
    }
}
impl Private {
    /// From DER, in the form of PKCS #8, PKCS #1 (RSA) or SEC 1 (EC).
    pub fn read(key: &[u8]) -> Option<Self> {
        let mut parts = Der(key).inside(LIST)?;
        let version = parts.take(NUMBER)?;
        match (parts.tag()?, version) {
            (LIST, [0 | 1]) => {
                let mut kind = parts.inside(LIST)?;
                let inside = Der(parts.take(BYTES)?).inside(LIST)?;
                match kind.take(NAME)? {
                    RSA => Self::rsa(inside),
                    EC => Self::ec(inside, Some(curve(kind.take(NAME)?)?)),
                    _ => None,
                }
            }
            (NUMBER, [0]) => Self::rsa(Der(key).inside(LIST)?),
            (BYTES, [1]) => Self::ec(Der(key).inside(LIST)?, None),
            _ => None,
        }
    }
    fn rsa(mut parts: Der) -> Option<Self> {
        parts.number()?;
        let public = RsaPublic::new(parts.number()?, parts.number()?)?;
        RsaPrivate::new(public, parts.number()?).map(Self::Rsa)
    }
    fn ec(mut parts: Der, known: Option<Curve>) -> Option<Self> {
        parts.number()?;
        let key = parts.take(BYTES)?;
        let own = match parts.maybe(0xa0)? {
            Some(mut name) => Some(curve(name.take(NAME)?)?),
            None => None,
        };
        let curve = own.or(known).filter(|&curve| known.is_none_or(|known| known == curve))?;
        Key::new(curve, key).map(Self::Ec)
    }
    /// How a handshake names what makes its signatures.
    pub fn kind(&self) -> u8 {
        match self {
            Self::Rsa(_) => super::BY_RSA,
            Self::Ec(_) => super::BY_ECDSA,
        }
    }
    pub fn sign(&self, hash: Hash, digest: &[u8], out: &mut [u8; 512]) -> Option<usize> {
        match self {
            Self::Rsa(key) => key.sign(hash, digest, out).then(|| key.size()),
            Self::Ec(key) => key.sign_der(digest, out),
        }
    }
}
