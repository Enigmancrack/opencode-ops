//! oc-maint — OpenCode upkeep that lives outside the OpenCode binary
//! (survives `opencode upgrade`). Run by `oc-maint.timer` (systemd --user).
//!
//!   oc-maint status    sizes: DB, WAL, free pages, log, DCP state
//!   oc-maint db        online: WAL checkpoint (truncate when big) + PRAGMA optimize
//!   oc-maint logs      rotate opencode.log when > 20 MB (keeps .1.gz, .2.gz)
//!   oc-maint dcp       delete DCP state files of sessions that no longer exist
//!   oc-maint protect   move OpenCode service/TUI into no-swap scopes (no restart)
//!   oc-maint warm      pre-load the newest sessions into the service cache (cold load = 5-18 s, warm = 30 ms)
//!   oc-maint all       protect + db + logs + dcp + warm (what the timer runs)
//!   oc-maint vacuum    OFFLINE: stop service, checkpoint + VACUUM, start service
//!
//! Why: two OpenCode servers share opencode.db (engine :4098 + TUI service), the
//! WAL was never truncated and grew to 318 MB; checkpoints of that size stalled
//! the event loop -> "Event stream stalled" -> TUI killed the service.

use rusqlite::{Connection, OpenFlags};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

const WAL_TRUNCATE_BYTES: u64 = 64 * 1024 * 1024;
const LOG_ROTATE_BYTES: u64 = 20 * 1024 * 1024;
const DCP_ORPHAN_MIN_AGE: Duration = Duration::from_secs(3600);

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}
fn data_dir() -> PathBuf {
    std::env::var("OC_DATA_DIR").map(PathBuf::from).unwrap_or_else(|_| {
        std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home().join(".local/share"))
            .join("opencode")
    })
}
fn db_path() -> PathBuf {
    data_dir().join("opencode.db")
}
fn wal_path() -> PathBuf {
    data_dir().join("opencode.db-wal")
}
fn log_path() -> PathBuf {
    data_dir().join("log/opencode.log")
}
fn dcp_dir() -> PathBuf {
    data_dir().join("storage/plugin/dcp")
}
fn oc_bin() -> PathBuf {
    std::env::var("OC_BIN").map(PathBuf::from).unwrap_or_else(|_| home().join(".opencode/bin/opencode"))
}

fn size(p: &Path) -> u64 {
    fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}
fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn open_rw(busy: Duration) -> Res<Connection> {
    let c = Connection::open_with_flags(db_path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    c.busy_timeout(busy)?;
    Ok(c)
}

/// (busy, wal_frames, checkpointed_frames)
fn checkpoint(c: &Connection, mode: &str) -> Res<(i64, i64, i64)> {
    Ok(c.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
}

fn pragma_i64(c: &Connection, name: &str) -> Res<i64> {
    Ok(c.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))?)
}

