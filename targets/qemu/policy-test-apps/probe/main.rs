//! The capability policy from inside an app (targets/qemu/test_system.py).
//! No manifest, so it may use only its own /data, the screen, touch and the
//! unprivileged /dev/violet/sys commands. Each check prints a line; any
//! "policy: FAIL" fails the test.
use std::ffi::CString;
use std::fs;
use std::io::{Error, Read, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const ENOENT: i32 = 2;
const EBADF: i32 = 9;
const EACCES: i32 = 13;
const EROFS: i32 = 30;
const O_RDONLY: i32 = 0;
const O_RDWR: i32 = 2;
const O_CREAT: i32 = 0o100;
const O_TRUNC: i32 = 0o1000;
const AF_INET: i32 = 2;
const SOCK_STREAM: i32 = 1;
const SOCK_DGRAM: i32 = 2;

// The calls themselves: std adds flags, or refuses the odd ones before the kernel sees them.
extern "C" {
    fn open(path: *const std::ffi::c_char, flags: i32, ...) -> i32;
    fn write(fd: i32, data: *const u8, len: usize) -> isize;
    fn ftruncate(fd: i32, len: i64) -> i32;
    fn truncate(path: *const std::ffi::c_char, len: i64) -> i32;
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
}

fn descriptor(fd: i32) -> Result<OwnedFd> {
    if fd < 0 { Err(Error::last_os_error()) } else { Ok(unsafe { OwnedFd::from_raw_fd(fd) }) }
}
fn done(result: i64) -> Result<()> {
    if result < 0 { Err(Error::last_os_error()) } else { Ok(()) }
}
fn raw_open(path: &str, flags: i32) -> Result<OwnedFd> {
    let path = CString::new(path).unwrap();
    descriptor(unsafe { open(path.as_ptr(), flags, 0o777) })
}
fn put(path: &str) -> Result<()> {
    fs::write(path, "x")
}
fn get(path: &str) -> Result<()> {
    fs::read(path).map(drop)
}
fn errno<T>(result: Result<T>) -> i32 {
    result.map_or_else(|e| e.raw_os_error().unwrap_or(-1), |_| 0)
}

fn sys_command(line: &str) -> String {
    let mut f = fs::OpenOptions::new().read(true).write(true).open("/dev/violet/sys").unwrap();
    f.write_all(format!("{line}\n").as_bytes()).unwrap();
    let mut answer = vec![0; 4096];
    let n = f.read(&mut answer).unwrap();
    String::from_utf8_lossy(&answer[..n]).trim().to_string()
}

#[derive(Default)]
struct Checks {
    run: u32,
    failed: u32,
}

impl Checks {
    fn check(&mut self, ok: bool, why: impl FnOnce() -> String) {
        self.run += 1;
        if !ok {
            self.failed += 1;
            println!("policy: FAIL {}", why());
        }
    }
    /// More than one `codes`: a write to /apps, /bin or / may be refused by
    /// Violet Shield (EACCES) before the policy (EROFS) sees it.
    fn expect<T>(&mut self, what: &str, codes: &[i32], result: Result<T>) {
        let got = errno(result);
        self.check(codes.contains(&got), || format!("{what}: errno {got}, expected {codes:?}"));
    }
}

fn main() {
    let mut c = Checks::default();
    // Its own /data.
    c.expect("write own file", &[0], put("/data/probe"));
    c.expect("write own dotted file", &[0], put("/data/probe.state"));
    c.expect("read own file", &[0], get("/data/probe"));
    // Another app's files do not exist, and cannot be made or removed.
    for path in ["/data/victim", "/data/victim.keys", "/data/networks", "/data/agent", "/data/.settings", "/data/.grants", "/data/.shield-mode", "/data/.lock"] {
        c.expect(&format!("read {path}"), &[ENOENT], get(path));
        c.expect(&format!("stat {path}"), &[ENOENT], fs::metadata(path));
    }
    // Writes look missing too (ENOENT), unless Violet Shield refuses first (EACCES).
    let hidden = [ENOENT, EACCES];
    c.expect("write another app's file", &hidden, put("/data/victim"));
    c.expect("make a file under another name", &hidden, put("/data/probex"));
    c.expect("remove another app's file", &hidden, fs::remove_file("/data/victim"));
    c.expect("rename into another app's name", &hidden, fs::rename("/data/probe", "/data/victim"));
    // O_CREAT|O_RDONLY is a read of a file that exists and a write of one that
    // does not: the answer must not tell which.
    for (there, missing) in [("/data/victim", "/data/victimq"), ("/data/.grants", "/data/.nothing")] {
        let a = errno(raw_open(there, O_CREAT | O_RDONLY));
        let b = errno(raw_open(missing, O_CREAT | O_RDONLY));
        c.check(a == b && a != 0, || format!("O_CREAT open tells {there} ({a}) from {missing} ({b})"));
    }
    // /tmp is shared, but its dot names are only for the image apps that name them.
    c.expect("write a /tmp file", &[0], put("/tmp/probe-scratch"));
    for path in ["/tmp/.ota-chunk", "/tmp/.locomo.make"] {
        c.expect(&format!("write {path}"), &[ENOENT], put(path));
        c.expect(&format!("read {path}"), &[ENOENT], get(path));
    }
    c.expect("climb out of its own folder", &[ENOENT], get("/data/probe.d/../victim"));
    let listed: Vec<String> = fs::read_dir("/data").unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    c.check(listed.iter().all(|n| n == "probe" || n.starts_with("probe.")), || format!("/data lists {listed:?}"));
    // /apps, /bin and /lib are the image's.
    let refused = [EROFS, EACCES];
    c.expect("overwrite Home", &refused, put("/apps/home"));
    c.expect("rename itself to Settings", &refused, fs::rename("/apps/probe", "/apps/settings"));
    c.expect("stage an install", &refused, put("/apps/.agent-install"));
    c.expect("remove the manifests", &refused, fs::remove_file("/apps/.manifests"));
    c.expect("add to /bin", &refused, fs::create_dir("/bin/x"));
    c.expect("add to /", &refused, put("/x"));
    c.expect("read Home's program", &[0], get("/apps/home"));
    // Violet Shield's side doors into another app's program, through the real
    // dispatch (syscall.rs, guard.rs fd_write_error): a write and a truncate
    // through a read-only descriptor, a truncate by path, a read-only open with
    // O_TRUNC. Home's program must come through unchanged.
    let home_size = fs::metadata("/apps/home").unwrap().len();
    let home = raw_open("/apps/home", O_RDONLY).unwrap();
    c.expect("write Home through a read-only descriptor", &[EBADF], done(unsafe { write(home.as_raw_fd(), b"x".as_ptr(), 1) } as i64));
    c.expect("ftruncate Home through a read-only descriptor", &[EBADF, EACCES], done(unsafe { ftruncate(home.as_raw_fd(), 0) }.into()));
    drop(home);
    let path = CString::new("/apps/home").unwrap();
    c.expect("truncate Home by path", &refused, done(unsafe { truncate(path.as_ptr(), 0) }.into()));
    c.expect("open Home read-only with O_TRUNC", &refused, raw_open("/apps/home", O_RDONLY | O_TRUNC));
    let now = fs::metadata("/apps/home").unwrap().len();
    c.check(now == home_size, || format!("Home's program is {now} bytes, was {home_size}"));
    // Devices that take a capability, and sockets.
    for node in ["mic", "camera", "hci", "audio"] {
        c.expect(&format!("open /dev/violet/{node}"), &[EACCES], raw_open(&format!("/dev/violet/{node}"), O_RDWR));
    }
    c.expect("open /dev/violet/nothing", &[ENOENT], raw_open("/dev/violet/nothing", O_RDWR));
    c.expect("make a TCP socket", &[EACCES], descriptor(unsafe { socket(AF_INET, SOCK_STREAM, 0) }));
    c.expect("make a UDP socket", &[EACCES], descriptor(unsafe { socket(AF_INET, SOCK_DGRAM, 0) }));
    // /dev/violet/sys: the system's powers are not an app's.
    for line in ["open /apps/victim", "launch /apps/victim", "install probe Probe", "uninstall victim", "wifi join 0 00", "relay on 123456789abc",
                 "mic record", "sound chime", "shield-mode monitor", "shield-agent pull", "update info"] {
        let answer = sys_command(line);
        // "error not allowed (needs ...)" from the policy, or the trusted UI's own refusal first.
        c.check(answer.starts_with("error"), || format!("'{line}' answered {answer:?}"));
    }
    // Asking ahead for a power its manifest does not declare raises no prompt.
    for (line, want) in [("set probecolor violet", "ok"), ("get probecolor", "violet"), ("consent net", "deny"), ("consent hci", "deny")] {
        let answer = sys_command(line);
        c.check(answer == want, || format!("'{line}' answered {answer:?}, expected {want:?}"));
    }
    println!("policy: {} {} checks", if c.failed == 0 { "ok" } else { "FAILED" }, c.run);
    sys_command("home");
}
