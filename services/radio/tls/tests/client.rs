//! Radio's TLS client (..) as a program, for test_tls.py to connect to an OpenSSL server:
//!
//!   client PORT ROOT.der uuid
//!   client PORT ROOT.der HOST all|SUITE,SUITE… [CERTIFICATE.der KEY.der]
//!
//! The second prints key material (RFC 5705), says `ping`, and prints all that comes until the server says
//! goodbye. If something is wrong, it prints the reason (`Session::error`) instead.
#[path = "../mod.rs"]
mod tls;
use std::io::{Read, Write};
use std::net::TcpStream;
use tls::{https, Anchor, Asked, Buffers, Identity, Session, Suite, SUITES};

struct Line(TcpStream);
impl https::Line for Line {
    fn read(&mut self, out: &mut [u8]) -> Option<usize> {
        self.0.read(out).ok()
    }
    fn write(&mut self, bytes: &[u8]) -> Option<usize> {
        self.0.write(bytes).ok()
    }
}
fn send(session: &mut Session, line: &mut TcpStream) {
    let mut bytes = [0; 777];
    loop {
        match session.output(&mut bytes) {
            0 => return,
            size => _ = line.write_all(&bytes[..size]),
        }
    }
}

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let mut line = TcpStream::connect(("127.0.0.1", words[0].parse().unwrap())).unwrap();
    let root = std::fs::read(&words[1]).unwrap();
    let mut seed = [0; 32];
    std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut seed).unwrap();
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let mut buffers = Box::new(Buffers::new());
    if words[2] == "uuid" {
        let Some(uuid) = https::uuid(&mut Line(line), &mut buffers, &root, &seed, unix) else { std::process::exit(1) };
        println!("{}", String::from_utf8_lossy(&uuid));
        return;
    }
    let suites: Vec<Suite> = SUITES.into_iter().filter(|suite| words[3] == "all" || words[3].split(',').any(|word| word == format!("{:04x}", suite.number))).collect();
    let files: Vec<Vec<u8>> = words[4..].iter().map(|file| std::fs::read(file).unwrap()).collect();
    let identity = files.first().map(|certificate| Identity::new(certificate, &files[1]).expect("an identity"));
    let asked = Asked { host: words[2].as_bytes(), anchor: Anchor::new(&root).expect("an authority"), suites: suites.leak(), protocol: None, identity, unix };
    let mut session = Session::new(&mut buffers, asked, &seed).unwrap();
    let (mut said, mut all, mut bytes) = (false, Vec::new(), [0; 4096]);
    let mut material = [0; 64];
    while !session.ended() {
        if session.established() && !said {
            assert!(session.export(b"client EAP encryption", &mut material) && session.write(b"ping\n"));
            println!("{}", material.iter().map(|byte| format!("{byte:02X}")).collect::<String>());
            said = true;
        }
        send(&mut session, &mut line);
        match line.read(&mut bytes) {
            Ok(size) if size > 0 => _ = session.input(&bytes[..size]),
            _ => break,
        }
        loop {
            match session.read(&mut bytes) {
                0 => break,
                size => all.extend_from_slice(&bytes[..size]),
            }
        }
    }
    send(&mut session, &mut line);
    if !said || !session.closed() {
        println!("{}", session.error());
        std::process::exit(1);
    }
    print!("{}", String::from_utf8_lossy(&all));
}