fn status() -> Res<()> {
    let c = Connection::open_with_flags(db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (pages, free) = (pragma_i64(&c, "page_count")?, pragma_i64(&c, "freelist_count")?);
    let sessions: i64 = c.query_row("SELECT count(*) FROM session_v2", [], |r| r.get(0))?;
    let dcp_files = fs::read_dir(dcp_dir()).map(|d| d.count()).unwrap_or(0);
    println!("db       {}  ({} free pages = {:.0} %)", mb(size(&db_path())), free, 100.0 * free as f64 / pages.max(1) as f64);
    println!("wal      {}", mb(size(&wal_path())));
    println!("log      {}", mb(size(&log_path())));
    println!("sessions {sessions}   dcp state files {dcp_files}");
    Ok(())
}

fn db() -> Res<()> {
    let wal_before = size(&wal_path());
    // Short busy timeout: never make the live servers wait on us.
    let c = open_rw(Duration::from_millis(250))?;
    let (busy, frames, done) = checkpoint(&c, "PASSIVE")?;
    let mut mode = "PASSIVE";
    if wal_before > WAL_TRUNCATE_BYTES && busy == 0 && frames == done {
        checkpoint(&c, "TRUNCATE")?;
        mode = "TRUNCATE";
    }
    c.execute_batch("PRAGMA optimize")?;
    let (pages, free) = (pragma_i64(&c, "page_count")?, pragma_i64(&c, "freelist_count")?);
    let free_pct = 100.0 * free as f64 / pages.max(1) as f64;
    println!(
        "db: checkpoint {mode} (busy={busy}, frames {done}/{frames}), wal {} -> {}, free {:.0} %",
        mb(wal_before),
        mb(size(&wal_path())),
        free_pct
    );
    if free_pct > 30.0 {
        println!("db: >30 % free pages — run `oc-maint vacuum` when idle");
    }
    Ok(())
}

fn service_running() -> bool {
    let Ok(dir) = fs::read_dir("/proc") else { return false };
    dir.flatten().any(|e| {
        fs::read(e.path().join("cmdline"))
            .map(|c| {
                let s = String::from_utf8_lossy(&c);
                s.contains("opencode") && s.contains("serve\0--service")
            })
            .unwrap_or(false)
    })
}

fn vacuum() -> Res<()> {
    println!("vacuum: stopping OpenCode service (running replies/tools are interrupted)");
    let _ = Command::new(oc_bin()).args(["service", "stop"]).status();
    let deadline = Instant::now() + Duration::from_secs(20);
    while service_running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    let before = size(&db_path()) + size(&wal_path());
    let result = (|| -> Res<String> {
        let c = open_rw(Duration::from_secs(30))?;
        checkpoint(&c, "TRUNCATE")?;
        c.execute_batch("VACUUM")?;
        checkpoint(&c, "TRUNCATE")?;
        c.execute_batch("PRAGMA optimize")?;
        Ok(c.query_row("PRAGMA quick_check", [], |r| r.get(0))?)
    })();
    // Always bring the service back, even when VACUUM failed.
    let _ = Command::new(oc_bin()).args(["service", "start"]).status();
    let check = result?;
    println!(
        "vacuum: {} -> {} (quick_check: {check}), service started",
        mb(before),
        mb(size(&db_path()) + size(&wal_path()))
    );
    Ok(())
}

fn logs() -> Res<()> {
    let log = log_path();
    let len = size(&log);
    if len <= LOG_ROTATE_BYTES {
        println!("logs: {} — no rotation", mb(len));
        return Ok(());
    }
    let gz = |n: u8| log.with_file_name(format!("opencode.log.{n}.gz"));
    let _ = fs::remove_file(gz(2));
    let _ = fs::rename(gz(1), gz(2));
    {
        let mut enc = flate2::write::GzEncoder::new(BufWriter::new(File::create(gz(1))?), flate2::Compression::fast());
        io::copy(&mut BufReader::new(File::open(&log)?), &mut enc)?;
        enc.finish()?.flush()?;
    }
    // copytruncate: OpenCode keeps its append-mode fd, so truncate in place.
    fs::OpenOptions::new().write(true).open(&log)?.set_len(0)?;
    println!("logs: rotated {} -> {} ({})", mb(len), gz(1).display(), mb(size(&gz(1))));
    Ok(())
}

fn dcp() -> Res<()> {
    let Ok(dir) = fs::read_dir(dcp_dir()) else {
        println!("dcp: no state dir");
        return Ok(());
    };
    let c = Connection::open_with_flags(db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut exists = c.prepare("SELECT 1 FROM session_v2 WHERE id = ?1")?;
    let (mut removed, mut freed) = (0, 0);
    for entry in dir.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = p.file_stem().and_then(|s| s.to_str()) else { continue };
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|t| SystemTime::now().duration_since(t).unwrap_or_default() > DCP_ORPHAN_MIN_AGE)
            .unwrap_or(false);
        if old && !exists.exists([id])? {
            freed += size(&p);
            fs::remove_file(&p)?;
            removed += 1;
        }
    }
    println!("dcp: removed {removed} orphan state files ({})", mb(freed));
    Ok(())
}

/// OpenCode processes (service, TUI) that run outside a no-swap scope.
/// The system-level engine (system.slice) cannot be moved by the user and is skipped.
fn unprotected_opencode_pids() -> Vec<u32> {
    let Ok(dir) = fs::read_dir("/proc") else { return vec![] };
    let me = std::process::id();
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != me)
        .filter(|&pid| {
            let cmd = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let arg0 = cmd.split(|&b| b == 0).next().unwrap_or_default();
            let is_oc = arg0 == b"opencode" || arg0.ends_with(b"/.opencode/bin/opencode");
            let stdio_child = cmd.windows(7).any(|w| w == b"--stdio");
            let cg = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
            is_oc && !stdio_child && !cg.contains("/system.slice/") && !cg.contains("-noswap")
        })
        .collect()
}

