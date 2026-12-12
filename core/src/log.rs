//! Run log: one file per start in the per-user log dir, every line timestamped (UTC, ms) and tagged with its thread.
//! Everything also goes to stderr like before. Passwords and keywords never reach the file.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// newest files kept; older ones deleted at start
const KEEP_FILES: usize = 50;
// os tool that hangs must not stall a connect
const TOOL_TIMEOUT: Duration = Duration::from_secs(5);

static FILE: OnceLock<Mutex<File>> = OnceLock::new();
static PATH: OnceLock<PathBuf> = OnceLock::new();

// write one line, format! syntax: logln!("[*] got {n} bytes")
#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}

// per-user log dir by os convention
pub fn user_dir() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = env("HOME").unwrap_or_else(std::env::temp_dir);
    if cfg!(windows) {
        env("LOCALAPPDATA").unwrap_or_else(std::env::temp_dir).join("LibreMP").join("logs")
    } else if cfg!(target_os = "macos") {
        home.join("Library/Logs/LibreMP")
    } else {
        env("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local/state")).join("libremp/logs")
    }
}

// open log file in user dir, write system header. none = stderr only
pub fn init(app: &str, version: &str) -> Option<PathBuf> {
    if let Some(p) = PATH.get() {
        return Some(p.clone());
    }
    let now = SystemTime::now();
    let name = format!("libremp-{}-{app}-{}.log", file_stamp(now), std::process::id());
    let dir = user_dir();
    let file = open_in(&dir, &name).map_err(|e| eprintln!("[-] Log: cannot write in {}: {e}", dir.display())).ok()?;
    let path = dir.join(&name);
    if FILE.set(Mutex::new(file)).is_err() || PATH.set(path.clone()).is_err() {
        return PATH.get().cloned();
    }
    install_panic_hook();
    write_header(app, version, &path);
    Some(path)
}

// make dir, drop old files, create new file. unix: dir 0700, file 0600; a dir we cannot lock down
// (someone else's, say in a shared temp dir) is an error
fn open_in(dir: &Path, name: &str) -> std::io::Result<File> {
    fs::create_dir_all(dir)?;
    let mut opts = OpenOptions::new();
    opts.create_new(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        opts.mode(0o600);
    }
    prune(dir, KEEP_FILES - 1);
    opts.open(dir.join(name))
}

// keep newest `keep` libremp-*.log files (names sort by time)
pub fn prune(dir: &Path, keep: usize) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut logs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("libremp-") && n.ends_with(".log"))
        })
        .collect();
    logs.sort();
    let extra = logs.len().saturating_sub(keep);
    for old in &logs[..extra] {
        let _ = fs::remove_file(old);
    }
}

// file in use, if any
pub fn path() -> Option<&'static Path> {
    PATH.get().map(PathBuf::as_path)
}

// true once a log file is open
pub fn enabled() -> bool {
    FILE.get().is_some()
}

// one message: stderr as is, file with time + thread on every line
pub fn write(msg: &str) {
    eprintln!("{msg}");
    let Some(file) = FILE.get() else { return };
    let ts = stamp(SystemTime::now());
    let t = std::thread::current();
    let thread = t.name().map(str::to_string).unwrap_or_else(|| format!("{:?}", t.id()));
    let mut out = String::with_capacity(msg.len() + 48);
    for line in msg.trim_start_matches('\n').lines() {
        out.push_str(&format!("{ts} [{thread}] {line}\n"));
    }
    let mut f = file.lock().unwrap_or_else(|p| p.into_inner());
    let _ = f.write_all(out.as_bytes());
    let _ = f.flush();
}

// bytes as lowercase hex, no spaces
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// every non-empty secret in text becomes <redacted>
pub fn redact(text: &str, secrets: &[&str]) -> String {
    secrets.iter().filter(|s| !s.is_empty()).fold(text.to_string(), |t, s| t.replace(s, "<redacted>"))
}

// args with values after --password / --keyword hidden
pub fn redact_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut hide = false;
    for a in args {
        out.push(if hide { "<redacted>".to_string() } else { a.clone() });
        hide = a == "--password" || a == "--keyword";
    }
    out
}

// 2026-11-16T10:53:01.123Z
pub fn stamp(t: SystemTime) -> String {
    let (y, mo, d, h, mi, s, ms) = utc(t);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z")
}

// 20261116T105301Z, safe in file names, sorts by time
fn file_stamp(t: SystemTime) -> String {
    let (y, mo, d, h, mi, s, _) = utc(t);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

// utc date + time parts; civil-from-days (Howard Hinnant), no date crate needed
fn utc(t: SystemTime) -> (i64, u32, u32, u32, u32, u32, u32) {
    let ms = t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    let secs = (rem / 1000) as u32;
    (y, m, d, secs / 3600, secs / 60 % 60, secs % 60, (rem % 1000) as u32)
}

// panics land in the log with a backtrace, then old hook runs
fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write(&format!("[PANIC] {info}\n{}", std::backtrace::Backtrace::force_capture()));
        prev(info);
    }));
}

// who, where, what system: first lines of every log
fn write_header(app: &str, version: &str, path: &Path) {
    write(&format!("[log] LibreMP {app} {version}, log file {}", path.display()));
    write(&format!(
        "[log] os={} arch={} family={} pid={}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::consts::FAMILY,
        std::process::id()
    ));
    write(&format!("[log] exe={:?} cwd={:?}", std::env::current_exe().ok(), std::env::current_dir().ok()));
    write(&format!("[log] args={:?}", redact_args(&std::env::args().collect::<Vec<_>>())));
    for k in [
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "DESKTOP_SESSION",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "LANG",
        "LIBREMP_FULL_FRAMES",
        "WEBKIT_DISABLE_DMABUF_RENDERER",
    ] {
        write(&format!("[log] env {k}={:?}", std::env::var_os(k)));
    }
    #[cfg(target_os = "linux")]
    {
        let pretty = fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())));
        write(&format!("[log] distro={pretty:?}"));
    }
    #[cfg(unix)]
    run_tool("uname -a", "uname", &["-a"]);
    #[cfg(target_os = "macos")]
    run_tool("sw_vers", "sw_vers", &[]);
    #[cfg(windows)]
    run_tool("ver", "cmd", &["/C", "ver"]);
}

