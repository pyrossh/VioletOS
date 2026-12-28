//! Known answers: from the standards, and from OpenSSL where it says so.
use super::*;
use std::{string::String, vec, vec::Vec};

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|byte| !byte.is_ascii_whitespace()).map(|byte| (byte as char).to_digit(16).unwrap() as u8).collect();
    digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect()
}
fn text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| std::format!("{byte:02x}")).collect()
}
const ALL: [Hash; 5] = [Hash::Sha1, Hash::Sha224, Hash::Sha256, Hash::Sha384, Hash::Sha512];

#[test]
fn the_hashes_of_abc_in_fips_180() {
    for (hash, wanted) in ALL.into_iter().zip([
        "a9993e364706816aba3e25717850c26c9cd0d89d",
        "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7",
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
    ]) {
        let mut out = [0; 64];
        let size = hash.of(b"abc", &mut out);
        assert_eq!(text(&out[..size]), wanted);
        assert_eq!(wanted.len(), 2 * hash.size());
    }
    assert_eq!(text(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn hmac_of_rfc_4231_and_2202() {
    let mut out = [0; 64];
    for (hash, wanted) in [
        (Hash::Sha1, "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"),
        (Hash::Sha256, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"),
        (Hash::Sha384, "af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47e42ec3736322445e8e2240ca5e69e2c78b3239ecfab21649"),
    ] {
        let size = hmac(hash, b"Jefe", &[b"what do ya want ", b"for nothing?"], &mut out);
        assert_eq!(text(&out[..size]), wanted);
    }
    // A key longer than a block.
    let size = hmac(Hash::Sha256, &[0xaa; 131], &[b"Test Using Larger Than Block-Size Key - Hash Key First"], &mut out);
    assert_eq!(text(&out[..size]), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
}

#[test]
fn hmac_of_a_hidden_length_is_hmac() {
    let data: Vec<u8> = (0..700u32).map(|at| (at * 7) as u8).collect();
    for hash in [Hash::Sha1, Hash::Sha256] {
        for whole in [0, 1, 40, 64, 119, 255, 256, 300, 512, 700] {
            for size in whole - whole.min(255)..=whole {
                let (mut wanted, mut found) = ([0; 32], [0; 32]);
                hmac(hash, &data[..hash.size()], &[&data[..13], &data[..size]], &mut wanted);
                hmac_hidden(hash, &data[..hash.size()], &data[..13], &data[..whole], size, &mut found);
                assert_eq!(found, wanted, "{hash:?} {size} of {whole}");
            }
        }
    }
}

#[test]
fn aes_of_fips_197_and_its_modes() {
    let key = hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
    let clear: cipher::Block = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
    assert_eq!(text(&aes128(key[..16].try_into().unwrap(), &clear)), "69c4e0d86a7b0430d8cdb78070b4c55a");
    let aes = cipher::Aes::new(&key).unwrap();
    let mut block = clear;
    aes.encrypt(&mut block);
    assert_eq!(text(&block), "8ea2b7ca516745bfeafc49904b496089");
    aes.decrypt(&mut block);
    assert_eq!(block, clear);
    assert!(cipher::Aes::new(&key[..24]).is_none());
    // SP 800-38A F.2.1.
    let aes = cipher::Aes::new(&hex("2b7e151628aed2a6abf7158809cf4f3c")).unwrap();
    let iv = key[..16].try_into().unwrap();
    let clear = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
    let mut data = clear.clone();
    cipher::cbc_encrypt(&aes, &iv, &mut data);
    assert_eq!(text(&data), "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2");
    cipher::cbc_decrypt(&aes, &iv, &mut data);
    assert_eq!(data, clear);
}

#[test]
fn gcm_of_its_test_cases_4_and_16() {
    let clear = hex("d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39");
    let about = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
    let nonce = hex("cafebabefacedbaddecaf888").try_into().unwrap();
    for (key, sealed, tag) in [
        ("feffe9928665731c6d6a8f9467308308",
         "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e091",
         "5bc94fbc3221a5db94fae95ae7121a47"),
        ("feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308",
         "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662",
         "76fc6ece0f4e1768cddf8853bb2d551b"),
    ] {
        let gcm = cipher::Gcm::new(&hex(key)).unwrap();
        let mut data = clear.clone();
        assert_eq!(text(&gcm.seal(&nonce, &about, &mut data)), tag);
        assert_eq!(text(&data), sealed);
        assert!(!gcm.open(&nonce, &about[1..], &mut data, &hex(tag)));
        assert!(!gcm.open(&nonce, &about, &mut data, &hex(tag)[..15]));
        assert_eq!(text(&data), sealed);
        assert!(gcm.open(&nonce, &about, &mut data, &hex(tag)));
        assert_eq!(data, clear);
    }
}

#[test]
fn signatures_of_rfc_6979() {
    let private = hex("c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721");
    let public: [u8; 65] = p256_public(&private.clone().try_into().unwrap()).unwrap();
    assert_eq!(text(&public), "0460fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb67903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299");
    let signature: [u8; 64] = hex("efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8")
        .try_into().unwrap();
    let digest = sha256(b"sample");
    assert!(p256(&public, &digest, &signature));
    let mut der = [0; 104];
    let size = Key::new(Curve::P256, &private).unwrap().sign_der(&digest, &mut der).unwrap();
    assert_eq!(text(&der[5..37]), text(&signature[..32]));
    assert!(p256_der(&public, &digest, &der[..size]));
    for at in 0..64 {
        let mut wrong = signature;
        wrong[at] ^= 1;
        assert!(!p256(&public, &digest, &wrong));
    }
    assert!(!p256(&public, &sha256(b"other"), &signature));
    assert!(!p256(&[4; 65], &digest, &signature));
    assert!(!p256(&public, &digest, &[0; 64]));

    let private = hex("6b9d3dad2e1b8c1c05b19875b6659f4de23c3b667bf297ba9aa47740787137d896d5724e4c70a825f872c9ea60d2edf5");
    let key = Key::new(Curve::P384, &private).unwrap();
    let mut public = [0; 97];
    assert_eq!(key.public(&mut public), 97);
    // Every hash with it: one that is shorter than the curve too.
    for hash in ALL {
        let (mut digest, mut der) = ([0; 64], [0; 104]);
        let size = hash.of(b"sample", &mut digest);
        let signed = key.sign_der(&digest[..size], &mut der).unwrap();
        // The RFC's own r, where its hash is the one the number is drawn with.
        if hash == Hash::Sha384 {
            assert_eq!(text(&der[der[3] as usize + 4 - 48..][..4]), "94edbb92");
        }
        assert!(Curve::P384.verify_der(&public, &digest[..size], &der[..signed]), "{hash:?}");
        assert!(!Curve::P384.verify_der(&public, &[1; 48], &der[..signed]));
    }
}

#[test]
fn diffie_hellman_of_the_bluetooth_specification() {
    // Core v5.4 Vol 2 Part G 7.1.2.1.
    let one = hex("3f49f6d4a3c55f3874c9b3e3d2103f504aff607beb40b7995899b8a6cd3c1abd").try_into().unwrap();
    let two = hex("55188b3d32f6bb9a900afcfbeed4e72a59cb9ac2f19d7cfb6b4fdd49f47fc5fd").try_into().unwrap();
    let wanted = "ec0234a357c8ad05341010a60a397d9b99796b13b4f866f1868d34f373bfa698";
    assert_eq!(text(&p256_shared(&one, &p256_public(&two).unwrap()).unwrap()), wanted);
    assert_eq!(text(&p256_shared(&two, &p256_public(&one).unwrap()).unwrap()), wanted);
    // A point beside the curve, and numbers that are no keys.
    let mut point = p256_public(&two).unwrap();
    point[64] ^= 1;
    assert_eq!(p256_shared(&one, &point), None);
    assert_eq!(p256_shared(&one, &[0; 65]), None);
    assert_eq!(p256_public(&[0; 32]), None);
    assert_eq!(p256_public(&[0xff; 32]), None);
}

/// A key by OpenSSL, which signed sha512("hello") with it: `openssl genrsa 1024`.
mod rsa_key;

#[test]
fn rsa_signs_checks_and_encrypts() {
    let (modulus, private, signature) = (hex(rsa_key::MODULUS), hex(rsa_key::PRIVATE), hex(rsa_key::SIGNATURE));
    let public = RsaPublic::new(&modulus, &[1, 0, 1]).unwrap();
    let key = RsaPrivate::new(public.clone(), &private).unwrap();
    let mut out = vec![0; public.size()];
    for hash in ALL {
        let mut digest = [0; 64];
        let size = hash.of(b"hello", &mut digest);
        assert!(key.sign(hash, &digest[..size], &mut out));
        assert_eq!(out == signature, hash == Hash::Sha512);
        assert!(public.verify(hash, &digest[..size], &out));
        out[5] ^= 1;
        assert!(!public.verify(hash, &digest[..size], &out));
        assert!(!public.verify(hash, &digest[1..size], &signature));
    }
    // Not below the modulus.
    assert!(!public.verify(Hash::Sha512, &[0; 64], &vec![0xff; public.size()]));

    let mut next = 0u8;
    assert!(public.encrypt(&[7; 48], |bytes| bytes.iter_mut().for_each(|byte| { next = next.wrapping_add(85); *byte = next }), &mut out));
    let mut secret = [0; 48];
    assert!(key.decrypt(&mut out.clone(), &mut secret));
    assert_eq!(secret, [7; 48]);
    assert!(!key.decrypt(&mut out.clone(), &mut [0; 47]));
    assert!(!public.encrypt(&[7; 118], |_| (), &mut out));
    for (modulus, exponent) in [(&modulus[1..], &[1, 0, 1][..]), (&[0xff; 513], &[3]), (&modulus, &[1]), (&modulus, &[4]), (&[0xfe; 256], &[3])] {
        assert!(RsaPublic::new(modulus, exponent).is_none());
    }
}

#[test]
fn cmac_of_rfc_4493() {
    let key = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
    let message = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710");
    for (size, wanted) in [
        (0, "bb1d6929e95937287fa37d129b756746"),
        (16, "070a16b46b4d4144f79bdd9dd04a287c"),
        (40, "dfa66747de9ae63030ca32611497c827"),
        (64, "51f0bebf7e3b9d92fc49741779363cfe"),
    ] {
        for cut in 0..=size {
            assert_eq!(text(&cipher::cmac(&key, &[&message[..cut], &[], &message[cut..size]])), wanted);
        }
    }
}

#[test]
fn a_wrapped_key_of_rfc_3394() {
    let key = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
    let inside = hex("00112233445566778899aabbccddeeff");
    let mut data = vec![0; 8];
    data.extend(&inside);
    cipher::wrap(&key, &mut data);
    assert_eq!(text(&data), "1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5");
    for at in 0..data.len() {
        let mut changed = data.clone();
        changed[at] ^= 1;
        assert!(cipher::unwrap(&key, &mut changed).is_none());
    }
    for size in [0, 8, 20] {
        assert!(cipher::unwrap(&key, &mut data.clone()[..size]).is_none());
    }
    assert_eq!(cipher::unwrap(&key, &mut data).unwrap(), inside);
}
