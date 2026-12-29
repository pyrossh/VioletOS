//! Radio's TLS client (..) with a server of its own kind (server.rs): every suite, and that whatever is
//! changed on the way ends it. test_tls.py makes the certificates (`TLS_PKI`), and has OpenSSL as the server.
#[path = "../mod.rs"]
mod tls;
mod server;
use crypto::{Curve, Hash};
use server::Server;
use tls::{alert, certificate, message, Anchor, Asked, Buffers, Exchange, Identity, Session, Suite, BY_ECDSA, HANDSHAKE, SUITES};

const HOST: &str = "www.uuidgenerator.net";

fn file(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/{name}", std::env::var("TLS_PKI").expect("TLS_PKI (test_tls.py sets it)"))).unwrap()
}
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}
/// A server with an RSA key, or one with an EC key and a chain of two.
fn server(ec: bool) -> Server {
    if ec {
        Server::new(vec![file("ec.der"), file("between.der")], &file("ec.key.der"), [3; 32])
    } else {
        Server::new(vec![file("rsa.der")], &file("rsa.key.der"), [3; 32])
    }
}
fn asked<'a>(root: &'a [u8], suites: &'static [Suite], identity: Option<Identity<'a>>) -> Asked<'a> {
    Asked { host: HOST.as_bytes(), anchor: Anchor::new(root).unwrap(), suites, protocol: None, identity, unix: now() }
}
/// Lets both talk until neither has more to say, the server's bytes changed by `change`.
fn talk(session: &mut Session, server: &mut Server, mut change: impl FnMut(&mut Vec<u8>)) {
    loop {
        let mut bytes = vec![0; 9000];
        let size = session.output(&mut bytes);
        server.input(&bytes[..size]);
        let mut answer = server.output();
        if size == 0 && answer.is_empty() {
            return;
        }
        change(&mut answer);
        // In pieces that keep to nothing
        answer.chunks(701).for_each(|piece| _ = session.input(piece));
    }
}
fn all(session: &mut Session) -> Vec<Vec<u8>> {
    let mut all = Vec::new();
    loop {
        let mut one = vec![0; 20000];
        match session.read(&mut one) {
            0 => return all,
            size => all.push(one[..size].to_vec()),
        }
    }
}

#[test]
fn every_suite_with_every_choice() {
    let (root, mut buffers) = (file("root.der"), Box::new(Buffers::new()));
    for suite in &SUITES {
        let suites = std::slice::from_ref(suite);
        for (curve, hash, extended, identity) in [
            (Curve::P256, Hash::Sha256, true, None),
            (Curve::P384, Hash::Sha384, false, Some("client-ec")),
            (Curve::P256, Hash::Sha512, true, Some("client-rsa")),
            (Curve::P384, Hash::Sha224, true, Some("client-p384")),
        ] {
            let mut server = server(suite.exchange == Exchange::Signed(BY_ECDSA));
            (server.curve, server.hash, server.extended) = (curve, hash, extended);
            server.client = identity.map(|_| (root.clone(), &b"phone"[..]));
            let own = identity.map(|name| (file(&format!("{name}.der")), file(&format!("{name}.key.der"))));
            let own = own.as_ref().map(|(certificate, key)| Identity::new(certificate, key).unwrap());
            let mut session = Session::new(&mut buffers, asked(&root, suites, own), &[9; 32]).unwrap();
            assert!(!session.established() && !session.write(b"early") && !session.export(b"key", &mut [0; 8]));
            talk(&mut session, &mut server, |_| {});
            assert!(session.established() && server.up, "{suite:x?} {curve:?} {hash:?} {extended} {identity:?}: {} {:?}", session.error(), server.alert);
            let (mut ours, mut theirs) = ([0; 64], [0; 64]);
            assert!(session.export(b"client EAP encryption", &mut ours));
            server.export(b"client EAP encryption", &mut theirs);
            assert_eq!(ours, theirs);
            // Two records are two reads, also where one has nothing in it.
            for size in [1, 15, 16, 17, 4000] {
                assert!(session.write(&vec![size as u8; size]));
            }
            [&b"one"[..], b"", &[7; 16384], b"two"].into_iter().for_each(|data| server.say(tls::DATA, data));
            talk(&mut session, &mut server, |_| {});
            for size in [1, 15, 16, 17, 4000] {
                assert_eq!(server.read().unwrap(), vec![size as u8; size]);
            }
            assert_eq!(all(&mut session), [&b"one"[..], &[7; 16384], b"two"]);
            // It asks for a new handshake, gets none, and says goodbye.
            server.say(HANDSHAKE, &[message::HELLO_REQUEST, 0, 0, 0]);
            talk(&mut session, &mut server, |_| {});
            assert_eq!(server.alert, Some(alert::NO_RENEGOTIATION));
            server.say(tls::ALERT, &[1, alert::CLOSE_NOTIFY]);
            talk(&mut session, &mut server, |_| {});
            assert!(session.closed() && session.error() == 0 && !session.input(b"more"));
        }
    }
}

