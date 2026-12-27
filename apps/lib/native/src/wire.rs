//! What net.rs hands over between the standard library's sockets and the
//! runtime's: addresses, the numbers of options, and the question and answer
//! that make a name an address. Pure, tested on the host (`cargo test -p
//! violet-native`, in make test-unit).
use crate::ops;

/// Address families as `hermit-abi` numbers them.
pub const AF_INET: u8 = 3;
pub const AF_INET6: u8 = 1;
/// The bytes of its `sockaddr_in` and `sockaddr_in6`: a length and a family,
/// one byte each, where the runtime's has the family in two; then the same.
pub const SOCKADDR_IN: usize = 16;
pub const SOCKADDR_IN6: usize = 28;

pub const SOL_SOCKET: i32 = 4095;
pub const SO_RCVTIMEO: i32 = 0x1006;
pub const SO_ERROR: i32 = 0x1007;
pub const MSG_PEEK: i32 = 1;

/// An address as the runtime takes and gives it.
pub type Address = [u8; ops::ADDRESS_BYTES];

/// The runtime's address for the standard library's, or None: no address, or
/// none of a family there is.
pub fn to_runtime(theirs: &[u8]) -> Option<Address> {
    let (family, bytes) = match *theirs.get(1)? {
        AF_INET => (ops::IPV4, SOCKADDR_IN),
        AF_INET6 => (ops::IPV6, SOCKADDR_IN6),
        _ => return None,
    };
    let body = theirs.get(2..bytes)?;
    let mut own = blank();
    own[..2].copy_from_slice(&(family as u16).to_le_bytes());
    own[2..bytes].copy_from_slice(body);
    Some(own)
}

/// An address the runtime is to fill in.
pub fn blank() -> Address {
    let mut own = [0; ops::ADDRESS_BYTES];
    own[ops::ADDRESS_LENGTH..].copy_from_slice(&(ops::ADDRESS_LENGTH as u32).to_le_bytes());
    own
}

/// The standard library's address for the runtime's, and its length (0: the
/// runtime gave none).
pub fn from_runtime(own: &Address) -> ([u8; SOCKADDR_IN6], usize) {
    let mut theirs = [0; SOCKADDR_IN6];
    let (family, bytes) = match u32::from(u16::from_le_bytes([own[0], own[1]])) {
        ops::IPV4 => (AF_INET, SOCKADDR_IN),
        ops::IPV6 => (AF_INET6, SOCKADDR_IN6),
        _ => return (theirs, 0),
    };
    theirs[2..bytes].copy_from_slice(&own[2..bytes]);
    (theirs[0], theirs[1]) = (bytes as u8, family);
    (theirs, bytes)
}

/// The longest question and answer.
pub const DNS_BYTES: usize = 512;
/// The resolver programs ask (runtime/open/sockets.rs `NAMESERVER`), port 53.
pub const RESOLVER: [u8; 4] = [10, 0, 0, 53];

/// The question for `name`'s IPv4 address, and its length. None: not a name.
pub fn question(id: u16, name: &[u8]) -> Option<([u8; DNS_BYTES], usize)> {
    let name = name.strip_suffix(b".").unwrap_or(name);
    if name.is_empty() || name.len() > 253 {
        return None;
    }
    let mut q = [0; DNS_BYTES];
    q[..2].copy_from_slice(&id.to_be_bytes());
    q[2] = 1; // recursion is wanted
    q[5] = 1; // one question
    let mut at = 12;
    for label in name.split(|&c| c == b'.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        q[at] = label.len() as u8;
        q[at + 1..][..label.len()].copy_from_slice(label);
        at += 1 + label.len();
    }
    // The root, then type A, class IN.
    q[at..at + 5].copy_from_slice(&[0, 0, 1, 0, 1]);
    Some((q, at + 5))
}

/// Past the name at `at` of `m`.
fn past_name(m: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *m.get(at)? {
            0 => return Some(at + 1),
            n if n & 0xc0 == 0xc0 => return Some(at + 2),
            n => at += 1 + usize::from(n),
        }
    }
}

/// What came back to question `id`.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    /// Not the answer to this question.
    Other,
    /// The name has no address, or there is no answer now (`again`).
    None { again: bool },
    Address([u8; 4]),
}

