//! Starts and stops a browser box. Nothing is kept.
//! Mode A: rootless podman + gVisor. Mode B: a Firecracker microVM, run from a rootless
//! podman box that holds its network firewall (see image/vm-runner).

use crate::{doctor, settings};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::thread::sleep;
use std::time::Duration;

/// Every sandbox container carries this label, so stop/status find only ours.
pub const LABEL: &str = "safe-browser";

/// Settings `start` takes as `--<name> <value>` for one run.
const START_FLAGS: &[&str] = &["mode", "memory", "tasks", "timeout", "home"];

/// Every side channel between the box and the desktop is off, on both ends.
const XPRA_COMMON: &[&str] = &[
    "--clipboard=no", "--printing=no", "--file-transfer=no", "--open-files=no", "--open-url=no",
    "--speaker=off", "--microphone=off", "--webcam=no", "--notifications=no", "--bell=no",
];
const XPRA_SERVER: &[&str] = &[
    "--daemon=no", "--exit-with-children=yes", "--mdns=no", "--dbus-launch=no",
    "--dbus-control=no", "--pulseaudio=no", "--system-tray=no", "--html=off", "--ssh-upgrade=no",
    // The socket folder is reachable only through your private $XDG_RUNTIME_DIR.
    "--socket-permissions=666",
    // A common fixed screen size, so pages cannot see your real monitor layout.
    "--resize-display=1920x1080",
];
/// Title tag, so a sandbox window cannot pass as a real desktop app.
/// (No `--border`: xpra 6.4 draws it only with OpenGL, which stays off.)
const XPRA_CLIENT: &[&str] = &[
    "--tray=no", "--splash=no", "--opengl=no",
    // Shared memory needs both ends; off here is enough (`--mmap=no` breaks the 6.5 server).
    "--mmap=no",
];
/// Starts the xpra client with monitor maker/model names replaced by "monitor" before
/// they are sent to the box (xpra has no option for this). Falls back to plain xpra.
const XPRA_CLIENT_PY: &str = r#"
import importlib.abc, importlib.util, os, sys
args = sys.argv[1:]
try:
    from xpra.platform import init, set_default_name
    from xpra.scripts.main import main
except ImportError:
    os.execvp("xpra", ["xpra", *args])

def names():
    from gi.repository import Gdk
    d = Gdk.Display.get_default()
    out = set()
    for i in range(d.get_n_monitors()):
        m = d.get_monitor(i)
        parts = [p for p in (m.get_manufacturer(), m.get_model()) if p]
        out.update(parts)
        out.add(" ".join(parts))
    return sorted((n for n in out if n), key=len, reverse=True)

def scrub(v, ns):
    if isinstance(v, str):
        for n in ns:
            v = v.replace(n, "monitor")
        return v
    if isinstance(v, dict):
        return {k: scrub(x, ns) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return type(v)(scrub(x, ns) for x in v)
    return v

def patch(mod):
    for f in ("get_monitors_info", "get_screen_sizes"):
        orig = getattr(mod, f)
        setattr(mod, f, lambda *a, _o=orig, **k: scrub(_o(*a, **k), names()))

# Patch the client module right after xpra loads it (loading it earlier breaks xpra's GTK setup).
class Hook(importlib.abc.MetaPathFinder):
    def find_spec(self, name, path, target=None):
        if name != "xpra.client.gtk3.client_base":
            return None
        sys.meta_path.remove(self)
        spec = importlib.util.find_spec(name)
        run = spec.loader.exec_module
        def exec_module(mod):
            run(mod)
            patch(mod)
        spec.loader.exec_module = exec_module
        return spec

sys.meta_path.insert(0, Hook())
set_default_name("Xpra")
init()
sys.exit(main("xpra", ["xpra", *args]))
"#;

/// Socket folder as seen inside the box.
const SOCK_IN_BOX: &str = "/run/xpra-sock";
/// The box user `browser`; on the host it is a spare subuid number, not you.
const BOX_UID: &str = "1000";
/// Mode B: RAM kept back from the VM for Firecracker and the display bridge.
const VM_OVERHEAD_MIB: u64 = 256;
const VM_CPUS: &str = "2";

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    /// gVisor box
    A,
    /// Firecracker microVM
    B,
}

impl Mode {
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "a" => Some(Self::A),
            "b" => Some(Self::B),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Browser {
    Tor,
    Mullvad,
    LibreWolf,
}

impl Browser {
    pub const ALL: [Self; 3] = [Self::Tor, Self::Mullvad, Self::LibreWolf];

