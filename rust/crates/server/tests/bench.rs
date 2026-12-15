//! Resource use of the server with the fake desk (run: cargo test -p server --release --test bench -- --ignored
//! --nocapture). Not a correctness test.
mod common;

use std::collections::HashMap;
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

/// CPU ticks (10 ms) of each of the server's connection threads, by thread id (utime + stime from /proc).
fn conn_thread_ticks() -> HashMap<String, u64> {
    let mut out = HashMap::new();
    for task in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let Ok(stat) = std::fs::read_to_string(task.path().join("stat")) else { continue };
        let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else { continue };
        if &stat[open + 1..close] != "desk-conn" {
            continue;
        }
        let f: Vec<&str> = stat[close + 2..].split_whitespace().collect();
        out.insert(task.file_name().to_string_lossy().into_owned(), f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap());
    }
    out
}

/// CPU seconds the connection threads alive at the end used since `before` (threads that ended are left out).
fn conn_thread_cpu_since(before: &HashMap<String, u64>) -> f64 {
    let now = conn_thread_ticks();
    now.iter().map(|(tid, t)| t - before.get(tid).copied().unwrap_or(0)).sum::<u64>() as f64 / 100.0
}

/// n requests on one keep-alive connection: (wall, process cpu, server-thread cpu, bytes of the last body).
fn run(port: u16, path: &str, n: usize, headers: &[(&str, &str)]) -> (Duration, f64, f64, usize) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(&request("GET", "/data/broker", None, &[], false)).unwrap();
    read_answer(&mut s); // the connection's thread exists from here on
    let (t0, c0, s0) = (Instant::now(), cpu_seconds(), conn_thread_ticks());
    let mut bytes = 0;
    for _ in 0..n {
        s.write_all(&request("GET", path, None, headers, false)).unwrap();
        let a = read_answer(&mut s);
        assert_eq!(a.code, 200);
        bytes = a.body.len();
    }
    (t0.elapsed(), cpu_seconds() - c0, conn_thread_cpu_since(&s0), bytes)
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
    // the HTTP layer's own work on that answer, piece by piece
    let v = common::huge_payload();
    let (mut text, mut gz) = (Vec::new(), Vec::new());
    let t = Instant::now();
    for _ in 0..200 {
        text.clear();
        server::pyjson_io::dumps_into(&v, &mut text);
    }
    let dumps_ms = t.elapsed().as_secs_f64() * 1000.0 / 200.0;
    let t = Instant::now();
    for _ in 0..200 {
        server::gz::gzip_into(&text, 5, 0, &mut gz);
    }
    let gzip_ms = t.elapsed().as_secs_f64() * 1000.0 / 200.0;
    let t = Instant::now();
    for _ in 0..200 {
        drop(common::huge_payload());
    }
    let desk_ms = t.elapsed().as_secs_f64() * 1000.0 / 200.0;
    println!(
        "per huge answer: json.dumps {dumps_ms:.2} ms, gzip level 5 {gzip_ms:.2} ms ({} -> {} B); the fake desk's clone + drop {desk_ms:.2} ms",
        text.len(),
        gz.len()
    );
    for (label, headers) in [("gzip", &[("Accept-Encoding", "gzip")][..]), ("plain", &[][..])] {
        let (wall, cpu, server, bytes) = run(d.port, "/data/search?q=huge", 1000, headers);
        println!(
            "1000 x {raw} B JSON ({label}, {bytes} B sent): wall {:.2} s, process cpu {:.2} ms/request, \
             server thread (fake desk included) {:.2} ms/request",
            wall.as_secs_f64(),
            cpu,
            server
        );
    }
    let (wall, cpu, server, bytes) = run(d.port, "/app.js", 1000, &[("Accept-Encoding", "gzip")]);
    println!(
        "1000 x /app.js gzip ({bytes} B): wall {:.3} s, process cpu {:.3} s, server thread {:.3} s",
        wall.as_secs_f64(),
        cpu,
        server
    );
    let (wall, cpu, server, _) = run(d.port, "/data/broker", 10000, &[]);
    println!(
        "10000 x small JSON: wall {:.3} s, process cpu {:.3} s, server thread {:.3} s",
        wall.as_secs_f64(),
        cpu,
        server
    );
    println!("RSS after load {} kB, peak {} kB", status_kb("VmRSS:"), status_kb("VmHWM:"));
}