// run os tool, log exit code + all output; bounded so a hung tool cannot stall us
pub fn run_tool(label: &str, program: &str, args: &[&str]) {
    let mut c = crate::wifi::cmd(program);
    c.args(args).stdin(std::process::Stdio::null());
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    // ponytail: a tool past the timeout keeps running in its thread; kill it if that ever matters
    std::thread::spawn(move || {
        let _ = tx.send(c.output());
    });
    let what = format!("{program} {}", args.join(" "));
    match rx.recv_timeout(TOOL_TIMEOUT) {
        Ok(Ok(o)) => {
            let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            write(&format!("[sys] {label}: `{what}` -> {} in {} ms\n{}", o.status, started.elapsed().as_millis(), text.trim_end()));
        }
        Ok(Err(e)) => write(&format!("[sys] {label}: `{what}` not run: {e}")),
        Err(_) => write(&format!("[sys] {label}: `{what}` timed out after {TOOL_TIMEOUT:?}")),
    }
}

// addresses, routes, neighbours, wi-fi, firewall: what the network looked like at this moment
pub fn network_snapshot(why: &str) {
    if !enabled() {
        return;
    }
    write(&format!("[sys] network snapshot ({why})"));
    #[cfg(target_os = "linux")]
    {
        if let Ok(r) = fs::read_to_string("/proc/net/route") {
            write(&format!("[sys] /proc/net/route\n{}", r.trim_end()));
        }
        run_tool("addresses", "ip", &["-o", "addr"]);
        run_tool("routes", "ip", &["route"]);
        run_tool("neighbours", "ip", &["neigh"]);
        run_tool("devices", "nmcli", &["-t", "-f", "DEVICE,TYPE,STATE,CONNECTION", "device"]);
        run_tool("device details", "nmcli", &["-t", "device", "show"]);
        run_tool(
            "wi-fi around",
            "nmcli",
            &["-t", "-f", "IN-USE,SSID,BSSID,MODE,CHAN,FREQ,RATE,SIGNAL,SECURITY", "device", "wifi", "list", "--rescan", "no"],
        );
        run_tool("firewall services", "systemctl", &["is-active", "firewalld", "ufw", "nftables", "iptables"]);
    }
    #[cfg(target_os = "macos")]
    {
        run_tool("interfaces", "ifconfig", &[]);
        run_tool("routes", "netstat", &["-rn", "-f", "inet"]);
        run_tool("neighbours", "arp", &["-an"]);
        run_tool("firewall", "/usr/libexec/ApplicationFirewall/socketfilterfw", &["--getglobalstate"]);
    }
    #[cfg(windows)]
    {
        run_tool("interfaces", "ipconfig", &["/all"]);
        run_tool("routes", "route", &["print", "-4"]);
        run_tool("neighbours", "arp", &["-a"]);
        run_tool("wi-fi", "netsh", &["wlan", "show", "interfaces"]);
        run_tool("firewall", "netsh", &["advfirewall", "show", "currentprofile", "state"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(ms)
    }

    // dates checked against python datetime (utc)
    #[test]
    fn stamps_are_utc() {
        assert_eq!(stamp(at(0)), "1970-01-01T00:00:00.000Z");
        assert_eq!(stamp(at(1_700_000_000_123)), "2023-11-14T22:13:20.123Z");
        assert_eq!(stamp(at(951_782_400_000)), "2000-02-29T00:00:00.000Z");
        assert_eq!(stamp(at(4_102_444_799_999)), "2099-12-31T23:59:59.999Z");
        assert_eq!(file_stamp(at(1_700_000_000_123)), "20231114T221320Z");
    }

    #[test]
    fn secrets_hidden() {
        assert_eq!(redact("join X password ABC123 ok", &["ABC123", ""]), "join X password <redacted> ok");
        let args: Vec<String> = ["cli", "--password", "pw", "--keyword", "1234", "--ssid", "S"].map(String::from).into();
        assert_eq!(redact_args(&args), ["cli", "--password", "<redacted>", "--keyword", "<redacted>", "--ssid", "S"]);
    }

    // oldest go first, other files untouched
    #[test]
    fn prune_keeps_newest() {
        let dir = std::env::temp_dir().join(format!("libremp-prune-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for n in 1..=5 {
            fs::write(dir.join(format!("libremp-2026010{n}T000000Z-app-1.log")), "x").unwrap();
        }
        fs::write(dir.join("notes.txt"), "keep").unwrap();
        prune(&dir, 2);
        let mut left: Vec<String> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["libremp-20260104T000000Z-app-1.log", "libremp-20260105T000000Z-app-1.log", "notes.txt"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    // logs hold ssids, macs and login bytes: only this user may read them
    #[cfg(unix)]
    #[test]
    fn log_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("libremp-perm-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("logs");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        drop(open_in(&dir, "libremp-x.log").unwrap());
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700, "dir");
        assert_eq!(mode(&dir.join("libremp-x.log")), 0o600, "file");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn hex_is_plain() {
        assert_eq!(hex(&[0, 0xab, 0x10]), "00ab10");
    }
}