    pub fn name(self) -> &'static str {
        match self {
            Self::Tor => "tor",
            Self::Mullvad => "mullvad",
            Self::LibreWolf => "librewolf",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.name() == s)
    }

    /// Name shown in the window.
    pub fn title(self) -> &'static str {
        match self {
            Self::Tor => "Tor Browser",
            Self::Mullvad => "Mullvad",
            Self::LibreWolf => "LibreWolf",
        }
    }

    /// Container name of this browser's box in that mode.
    pub fn box_name(self, mode: Mode) -> String {
        match mode {
            Mode::A => format!("{LABEL}-{}", self.name()),
            Mode::B => format!("{LABEL}-vm-{}", self.name()),
        }
    }

    /// Start command inside the image.
    fn command(self) -> &'static str {
        match self {
            Self::Tor => "/opt/tor-browser/Browser/start-tor-browser",
            Self::Mullvad => "/opt/mullvad-browser/Browser/start-mullvad-browser",
            Self::LibreWolf => "librewolf",
        }
    }
}

/// podman with the cgroup manager gVisor needs when rootless (it cannot use systemd's).
fn podman() -> Command {
    let mut c = Command::new("podman");
    c.arg("--cgroup-manager=cgroupfs");
    c
}

/// Splits `start` arguments into the optional browser name and `--<setting> <value>` pairs.
fn parse_start(args: &[String]) -> Option<(Option<&str>, settings::Flags)> {
    let (mut name, mut flags, mut it) = (None, Vec::new(), args.iter());
    while let Some(a) = it.next() {
        if let Some(flag) = a.strip_prefix("--") {
            let (k, v) = match flag.split_once('=') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None => (flag.to_string(), it.next()?.clone()),
            };
            START_FLAGS.contains(&k.as_str()).then_some(())?;
            flags.push((k, v));
        } else if name.replace(a.as_str()).is_some() {
            return None;
        }
    }
    Some((name, flags))
}