pub fn reply(id: u16, m: &[u8]) -> Reply {
    if m.len() < 12 || m[..2] != id.to_be_bytes() || m[2] & 0x80 == 0 {
        return Reply::Other;
    }
    let code = m[3] & 0xf;
    if code != 0 {
        return Reply::None { again: code == 2 };
    }
    let count = |at: usize| u16::from_be_bytes([m[at], m[at + 1]]);
    let find = || {
        let mut at = 12;
        for _ in 0..count(4) {
            at = past_name(m, at)? + 4;
        }
        for _ in 0..count(6) {
            at = past_name(m, at)?;
            let head = m.get(at..at + 10)?;
            let bytes = usize::from(u16::from_be_bytes([head[8], head[9]]));
            let data = m.get(at + 10..at + 10 + bytes)?;
            if head[..4] == [0, 1, 0, 1] && bytes == 4 {
                return data.try_into().ok();
            }
            at += 10 + bytes;
        }
        None
    };
    find().map_or(Reply::None { again: false }, Reply::Address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_go_over_and_come_back() {
        let v4 = [0, AF_INET, 0x1f, 0x90, 10, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0];
        let own = to_runtime(&v4).unwrap();
        assert_eq!(own[..8], [2, 0, 0x1f, 0x90, 10, 0, 0, 9]);
        assert_eq!(own[ops::ADDRESS_LENGTH..], [28, 0, 0, 0]);
        let (back, n) = from_runtime(&own);
        assert_eq!((n, back[0], &back[1..16]), (16, 16, &v4[1..]));
        let mut v6 = [7u8; 28];
        v6[1] = AF_INET6;
        let own = to_runtime(&v6).unwrap();
        assert_eq!((&own[..2], &own[2..28]), (&[10u8, 0][..], &v6[2..]));
        let (back, n) = from_runtime(&own);
        assert_eq!((n, back[0], &back[1..]), (28, 28, &v6[1..]));
        // Nothing given, too short, a family there is not.
        for bad in [&[][..], &v4[..15], &v6[..27], &[0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]] {
            assert_eq!(to_runtime(bad), None);
        }
        assert_eq!(from_runtime(&blank()).1, 0);
    }

    #[test]
    fn a_name_is_asked_for() {
        let (q, n) = question(0x1234, b"example.org.").unwrap();
        assert_eq!(&q[..12], &[0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&q[12..n], b"\x07example\x03org\0\0\x01\0\x01");
        let long = [b'a'; 64];
        for bad in [&b""[..], b".", b"a..b", b".a", &long] {
            assert_eq!(question(1, bad), None, "{bad:?}");
        }
        // The longest name fits.
        let mut most = [b'a'; 253];
        for at in [63, 127, 191] {
            most[at] = b'.';
        }
        assert_eq!(question(1, &most).unwrap().1, 12 + 255 + 4);
    }

    fn answer(id: u16, code: u8, records: &[(u8, &[u8])]) -> std::vec::Vec<u8> {
        let (q, n) = question(id, b"example.org").unwrap();
        let mut m = q[..n].to_vec();
        (m[2], m[3], m[7]) = (0x81, 0x80 | code, records.len() as u8);
        for (kind, data) in records {
            m.extend([0xc0, 12, 0, *kind, 0, 1, 0, 0, 0, 60, 0, data.len() as u8]);
            m.extend(*data);
        }
        m
    }

    #[test]
    fn and_the_answer_is_read() {
        assert_eq!(reply(7, &answer(7, 0, &[(1, &[198, 18, 0, 1])])), Reply::Address([198, 18, 0, 1]));
        // Behind another name for it.
        assert_eq!(reply(7, &answer(7, 0, &[(5, b"\x01w\xc0\x0c"), (1, &[1, 2, 3, 4])])), Reply::Address([1, 2, 3, 4]));
        assert_eq!(reply(7, &answer(7, 0, &[])), Reply::None { again: false });
        assert_eq!(reply(7, &answer(7, 3, &[])), Reply::None { again: false });
        assert_eq!(reply(7, &answer(7, 2, &[])), Reply::None { again: true });
        // Another's answer, and a question.
        assert_eq!(reply(8, &answer(7, 0, &[(1, &[1, 2, 3, 4])])), Reply::Other);
        assert_eq!(reply(7, &question(7, b"a").unwrap().0), Reply::Other);
        // Cut anywhere, and with any one byte changed: an answer, never a fault.
        let whole = answer(7, 0, &[(5, b"\x01w\xc0\x0c"), (1, &[1, 2, 3, 4])]);
        for n in 0..whole.len() {
            assert!(!matches!(reply(7, &whole[..n]), Reply::Address(_)));
            for v in [0, 0x3f, 0xc0, 0xff] {
                let mut m = whole.clone();
                m[n] = v;
                reply(7, &m);
            }
        }
    }
}
