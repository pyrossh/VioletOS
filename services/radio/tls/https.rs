//! The test of a connection: a number that nobody else gets (a UUID), over HTTPS, from a site whose
//! certificate is checked. If it comes, everything between here and the Internet works.
use super::{Anchor, Asked, Buffers, Session, Suite, SUITES};

/// ISRG Root X1, the authority of Let's Encrypt.
pub const ROOT: &[u8] = include_bytes!("isrg-root-x1.der");
pub const HOST: &str = "www.uuidgenerator.net";
const REQUEST: &[u8] = b"GET /api/version4 HTTP/1.1\r\nHost: www.uuidgenerator.net\r\nUser-Agent: VioletOS/1.0\r\nAccept: text/plain\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
/// ECDHE and AES-128 in GCM mode, which every server has.
const OFFERED: &[Suite] = &[SUITES[0], SUITES[1]];
/// The most its headers may be.
const HEADERS: usize = 16 * 1024;

/// A connection to the server, in the open.
pub trait Line {
    /// How many bytes came, at least one. None once it is broken.
    fn read(&mut self, out: &mut [u8]) -> Option<usize>;
    fn write(&mut self, bytes: &[u8]) -> Option<usize>;
}

/// The UUID, from a server that `root` signed for. `seed` is 32 random bytes, `unix` the time.
pub fn uuid(line: &mut dyn Line, buffers: &mut Buffers, root: &[u8], seed: &[u8; 32], unix: u64) -> Option<[u8; 36]> {
    let asked = Asked { host: HOST.as_bytes(), anchor: Anchor::new(root)?, suites: OFFERED, protocol: Some(b"http/1.1"), identity: None, unix };
    let mut page = Page { line, session: Session::new(buffers, asked, seed)?, bytes: [0; 512], from: 0, until: 0 };
    let mut body = [0; 38];
    let size = page.fetch(&mut body);
    // If it was the server's fault, it hears why.
    page.send();
    let size = size?;
    let text = &body[..size];
    let text = text.strip_suffix(b"\n").unwrap_or(text);
    let text: &[u8; 36] = text.strip_suffix(b"\r").unwrap_or(text).try_into().ok()?;
    let good = text.iter().enumerate().all(|(at, byte)| match at {
        8 | 13 | 18 | 23 => *byte == b'-',
        14 => *byte == b'4',
        19 => b"89abAB".contains(byte),
        _ => byte.is_ascii_hexdigit(),
    });
    good.then_some(*text)
}

struct Page<'a> {
    line: &'a mut dyn Line,
    session: Session<'a>,
    bytes: [u8; 512],
    from: usize,
    until: usize,
}
impl Page<'_> {
    fn send(&mut self) -> Option<()> {
        let mut bytes = [0; 1024];
        loop {
            let size = self.session.output(&mut bytes);
            if size == 0 {
                return Some(());
            }
            let mut left = &bytes[..size];
            while !left.is_empty() {
                left = &left[self.line.write(left).filter(|&size| size > 0)?..];
            }
        }
    }
    /// Sends what waits, and takes in what comes. None once nothing more can.
    fn more(&mut self) -> Option<()> {
        self.send()?;
        let mut bytes = [0; 1024];
        let size = self.line.read(&mut bytes).filter(|&size| size > 0 && !self.session.ended())?;
        self.session.input(&bytes[..size]);
        Some(())
    }
    /// The next byte. None at the end, or if something is wrong.
    fn byte(&mut self) -> Option<u8> {
        while self.from == self.until {
            (self.from, self.until) = (0, self.session.read(&mut self.bytes));
            if self.until == 0 {
                if self.session.ended() {
                    return None;
                }
                self.more()?;
            }
        }
        self.from += 1;
        Some(self.bytes[self.from - 1])
    }
    /// The next line of the headers, without its end: as much as `out` holds, and its whole size.
    fn line(&mut self, out: &mut [u8]) -> Option<usize> {
        let (mut size, mut last) = (0, 0);
        loop {
            let byte = self.byte()?;
            if (last, byte) == (b'\r', b'\n') {
                return Some(size - 1);
            }
            if let Some(out) = out.get_mut(size) {
                *out = byte;
            }
            (size, last) = (size + 1, byte);
            if size > HEADERS {
                return None;
            }
        }
    }
    /// Asks for the page: its body's size, if all is well and `body` has room for it.
    fn fetch(&mut self, body: &mut [u8]) -> Option<usize> {
        while !self.session.established() {
            self.more()?;
        }
        if !self.session.write(REQUEST) {
            return None;
        }
        let mut line = [0; 64];
        let size = self.line(&mut line)?;
        if size < 12 || !(line.starts_with(b"HTTP/1.0 200 ") || line.starts_with(b"HTTP/1.1 200 ")) {
            return None;
        }
        let (mut length, mut chunked, mut all) = (None, false, size);
        loop {
            let size = self.line(&mut line)?;
            all += size + 2;
            if size == 0 {
                break;
            }
            if all > HEADERS {
                return None;
            }
            let text = &line[..size.min(line.len())];
            let (name, value) = text.split_at(text.iter().position(|&byte| byte == b':').unwrap_or(text.len()));
            let value = value.get(1..).unwrap_or(&[]).trim_ascii_start();
            if name.eq_ignore_ascii_case(b"content-length") {
                if length.is_some() || value.is_empty() {
                    return None;
                }
                let number = value.iter().try_fold(0, |all: usize, byte| byte.is_ascii_digit().then(|| all.checked_mul(10)?.checked_add(usize::from(byte - b'0')))?)?;
                length = Some(number).filter(|&number| number <= body.len() && size <= line.len());
                length?;
            } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
                if chunked || !value.eq_ignore_ascii_case(b"chunked") {
                    return None;
                }
                chunked = true;
            }
        }
        match (chunked, length) {
            (true, Some(_)) => None,
            (true, None) => self.chunks(body),
            (false, Some(length)) => self.exact(&mut body[..length]).map(|()| length),
            (false, None) => {
                // The body goes on until the server says that all is said.
                for at in 0..=body.len() {
                    match self.byte() {
                        Some(byte) => *body.get_mut(at)? = byte,
                        None => return self.session.closed().then_some(at),
                    }
                }
                None
            }
        }
    }
    fn exact(&mut self, out: &mut [u8]) -> Option<()> {
        out.iter_mut().try_for_each(|out| self.byte().map(|byte| *out = byte))
    }
    fn chunks(&mut self, body: &mut [u8]) -> Option<usize> {
        let mut used = 0;
        loop {
            let mut line = [0; 4];
            let digits = self.line(&mut line)?;
            let text = core::str::from_utf8(line.get(..digits)?).ok().filter(|text| !text.starts_with('+'))?;
            let count = usize::from_str_radix(text, 16).ok()?;
            if count == 0 {
                return Some(used);
            }
            self.exact(body.get_mut(used..used + count)?)?;
            used += count;
            let mut end = [0; 2];
            self.exact(&mut end)?;
            if end != *b"\r\n" {
                return None;
            }
        }
    }
}