pub fn start(args: &[String]) -> ExitCode {
    let usage = || {
        let names: Vec<_> = Browser::ALL.iter().map(|b| b.name()).collect();
        eprintln!("usage: safe-browser start [{}] [--mode a|b] [--memory 4G] [--tasks 1024] [--timeout 7200] [--home 1G]", names.join("|"));
        ExitCode::from(2)
    };
    let Some((arg, flags)) = parse_start(args) else {
        return usage();
    };
    let set = match settings::load(&flags) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let Some(browser) = Browser::from_name(arg.unwrap_or(set.get("browser"))) else {
        return usage();
    };
    let mode = Mode::from_name(set.get("mode")).expect("settings checked mode");
    let timeout = set.get("timeout");
    let (family, _) = doctor::family();
    let ready = doctor::checks(family).iter().all(|c| c.ok) && (mode == Mode::A || doctor::vm_checks().iter().all(|c| c.ok));
    if !ready {
        eprintln!("Mode {} is not ready: run `safe-browser doctor`", mode.name().to_uppercase());
        return ExitCode::FAILURE;
    }
    sweep();
    let name = browser.box_name(mode);
    if podman().args(["container", "exists", &name]).status().is_ok_and(|s| s.success()) {
        eprintln!("{name} is already running (safe-browser stop)");
        return ExitCode::FAILURE;
    }
    let Some(dir) = run_dir(&name) else {
        eprintln!("XDG_RUNTIME_DIR is not set or not usable; log in through a normal desktop session");
        return ExitCode::FAILURE;
    };
    let sock_dir = dir.join("sock");

    // gVisor ignores cgroups when rootless, so limits come from a systemd user
    // scope around the whole sandbox (podman, conmon, pasta, gVisor or Firecracker).
    let mut cmd = match doctor::which("systemd-run") {
        Some(sr) => {
            // systemd 254+ expands `$VAR` in the command; turn that off where it exists.
            let help = Command::new(&sr).arg("--help").output().map(|o| o.stdout).unwrap_or_default();
            let mut c = Command::new(sr);
            if String::from_utf8_lossy(&help).contains("--expand-environment") {
                c.arg("--expand-environment=no");
            }
            c.args(["--user", "--scope", "--quiet"])
                .args(["-p", &format!("MemoryMax={}", set.get("memory"))])
                .args(["-p", &format!("TasksMax={}", set.get("tasks"))])
                // Remove the scope even after an out-of-memory kill.
                .args(["-p", "CollectMode=inactive-or-failed"])
                .args(["--", "podman", "--cgroup-manager=cgroupfs"]);
            c
        }
        None => {
            eprintln!("warning: no systemd-run, starting without memory/task limits");
            podman()
        }
    };
    cmd.args(["run", "--detach", "--rm", "--pull=never"])
        .args(["--name", &name, "--label", LABEL])
        .args(["--timeout", timeout])
        .arg("--volume")
        .arg(format!("{}:{SOCK_IN_BOX}:rw", sock_dir.display()))
        // Read-only system; the only writable places are RAM-only and die with the box.
        .arg("--read-only")
        .args(["--cap-drop=ALL", "--security-opt=no-new-privileges"]);
    match mode {
        Mode::A => {
            let runsc = doctor::runsc_path().expect("doctor checked runsc");
            cmd.arg("--runtime")
                .arg(&runsc)
                // host-uds=create: the xpra server may create its socket in the one folder we mount.
                // net-raw: gVisor's iptables needs it; the image entry sets the firewall, then drops it.
                .args(["--runtime-flag=ignore-cgroups", "--runtime-flag=host-uds=create", "--runtime-flag=net-raw"])
                .args(["--tmpfs", &format!("/home/browser:rw,size={},mode=0700", set.get("home").to_lowercase())])
                .args(["--tmpfs", "/run/user/1000:rw,mode=0700", "--env", "XDG_RUNTIME_DIR=/run/user/1000"])
                .arg("--shm-size=512m")
                // Only what the image entry needs (firewall, chown, switch to "browser");
                // it drops all of them before the browser starts.
                .args(["--cap-add=NET_ADMIN,NET_RAW,CHOWN,SETUID,SETGID,SETPCAP"])
                .args(["--user", "root", doctor::IMAGE])
                .args(["xpra", "start", ":100", "--socket-dirs=/run/user/1000"])
                .arg(format!("--bind={SOCK_IN_BOX}/xpra"))
                .arg(format!("--start-child={}", browser.command()))
                .args(XPRA_SERVER)
                .args(XPRA_COMMON);
        }
        Mode::B => {
            let disk = doctor::vm_disk().expect("doctor checked the VM disk");
            let mem = mib(set.get("memory")).saturating_sub(VM_OVERHEAD_MIB).max(256);
            cmd.args(["--device", "/dev/kvm", "--device", "/dev/net/tun"])
                .arg("--volume")
                .arg(format!("{}:/vm/disk.ext4:ro", disk.display()))
                .args(["--tmpfs", "/tmp:rw,mode=1777,size=64m"])
                // The runner builds the VM's network here, then drops all of them.
                .args(["--cap-add=NET_ADMIN,SETUID,SETGID,SETPCAP", "--sysctl", "net.ipv4.ip_forward=1"])
                .args(["--env", &format!("SB_BROWSER={}", browser.name())])
                .args(["--env", &format!("SB_MEM_MIB={mem}")])
                .args(["--env", &format!("SB_CPUS={VM_CPUS}")])
                .args(["--env", &format!("SB_HOME={}", set.get("home").to_lowercase())])
                .args(["--user", "root", "--entrypoint", "/usr/local/sbin/vm-runner", doctor::IMAGE]);
        }
    }

    match cmd.output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            eprintln!("start failed: {}", String::from_utf8_lossy(&o.stderr).trim());
            end(&name, &dir);
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("could not run podman: {e}");
            end(&name, &dir);
            return ExitCode::FAILURE;
        }
    }

    // The server needs a few seconds to create its socket.
    let sock = sock_dir.join("xpra");
    if !(0..120).any(|_| {
        sleep(Duration::from_millis(250));
        sock.exists()
    }) {
        eprintln!("the sandbox did not open its display; stopping it");
        end(&name, &dir);
        return ExitCode::FAILURE;
    }

    // A helper (this program, on its own) shows the window and cleans up when it closes.
    let helper = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .args(["_attach", browser.name(), mode.name()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
    });
    if let Err(e) = helper {
        eprintln!("could not start the window helper: {e}");
        end(&name, &dir);
        return ExitCode::FAILURE;
    }
    let kind = if mode == Mode::A { "gVisor" } else { "Firecracker microVM" };
    println!("started {name} ({kind}, stops by itself after {timeout} s)");
    ExitCode::SUCCESS
}

/// Sizes like `512M` / `4G` (already checked by settings) in MiB.
fn mib(size: &str) -> u64 {
    let (num, unit) = size.split_at(size.len() - 1);
    num.parse::<u64>().unwrap_or(0) * if unit == "G" { 1024 } else { 1 }
}

