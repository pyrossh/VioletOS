//! The cryptography VioletOS takes from Rust libraries (RustCrypto): SHA-1 and SHA-2, HMAC, P-256 and
//! P-384, AES and RSA, in the few forms its programs ask for. What checks the system, its packages and
//! its updates, Bluetooth's pairing and Radio's TLS client use it.
//!
//! build_crypto.py compiles it with the libraries, and each of its users is linked with the result. All of it is
//! the libraries' portable code, whose time does not depend on a secret, on a phone as on a computer.
//! The programs need no allocator for it, and keep only what they call.
#![no_std]
#![forbid(unsafe_code)]

pub mod cipher;
mod curve;
mod hash;
mod rsa;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;

pub use curve::{p256_public, p256_shared, Curve, Key};
pub use hash::{hmac, hmac_hidden, Hash, Hasher, Hmac, Sha256};
pub use rsa::{Private as RsaPrivate, Public as RsaPublic};

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(data);
    hash.finish()
}

/// Whether `signature` (r and s, 32 bytes each) is one by `key` (04, x, y) over a SHA-256 digest.
pub fn p256(key: &[u8; 65], digest: &[u8; 32], signature: &[u8; 64]) -> bool {
    Curve::P256.verify(key, digest, signature)
}
/// The same for a signature in ASN.1 (DER).
pub fn p256_der(key: &[u8; 65], digest: &[u8; 32], signature: &[u8]) -> bool {
    Curve::P256.verify_der(key, digest, signature)
}

/// One block of AES-128, both most significant byte first.
pub fn aes128(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let mut out = *block;
    aes::Aes128::new(key.into()).encrypt_block((&mut out).into());
    out
}

/// Overwrites what nobody should find later.
pub fn wipe(bytes: &mut [u8]) {
    zeroize::Zeroize::zeroize(bytes);
}

/// Whether two are the same, in a time that says nothing of where they differ.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && core::hint::black_box(a.iter().zip(b).fold(0, |all, (a, b)| all | (a ^ b))) == 0
}