/// A read takes what fits, and the next goes on in the same record.
#[test]
fn reads_in_parts() {
    let (root, mut buffers, mut server) = (file("root.der"), Box::new(Buffers::new()), server(true));
    let mut session = Session::new(&mut buffers, asked(&root, &SUITES, None), &[9; 32]).unwrap();
    talk(&mut session, &mut server, |_| {});
    server.say(tls::DATA, b"first");
    server.say(tls::DATA, b"second");
    talk(&mut session, &mut server, |_| {});
    let mut four = [0; 4];
    let mut parts = Vec::new();
    while let size @ 1.. = session.read(&mut four) {
        parts.push(four[..size].to_vec());
    }
    assert_eq!(parts, [&b"firs"[..], b"t", b"seco", b"nd"]);
}

/// A bit changed anywhere in what the server says ends the connection, without data and without a panic.
#[test]
fn any_change_ends_it() {
    let (root, mut buffers) = (file("root.der"), Box::new(Buffers::new()));
    let mut numbers = tls::secret::Random([5; 32]);
    for suite in [&SUITES[0], &SUITES[3], &SUITES[5], &SUITES[7], &SUITES[10], &SUITES[14]] {
        for round in 0..150 {
            let mut server = server(suite.exchange == Exchange::Signed(BY_ECDSA));
            let mut session = Session::new(&mut buffers, asked(&root, std::slice::from_ref(suite), None), &[round; 32]).unwrap();
            let mut random = [0; 5];
            numbers.fill(&mut random);
            let (which, place) = (random[0] % 3, u32::from_le_bytes([random[1], random[2], random[3], 0]) as usize);
            let (mut turn, mut changed) = (0, false);
            let mut change = |bytes: &mut Vec<u8>| {
                if turn == which && !bytes.is_empty() {
                    let place = place % bytes.len();
                    // The version of the very first record may be an older one.
                    changed = place != 2;
                    bytes[place] ^= if changed { 1 << (random[4] % 8) } else { 0 };
                }
                turn += u8::from(!bytes.is_empty());
            };
            talk(&mut session, &mut server, &mut change);
            server.up.then(|| server.say(tls::DATA, b"after"));
            talk(&mut session, &mut server, &mut change);
            // Data after the handshake is the third thing it says. A record that got longer still waits for the rest.
            assert_eq!(all(&mut session), if changed { vec![] } else { vec![b"after"] }, "{suite:x?} {round} {which} {place}");
            assert!(!changed || which == 2 || !session.established(), "{suite:x?} {round} {which} {place}");
        }
    }
}

