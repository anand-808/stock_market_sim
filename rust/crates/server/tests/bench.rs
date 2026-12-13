//! Resource use of the server with the fake desk (run: cargo test -p server --release --test bench -- --ignored
//! --nocapture). Not a correctness test.
mod common;

use std::io::Write;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use common::{read_answer, request, FakeDesk, Running};
use server::ServerOptions;

fn status_kb(field: &str) -> u64 {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|l| l.starts_with(field)).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

fn cpu_seconds() -> f64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let t = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    t(ru.ru_utime) + t(ru.ru_stime)
}

fn run(port: u16, path: &str, n: usize, headers: &[(&str, &str)]) -> (Duration, f64, usize) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let (t0, c0) = (Instant::now(), cpu_seconds());
    let mut bytes = 0;
    for _ in 0..n {
        s.write_all(&request("GET", path, None, headers, false)).unwrap();
        let a = read_answer(&mut s);
        assert_eq!(a.code, 200);
        bytes = a.body.len();
    }
    (t0.elapsed(), cpu_seconds() - c0, bytes)
}

#[test]
#[ignore]
fn resource_use() {
    let before = status_kb("VmRSS:");
    let d = Running::start(FakeDesk::new(), None, ServerOptions::default());
    std::thread::sleep(Duration::from_millis(200));
    let idle = status_kb("VmRSS:");
    println!("RSS before server {before} kB, idle server {idle} kB (+{} kB)", idle - before);
    let raw = common::call(d.port, "GET", "/data/search?q=huge", None, &[]).body.len();
    for (label, headers) in [("gzip", &[("Accept-Encoding", "gzip")][..]), ("plain", &[][..])] {
        let (wall, cpu, bytes) = run(d.port, "/data/search?q=huge", 1000, headers);
        println!(
            "1000 x {raw} B JSON ({label}, {bytes} B sent): wall {:.2} s, cpu {:.2} s (client+desk+server), {:.2} ms cpu/request",
            wall.as_secs_f64(),
            cpu,
            cpu
        );
    }
    let (wall, cpu, bytes) = run(d.port, "/app.js", 1000, &[("Accept-Encoding", "gzip")]);
    println!("1000 x /app.js gzip ({bytes} B): wall {:.3} s, cpu {:.3} s", wall.as_secs_f64(), cpu);
    let (wall, cpu, _) = run(d.port, "/data/broker", 10000, &[]);
    println!("10000 x small JSON: wall {:.3} s, cpu {:.3} s", wall.as_secs_f64(), cpu);
    println!("RSS after load {} kB, peak {} kB", status_kb("VmRSS:"), status_kb("VmHWM:"));
}