/// Hidden `_attach <browser> <a|b>`: runs the xpra client until the window closes,
/// then deletes the box (if still there) and its run folder.
pub fn attach(browser: Option<&str>, mode: Option<&str>) -> ExitCode {
    let (Some(browser), Some(mode)) = (browser.and_then(Browser::from_name), mode.and_then(Mode::from_name)) else {
        return ExitCode::from(2);
    };
    let name = browser.box_name(mode);
    let tag = if mode == Mode::A { "SANDBOX" } else { "SANDBOX-VM" };
    let Some(dir) = base_dir().map(|b| b.join(&name)) else {
        return ExitCode::FAILURE;
    };
    let log = fs::File::create(dir.join("client.log"));
    let _ = Command::new("python3")
        .args(["-I", "-c", XPRA_CLIENT_PY, "attach"])
        .arg(format!("socket://{}", dir.join("sock").join("xpra").display()))
        .arg(format!("--title=[{tag}] @title@"))
        .args(XPRA_CLIENT)
        .args(XPRA_COMMON)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.map_or(Stdio::null(), Stdio::from))
        .status();
    end(&name, &dir);
    ExitCode::SUCCESS
}

/// Deletes one box (stops it first if needed) and its run folder.
fn end(name: &str, dir: &Path) {
    let _ = podman().args(["rm", "--force", "--time", "3", "--ignore", name]).output();
    remove_run_dir(dir);
}

/// Leftover check: deletes our boxes that are not running and run folders without a box.
/// Returns how many it removed.
fn sweep() -> usize {
    let dead = podman()
        .args(["rm", "--force", "--filter", &format!("label={LABEL}")])
        .args(["--filter", "status=created", "--filter", "status=exited", "--filter", "status=stopping"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().count())
        .unwrap_or(0);
    let Some(entries) = base_dir().and_then(|b| fs::read_dir(b).ok()) else {
        return dead;
    };
    let mut dirs = 0;
    for dir in entries.flatten().map(|e| e.path()) {
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !podman().args(["container", "exists", &name]).status().is_ok_and(|s| s.success()) {
            remove_run_dir(&dir);
            dirs += 1;
        }
    }
    dead + dirs
}

/// `$XDG_RUNTIME_DIR/safe-browser` (RAM, private to you).
fn base_dir() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(LABEL);
    base.is_absolute().then_some(base)
}

/// Fresh `$XDG_RUNTIME_DIR/safe-browser/<name>` (RAM, mode 0700), old content removed.
/// Its `sock/` belongs to the box user, so the box can write nothing else of yours.
fn run_dir(name: &str) -> Option<PathBuf> {
    let base = base_dir()?;
    let dir = base.join(name);
    remove_run_dir(&dir);
    fs::create_dir_all(dir.join("sock")).ok()?;
    for d in [&base, &dir] {
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).ok()?;
    }
    // Inside podman's user namespace, uid 1000 = the box user's subuid on the host.
    let sock = dir.join("sock");
    let chown = format!("{BOX_UID}:{BOX_UID}");
    let ok = podman_unshare(&["chown", &chown]).arg(&sock).status().is_ok_and(|s| s.success());
    let ok = ok && podman_unshare(&["chmod", "755"]).arg(&sock).status().is_ok_and(|s| s.success());
    ok.then_some(dir)
}

/// Removes a run folder, including files owned by the box user.
fn remove_run_dir(dir: &Path) {
    if dir.exists() {
        let _ = podman_unshare(&["rm", "-rf", "--"]).arg(dir).status();
    }
}

fn podman_unshare(args: &[&str]) -> Command {
    let mut c = Command::new("podman");
    c.arg("unshare").args(args);
    c
}

/// Stops and deletes every sandbox (a box that ignores the stop signal is killed),
/// then removes leftovers.
pub fn stop() -> ExitCode {
    let filter = format!("label={LABEL}");
    let removed = podman()
        .args(["rm", "--force", "--time", "3", "--filter", &filter])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().count())
        .unwrap_or(0);
    sweep();
    let left = podman().args(["ps", "--all", "--quiet", "--filter", &filter]).output();
    match left {
        Ok(o) if o.status.success() && o.stdout.is_empty() => {
            println!("stopped and deleted {removed} sandbox(es)");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("some sandboxes are still there: check `podman ps --all --filter {filter}`");
            ExitCode::FAILURE
        }
    }
}

pub fn status() -> ExitCode {
    let cleaned = sweep();
    if cleaned > 0 {
        println!("removed {cleaned} leftover(s)");
    }
    let out = podman()
        .args(["ps", "--filter", &format!("label={LABEL}"), "--format", "{{.Names}}\t{{.RunningFor}}"])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let list = String::from_utf8_lossy(&o.stdout);
            if list.trim().is_empty() {
                println!("no sandbox running");
            } else {
                print!("{list}");
            }
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("could not ask podman");
            ExitCode::FAILURE
        }
    }
}
