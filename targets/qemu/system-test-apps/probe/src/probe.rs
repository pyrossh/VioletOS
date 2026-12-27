use std::ffi::CString;
use std::fs;
use std::io::{Error, Read, Result, Write};
use violet_native::{call::call, ops, os};

const ENOENT: i32 = 2;
const EBADF: i32 = 9;
const EACCES: i32 = 13;
const EINVAL: i32 = 22;
const EROFS: i32 = 30;

/// The operation itself: the standard library adds flags, or refuses the odd ones before the runtime sees them.
fn asked(result: i64) -> Result<i32> {
    if result < 0 { Err(Error::from_raw_os_error(-result as i32)) } else { Ok(result as i32) }
}
fn raw_open(path: &str, how: u32) -> Result<i32> {
    let path = CString::new(path).unwrap();
    asked(unsafe { call(ops::OPEN, how, path.as_ptr() as u64, 0, 0) })
}
fn socket(family: u32, kind: u32) -> Result<i32> {
    asked(unsafe { call(ops::SOCKET, family, kind.into(), 0, 0) })
}
fn rename(from: &str, to: &str) -> Result<()> {
    os::rename(&CString::new(from).unwrap(), &CString::new(to).unwrap()).map_err(Error::from_raw_os_error)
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

pub fn run() {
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
    c.expect("rename into another app's name", &hidden, rename("/data/probe", "/data/victim"));
    // Opening to read and make is a read of a file that exists and a write of one that
    // does not: the answer must not tell which.
    for (there, missing) in [("/data/victim", "/data/victimq"), ("/data/.grants", "/data/.nothing")] {
        let a = errno(raw_open(there, ops::OPEN_CREATE));
        let b = errno(raw_open(missing, ops::OPEN_CREATE));
        c.check(a == b && a != 0, || format!("an open that makes tells {there} ({a}) from {missing} ({b})"));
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
    c.expect("rename itself to Settings", &refused, rename("/apps/probe", "/apps/settings"));
    c.expect("stage an install", &refused, put("/apps/.agent-install"));
    c.expect("remove the manifests", &refused, fs::remove_file("/apps/.manifests"));
    c.expect("add to /bin", &refused, fs::create_dir("/bin/x"));
    c.expect("add to /", &refused, put("/x"));
    c.expect("read Home's program", &[0], get("/apps/home"));
    // Violet Shield's side doors into another app's program, through the real
    // dispatch (syscall.rs, guard.rs fd_write_error): a write and a truncate
    // through a read-only descriptor, a read-only open that empties. Home's
    // program must come through unchanged.
    let home_size = fs::metadata("/apps/home").unwrap().len();
    let home = raw_open("/apps/home", 0).unwrap();
    c.expect("write Home through a read-only descriptor", &[EBADF], asked(unsafe { call(ops::WRITE, home as u32, b"x".as_ptr() as u64, 1, 0) }));
    c.expect("cut Home through a read-only descriptor", &[EBADF, EACCES], os::set_len(home, 0).map_err(Error::from_raw_os_error));
    c.expect("open Home read-only and empty it", &refused, raw_open("/apps/home", ops::OPEN_EMPTY));
    let now = fs::metadata("/apps/home").unwrap().len();
    c.check(now == home_size, || format!("Home's program is {now} bytes, was {home_size}"));
    // Devices that take a capability, and sockets.
    for node in ["mic", "camera", "hci", "audio"] {
        c.expect(&format!("open /dev/violet/{node}"), &[EACCES], raw_open(&format!("/dev/violet/{node}"), ops::OPEN_READ_WRITE));
    }
    c.expect("open /dev/violet/nothing", &[ENOENT], raw_open("/dev/violet/nothing", ops::OPEN_READ_WRITE));
    c.expect("make a TCP socket", &[EACCES], socket(ops::IPV4, ops::STREAM));
    c.expect("make a UDP socket", &[EACCES], socket(ops::IPV4, ops::DATAGRAMS));
    c.expect("make a TCP socket for IPv6", &[EACCES], socket(ops::IPV6, ops::STREAM));
    // No family that would ask nobody: without the capability there is no socket at all.
    for family in [0, 1, 16, 17, 40] {
        c.expect(&format!("make a socket of family {family}"), &[EACCES], socket(family, ops::STREAM));
    }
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
