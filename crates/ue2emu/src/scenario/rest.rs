//! The firmware's REST API as a scenario uses it (S50 D2, D4): media and the System Mode, over the `--net user` forward
//! to the firmware's port 80. Routes: 1541ultimate software/api/route_runners.cc (`POST /v1/runners:run_prg`,
//! `:run_crt`, the body sent raw), route_drives.cc (`POST /v1/drives/a:mount?type=`, `PUT /v1/drives/a:remove`) and
//! route_configs.cc (`PUT /v1/configs/<category>/<item>?value=`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

/// A blocking HTTP/1.1 request to 127.0.0.1:`port`, retried while nothing answers (the firmware's network is not up
/// yet) until `timeout`; the status and the body.
pub fn request(port: u16, method: &str, path: &str, content_type: Option<&str>, body: &[u8], timeout: Duration) -> Result<(u16, String)> {
    let deadline = Instant::now() + timeout;
    let mut attempts = 0;
    loop {
        attempts += 1;
        match once(port, method, path, content_type, body, deadline) {
            Ok(r) => return Ok(r),
            Err(Attempt::Fatal(e)) => return Err(e),
            Err(Attempt::Retry(e)) => {
                if Instant::now() + Duration::from_millis(500) >= deadline {
                    return Err(e.context(format!(
                        "HTTP {method} {path} on 127.0.0.1:{port}: no answer within {} s ({attempts} attempts) — the \
                         firmware's web server is not up, or this firmware has no REST API",
                        timeout.as_secs()
                    )));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

enum Attempt {
    Retry(anyhow::Error),
    Fatal(anyhow::Error),
}

fn once(port: u16, method: &str, path: &str, content_type: Option<&str>, body: &[u8], deadline: Instant) -> Result<(u16, String), Attempt> {
    let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(100));
    let addr = ([127, 0, 0, 1], port).into();
    let mut s = TcpStream::connect_timeout(&addr, left).map_err(|e| Attempt::Retry(anyhow!("connect 127.0.0.1:{port}: {e}")))?;
    let _ = s.set_read_timeout(Some(left));
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nUser-Agent: ue2emu-scenario\r\n");
    if let Some(ct) = content_type {
        head.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    if !body.is_empty() || matches!(method, "POST" | "PUT") {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    s.write_all(&out).map_err(|e| Attempt::Retry(anyhow!("send the request: {e}")))?;
    let mut buf = Vec::new();
    let read = s.read_to_end(&mut buf);
    if buf.is_empty() {
        return Err(Attempt::Retry(anyhow!("127.0.0.1:{port} closed the connection without an answer ({read:?})")));
    }
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| {
        Attempt::Fatal(anyhow!("no HTTP header in {} bytes: {:?}", buf.len(), String::from_utf8_lossy(&buf[..buf.len().min(200)])))
    })?;
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| Attempt::Fatal(anyhow!("not an HTTP status line: {:?}", head.lines().next())))?;
    let mut body = buf[end + 4..].to_vec();
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        body = dechunk(&body);
    }
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(nl) = b.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&b[..nl]).trim(), 16).unwrap_or(0);
        if size == 0 || nl + 2 + size > b.len() {
            break;
        }
        out.extend_from_slice(&b[nl + 2..nl + 2 + size]);
        b = &b[(nl + 4 + size).min(b.len())..];
    }
    out
}

/// A 2xx, or the status with the firmware's `errors`.
fn ok(what: &str, (status, body): (u16, String)) -> Result<String> {
    if (200..300).contains(&status) {
        return Ok(body);
    }
    bail!("{what}: HTTP {status}: {}", body.trim())
}

const REST_TIMEOUT: Duration = Duration::from_secs(60);

/// The medium's kind by its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Medium {
    Prg,
    Crt,
    /// A disk image and its `type` (d64, g64, d71, g71, d81).
    Disk(&'static str),
}

impl Medium {
    pub fn of(path: &std::path::Path) -> Result<Medium> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        Ok(match ext.as_str() {
            "prg" => Medium::Prg,
            "crt" => Medium::Crt,
            "d64" => Medium::Disk("d64"),
            "g64" => Medium::Disk("g64"),
            "d71" => Medium::Disk("d71"),
            "g71" => Medium::Disk("g71"),
            "d81" => Medium::Disk("d81"),
            _ => bail!(
                "{}: the firmware's REST API takes a .prg (runners:run_prg), a .crt (runners:run_crt) or a disk image \
                 .d64/.g64/.d71/.g71/.d81 (drives/a:mount)",
                path.display()
            ),
        })
    }
}

/// Put `path` in as the board would: a PRG run, a CRT run, a disk mounted on drive A. Returns what the firmware said.
pub fn put_medium(port: u16, path: &std::path::Path) -> Result<String> {
    let medium = Medium::of(path)?;
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let raw = Some("application/octet-stream");
    let (what, route) = match medium {
        Medium::Prg => ("runners:run_prg", "/v1/runners:run_prg".to_string()),
        Medium::Crt => ("runners:run_crt", "/v1/runners:run_crt".to_string()),
        Medium::Disk(t) => ("drives/a:mount", format!("/v1/drives/a:mount?type={t}&mode=readwrite")),
    };
    ok(&format!("POST {route}"), request(port, "POST", &route, raw, &bytes, REST_TIMEOUT)?)
        .map(|_| format!("{what} {} ({} bytes)", path.display(), bytes.len()))
}

/// Take the disk out of drive A.
pub fn remove_disk(port: u16) -> Result<String> {
    ok("PUT /v1/drives/a:remove", request(port, "PUT", "/v1/drives/a:remove", None, &[], REST_TIMEOUT)?)
        .map(|_| "drives/a:remove".to_string())
}

/// `# model:` / `the machine switches to`: the firmware's System Mode, "U64 Specific Settings" (u64_config.cc:353).
pub fn set_system_mode(port: u16, model: &str) -> Result<String> {
    let value = match model.to_ascii_lowercase().as_str() {
        "c64-pal" => "PAL",
        "c64-ntsc" => "NTSC",
        other => bail!("{other}: ue2emu sets c64-pal or c64-ntsc (S50 D4)"),
    };
    let route = format!("/v1/configs/U64%20Specific%20Settings/System%20Mode?value={value}");
    ok(&format!("PUT {route}"), request(port, "PUT", &route, None, &[], REST_TIMEOUT)?)
        .map(|_| format!("System Mode {value}"))
}