/// Move running OpenCode processes into per-process systemd scopes with
/// MemorySwapMax=0 (no restart). Swapped-out pages stalled the Bun event loop
/// for tens of seconds -> TUI saw "Event stream stalled" and killed the service.
fn protect() -> Res<()> {
    let pids = unprotected_opencode_pids();
    for pid in &pids {
        let unit = format!("oc-noswap-{pid}.scope");
        let st = Command::new("busctl")
            .args(["--user", "call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1"])
            .args(["org.freedesktop.systemd1.Manager", "StartTransientUnit", "ssa(sv)a(sa(sv))"])
            .args([unit.as_str(), "fail", "3", "PIDs", "au", "1", &pid.to_string()])
            .args(["MemorySwapMax", "t", "0", "CPUWeight", "t", "800", "0"])
            .output()?;
        if st.status.success() {
            println!("protect: pid {pid} -> {unit} (MemorySwapMax=0, CPUWeight=800)");
        } else {
            eprintln!("protect: pid {pid}: {}", String::from_utf8_lossy(&st.stderr).trim());
        }
    }
    if pids.is_empty() {
        println!("protect: all OpenCode processes already protected");
    }
    Ok(())
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Value of a flat JSON string field ("key":"value") — enough for service.json.
fn json_str<'a>(src: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{key}\":\"");
    let i = src.find(&pat)? + pat.len();
    Some(&src[i..i + src[i..].find('"')?])
}

/// HTTP/1.0 GET (no chunking) against the OpenCode service; returns (status, body bytes).
fn http_get(addr: &str, auth: &str, path: &str, timeout: Duration) -> Res<(u16, usize, String)> {
    let sock = addr.to_socket_addrs()?.next().ok_or("bad addr")?;
    let mut s = TcpStream::connect_timeout(&sock, Duration::from_secs(3))?;
    s.set_read_timeout(Some(timeout))?;
    write!(s, "GET {path} HTTP/1.0\r\nHost: {addr}\r\nAuthorization: Basic {auth}\r\nConnection: close\r\n\r\n")?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text.get(9..12).and_then(|c| c.parse().ok()).unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map(|x| x.1.to_string()).unwrap_or_default();
    Ok((status, buf.len(), body))
}

/// Pre-load the newest sessions: OpenCode builds a session's state on first read
/// (5-18 s for big sessions under load) and keeps it in memory afterwards (~30 ms).
/// Reads only; sequential and low priority, never hits the service in parallel.
fn warm() -> Res<()> {
    let state = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/state"))
        .join("opencode/service.json");
    let Ok(info) = fs::read_to_string(&state) else {
        println!("warm: no service.json — service not running");
        return Ok(());
    };
    let (Some(url), Some(pw)) = (json_str(&info, "url"), json_str(&info, "password")) else { return Ok(()) };
    let addr = url.trim_start_matches("http://");
    let auth = b64(format!("opencode:{pw}").as_bytes());
    let (st, _, list) = http_get(addr, &auth, "/api/session?limit=10", Duration::from_secs(60))?;
    if st != 200 {
        println!("warm: session list HTTP {st}");
        return Ok(());
    }
    let ids: Vec<&str> = list.split("\"id\":\"").skip(1).filter_map(|r| r.split('"').next()).filter(|i| i.starts_with("ses_")).collect();
    let (mut cold, t0) = (0, Instant::now());
    for id in &ids {
        let t = Instant::now();
        let _ = http_get(addr, &auth, &format!("/api/session/{id}/message"), Duration::from_secs(120));
        if t.elapsed() > Duration::from_millis(500) {
            cold += 1;
            println!("warm: {id} was cold ({:.1}s)", t.elapsed().as_secs_f32());
        }
    }
    println!("warm: {} sessions, {cold} were cold, {:.1}s", ids.len(), t0.elapsed().as_secs_f32());
    Ok(())
}

fn main() {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    let steps: Vec<(&str, fn() -> Res<()>)> = match cmd.as_str() {
        "status" => vec![("status", status)],
        "db" => vec![("db", db)],
        "logs" => vec![("logs", logs)],
        "dcp" => vec![("dcp", dcp)],
        "protect" => vec![("protect", protect)],
        "warm" => vec![("warm", warm)],
        "all" => vec![("protect", protect), ("db", db), ("logs", logs), ("dcp", dcp), ("warm", warm)],
        "vacuum" => vec![("vacuum", vacuum)],
        _ => {
            eprintln!("usage: oc-maint <status|protect|db|logs|dcp|warm|all|vacuum>");
            std::process::exit(2);
        }
    };
    let mut failed = false;
    for (name, step) in steps {
        if let Err(e) = step() {
            eprintln!("{name}: error: {e}");
            failed = true;
        }
    }
    std::process::exit(i32::from(failed));
}