#[test]
fn certificates_that_do_not_count() {
    let (root, chain) = (file("root.der"), |names: &[&str]| {
        names.iter().fold(Vec::new(), |mut all, name| {
            let one = file(&format!("{name}.der"));
            all.extend_from_slice(&(one.len() as u32).to_be_bytes()[1..]);
            all.extend_from_slice(&one);
            all
        })
    });
    let anchor = Anchor::new(&root).unwrap();
    let check = |names: &[&str], host: &str, unix: u64| certificate::check(&chain(names), &anchor, host.as_bytes(), unix).map(|own| own.server);
    assert_eq!(check(&["ec", "between"], HOST, now()), Ok(true));
    assert_eq!(check(&["rsa"], HOST, now()), Ok(true));
    // What comes after the one the authority signed does not matter, and its own may be there too.
    assert_eq!(check(&["rsa", "stranger"], HOST, now()), Ok(true));
    assert_eq!(check(&["ec", "between", "root"], HOST, now()), Ok(true));
    // Under authorities that say how many may follow
    assert_eq!(check(&["deep", "below", "last", "root"], HOST, now()), Ok(true));
    assert_eq!(check(&["deeper", "under", "below", "last"], HOST, now()), Err(alert::BAD_CERTIFICATE));
    // Not in the order it goes, or not all of them
    assert_eq!(check(&["between", "ec"], HOST, now()), Err(alert::BAD_CERTIFICATE));
    assert_eq!(check(&["ec"], HOST, now()), Err(alert::UNKNOWN_CA));
    assert_eq!(check(&["ec", "rsa"], HOST, now()), Err(alert::UNKNOWN_CA));
    assert_eq!(check(&["unknown"], HOST, now()), Err(alert::UNKNOWN_CA));
    assert_eq!(check(&["unknown", "stranger"], HOST, now()), Err(alert::UNKNOWN_CA));
    // The name of our authority and another key
    assert_eq!(check(&["forged"], HOST, now()), Err(alert::UNKNOWN_CA));
    // Signed by a server's certificate
    assert_eq!(check(&["child", "rsa"], HOST, now()), Err(alert::BAD_CERTIFICATE));
    assert_eq!(check(&["wrongname"], HOST, now()), Err(alert::BAD_CERTIFICATE));
    assert_eq!(check(&["strange"], HOST, now()), Err(alert::UNSUPPORTED_CERTIFICATE));
    assert_eq!(check(&["client-rsa"], "phone", now()), Ok(false));
    assert_eq!(check(&["rsa"], HOST, now() + 10 * 86_400), Err(alert::CERTIFICATE_EXPIRED));
    assert_eq!(check(&["rsa"], HOST, now() - 10 * 86_400), Err(alert::CERTIFICATE_EXPIRED));
    assert_eq!(check(&[], HOST, now()), Err(alert::DECODE_ERROR));
    // Signed with SHA-1, by either kind of key, and a key that is too short
    assert_eq!(check(&["old"], HOST, now()), Err(alert::UNKNOWN_CA));
    assert_eq!(check(&["oldec", "between"], HOST, now()), Err(alert::BAD_CERTIFICATE));
    assert_eq!(check(&["short"], HOST, now()), Err(alert::BAD_CERTIFICATE));
    // Under an authority that may sign for other names, or not for servers
    assert_eq!(check(&["abroad", "branch"], HOST, now()), Err(alert::UNSUPPORTED_CERTIFICATE));
    assert_eq!(check(&["person", "people"], HOST, now()), Err(alert::BAD_CERTIFICATE));
    assert_eq!(check(&["server", "servers"], HOST, now()), Ok(true));
    // One part of a name for the star
    for (host, good) in [("a.wild.test", true), ("A.Wild.Test", true), ("a.b.wild.test", false), ("wild.test", false), (".wild.test", false), ("star", false), ("exact.test", true)] {
        assert_eq!(check(&["star"], host, now()).is_ok(), good, "{host}");
    }
    // A common name is one only where there are no others.
    assert!(check(&["wrongname"], "wrongname", now()).is_err() && check(&["client-rsa"], "phone", now()).is_ok());
    // No authority: a server's own, and what is none
    assert!(Anchor::new(&file("rsa.der")).is_none() && Anchor::new(&root[1..]).is_none() && Anchor::new(&[&root[..], &[0]].concat()).is_none());
}

/// It never said that it takes SHA-1 for what proves the server's key.
#[test]
fn a_server_that_signs_with_sha1() {
    let (root, mut buffers) = (file("root.der"), Box::new(Buffers::new()));
    for ec in [true, false] {
        let mut server = server(ec);
        server.hash = Hash::Sha1;
        let mut session = Session::new(&mut buffers, asked(&root, &SUITES[usize::from(!ec)..], None), &[9; 32]).unwrap();
        talk(&mut session, &mut server, |_| {});
        assert!(!session.established() && !server.up && session.error() == i32::from(alert::ILLEGAL_PARAMETER), "{ec}");
    }
}

/// What a server says after a fatal alert does not make it a good end.
#[test]
fn nothing_after_a_fatal_alert() {
    let (root, mut buffers, mut server) = (file("root.der"), Box::new(Buffers::new()), server(true));
    let mut session = Session::new(&mut buffers, asked(&root, &SUITES, None), &[9; 32]).unwrap();
    talk(&mut session, &mut server, |_| {});
    server.say(tls::ALERT, &[2, alert::INTERNAL_ERROR, 1, alert::CLOSE_NOTIFY]);
    talk(&mut session, &mut server, |_| {});
    assert!(session.ended() && !session.closed() && session.error() == 256 + i32::from(alert::INTERNAL_ERROR));
}

/// Nothing that is cut off or changed gets through, and nothing panics.
#[test]
fn a_changed_certificate_is_none() {
    let root = file("root.der");
    let anchor = Anchor::new(&root).unwrap();
    for name in ["rsa", "star"] {
        let own = file(&format!("{name}.der"));
        for at in 0..8 * own.len() {
            let mut one = own.clone();
            one[at / 8] ^= 1 << (at % 8);
            let chain = [&(one.len() as u32).to_be_bytes()[1..], &one].concat();
            assert!(certificate::check(&chain, &anchor, HOST.as_bytes(), now()).is_err(), "{name} {at}");
            let _ = Anchor::new(&one);
        }
        (0..own.len()).for_each(|size| assert!(Anchor::new(&own[..size]).is_none()));
    }
}

#[test]
fn keys_in_every_form() {
    for (kind, curve) in [("client-ec", true), ("client-p384", true), ("client-rsa", false)] {
        for form in ["key", "pkcs8"] {
            let key = file(&format!("{kind}.{form}.der"));
            let read = tls::identity::Private::read(&key).unwrap();
            assert_eq!(matches!(read, tls::identity::Private::Ec(_)), curve);
            (0..key.len().min(60)).for_each(|size| assert!(tls::identity::Private::read(&key[..size]).is_none()));
        }
    }
}
