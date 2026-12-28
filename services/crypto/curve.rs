//! P-256 and P-384: signatures (ECDSA) and Diffie-Hellman (ECDH).
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::elliptic_curve::{group::Curve as _, ops::{Invert, Reduce}, point::AffineCoordinates, sec1::{FromSec1Point, ModulusSize, ToSec1Point}};
use p256::elliptic_curve::{AffinePoint, CurveArithmetic, FieldBytes, FieldBytesSize, Group, NonZeroScalar, ProjectivePoint, PublicKey, Scalar};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    P256,
    P384,
}
/// The longest of a coordinate and a private key.
const HALF: usize = 48;

impl Curve {
    /// How long a coordinate and a private key are.
    pub const fn size(self) -> usize {
        match self {
            Curve::P256 => 32,
            Curve::P384 => 48,
        }
    }
    /// How long a public key is.
    pub const fn point(self) -> usize {
        1 + 2 * self.size()
    }
    /// The digest as long as the curve's numbers: its start, or zeros before it.
    fn number(self, digest: &[u8], out: &mut [u8; HALF]) -> usize {
        let (size, taken) = (self.size(), digest.len().min(self.size()));
        out[size - taken..size].copy_from_slice(&digest[..taken]);
        size
    }
    /// Whether `signature` (r and s) is one by `key` over a digest.
    pub fn verify(self, key: &[u8], digest: &[u8], signature: &[u8]) -> bool {
        match self {
            Curve::P256 => p256::ecdsa::Signature::from_slice(signature).is_ok_and(|signature| self.check(key, digest, signature.split_scalars())),
            Curve::P384 => p384::ecdsa::Signature::from_slice(signature).is_ok_and(|signature| self.check(key, digest, signature.split_scalars())),
        }
    }
    /// The same for a signature in ASN.1 (DER).
    pub fn verify_der(self, key: &[u8], digest: &[u8], signature: &[u8]) -> bool {
        match self {
            Curve::P256 => p256::ecdsa::Signature::from_der(signature).is_ok_and(|signature| self.check(key, digest, signature.split_scalars())),
            Curve::P384 => p384::ecdsa::Signature::from_der(signature).is_ok_and(|signature| self.check(key, digest, signature.split_scalars())),
        }
    }
    /// The library's own check multiplies both points at once, from two tables: it is faster, and takes
    /// twice the stack, which is more than the graphics service has.
    fn check<C>(self, key: &[u8], digest: &[u8], (r, s): (NonZeroScalar<C>, NonZeroScalar<C>)) -> bool
    where
        C: CurveArithmetic,
        FieldBytesSize<C>: ModulusSize,
        AffinePoint<C>: FromSec1Point<C> + ToSec1Point<C> + AffineCoordinates<FieldRepr = FieldBytes<C>>,
        Scalar<C>: Reduce<FieldBytes<C>>,
    {
        let mut number = [0; HALF];
        let size = self.number(digest, &mut number);
        let Some(key) = Some(key).filter(|key| key.len() == self.point() && key[0] == 4).and_then(|key| PublicKey::<C>::from_sec1_bytes(key).ok()) else {
            return false;
        };
        let Ok(number) = <&FieldBytes<C>>::try_from(&number[..size]) else { return false };
        let part = *s.invert();
        let point = ProjectivePoint::<C>::generator() * (Scalar::<C>::reduce(number) * part) + key.to_projective() * (*r * part);
        // The point at infinity has the x 0, and r is never that.
        Scalar::<C>::reduce(&point.to_affine().x()) == *r
    }
}

fn p256_times(key: &p256::SecretKey, peer: &[u8]) -> Option<[u8; 32]> {
    let peer = p256::PublicKey::from_sec1_bytes(peer).ok()?;
    Some((*p256::ecdh::diffie_hellman(key.to_nonzero_scalar(), peer.as_affine()).raw_secret_bytes()).into())
}
// Bluetooth's two, with nothing of P-384 in them.
/// The public key (04, x, y) of a private one, a number from 1 to below the curve's order.
pub fn p256_public(private: &[u8; 32]) -> Option<[u8; 65]> {
    p256::SecretKey::from_slice(private).ok()?.public_key().to_uncompressed_point().as_slice().try_into().ok()
}
/// Diffie-Hellman: the x of the peer's point times `private`. None for a point that is not on the
/// curve (the invalid-curve attack on LE Secure Connections).
pub fn p256_shared(private: &[u8; 32], peer: &[u8; 65]) -> Option<[u8; 32]> {
    let key = p256::SecretKey::from_slice(private).ok()?;
    if peer[0] != 4 { None } else { p256_times(&key, peer) }
}

/// A private key. It is written over when it goes.
pub enum Key {
    P256(p256::SecretKey),
    P384(p384::SecretKey),
}
impl Key {
    /// None unless it is a number from 1 to below the curve's order.
    pub fn new(curve: Curve, private: &[u8]) -> Option<Self> {
        match curve {
            Curve::P256 => p256::SecretKey::from_slice(private).ok().map(Self::P256),
            Curve::P384 => p384::SecretKey::from_slice(private).ok().map(Self::P384),
        }
    }
    pub const fn curve(&self) -> Curve {
        match self {
            Self::P256(_) => Curve::P256,
            Self::P384(_) => Curve::P384,
        }
    }
    /// The public key (04, x, y), at the start of `out`: its length.
    pub fn public(&self, out: &mut [u8]) -> usize {
        let size = self.curve().point();
        match self {
            Self::P256(key) => out[..size].copy_from_slice(&key.public_key().to_uncompressed_point()),
            Self::P384(key) => out[..size].copy_from_slice(&key.public_key().to_uncompressed_point()),
        }
        size
    }
    /// The x of the peer's point times this, at the start of `out`. False for a point that is not on
    /// the curve.
    pub fn shared(&self, peer: &[u8], out: &mut [u8]) -> bool {
        if peer.len() != self.curve().point() || peer[0] != 4 {
            return false;
        }
        match self {
            Self::P256(key) => p256_times(key, peer).map(|x| out[..32].copy_from_slice(&x)).is_some(),
            Self::P384(key) => p384::PublicKey::from_sec1_bytes(peer).is_ok_and(|peer| {
                out[..48].copy_from_slice(p384::ecdh::diffie_hellman(key.to_nonzero_scalar(), peer.as_affine()).raw_secret_bytes());
                true
            }),
        }
    }
    /// A signature over a digest in ASN.1 (DER), at the start of `out` (at most 104 bytes): its length.
    pub fn sign_der(&self, digest: &[u8], out: &mut [u8]) -> Option<usize> {
        let mut number = [0; HALF];
        let size = self.curve().number(digest, &mut number);
        let mut put = |signature: &[u8]| {
            out.get_mut(..signature.len())?.copy_from_slice(signature);
            Some(signature.len())
        };
        match self {
            Self::P256(key) => {
                let signature: p256::ecdsa::Signature = p256::ecdsa::SigningKey::from(key).sign_prehash(&number[..size]).ok()?;
                put(signature.to_der().as_bytes())
            }
            Self::P384(key) => {
                let signature: p384::ecdsa::Signature = p384::ecdsa::SigningKey::from(key).sign_prehash(&number[..size]).ok()?;
                put(signature.to_der().as_bytes())
            }
        }
    }
}
