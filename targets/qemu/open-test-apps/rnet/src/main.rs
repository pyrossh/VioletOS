//! Fetches a web page over TCP with Rust's standard library.
#[cfg(target_os = "hermit")]
extern crate violet_native as _;

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

fn main() {
    let start = Instant::now();
    let address = "example.com:80".to_socket_addrs().unwrap().next().unwrap();
    println!("rnet: resolving example.com -> {}", address.ip());
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(20)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    stream.write_all(b"GET / HTTP/1.0\r\nHost: example.com\r\nConnection: close\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap_or("?");
    let title = body.split_once("<title>").and_then(|(_, rest)| rest.split_once("</title>")).map_or("", |(title, _)| title);
    println!("rnet: HTTP {status}, {} bytes, title '{title}'", body.len());
    println!("rnet: done in {:.1} s", start.elapsed().as_secs_f32());
}
