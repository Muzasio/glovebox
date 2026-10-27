//! Checks the host for everything Mode A and Mode B need and prints a fix for each gap.

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Local tag of the browser image that `setup` builds.
pub const IMAGE: &str = "localhost/safe-browser:latest";
/// Image label holding the recipe fingerprint (see `setup::recipe_id`).
pub const RECIPE_LABEL: &str = "safe-browser.recipe";

#[derive(Clone, Copy)]
pub enum Family {
    Arch,
    Debian,
    Fedora,
    Suse,
    Unknown,
}

impl Family {
    /// Picks the family from /etc/os-release `ID` and `ID_LIKE` (e.g. kali -> debian).
    fn detect(ids: &str) -> Self {
        for id in ids.split_whitespace() {
            match id {
                "arch" => return Self::Arch,
                "debian" | "ubuntu" => return Self::Debian,
                "fedora" | "rhel" => return Self::Fedora,
                "suse" | "opensuse" => return Self::Suse,
                _ => {}
            }
        }
        Self::Unknown
    }

    /// Package name for this family. `pkgs` is (arch, debian, fedora, suse).
    fn pick(self, pkgs: (&'static str, &'static str, &'static str, &'static str)) -> &'static str {
        match self {
            Self::Arch | Self::Unknown => pkgs.0,
            Self::Debian => pkgs.1,
            Self::Fedora => pkgs.2,
            Self::Suse => pkgs.3,
        }
    }

    /// Commands that install `pkgs`, or `None` on an unknown distro.
    pub fn install_cmds(self, pkgs: &[&str]) -> Option<Vec<Vec<String>>> {
        let base: &[&str] = match self {
            Self::Arch => &["sudo", "pacman", "-S", "--needed"],
            Self::Debian => &["sudo", "apt", "install"],
            Self::Fedora => &["sudo", "dnf", "install"],
            Self::Suse => &["sudo", "zypper", "install"],
            Self::Unknown => return None,
        };
        let cmd = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let install = base.iter().chain(pkgs).map(|s| s.to_string()).collect();
        let mut cmds = vec![];
        if let Self::Debian = self {
            // Fresh Debian/Kali installs often have an empty package list.
            cmds.push(cmd(&["sudo", "apt", "update"]));
            // Debian/Ubuntu have no xpra 6 (Kali's is 3.x): use xpra.org's repo, key shipped by extrepo.
            if pkgs.contains(&"xpra") {
                cmds.push(cmd(&["sudo", "apt", "install", "extrepo"]));
                cmds.push(cmd(&["sudo", "extrepo", "enable", "xpra"]));
                cmds.push(cmd(&["sudo", "apt", "update"]));
            }
        }
        cmds.push(install);
        Some(cmds)
    }
}

/// What `setup` can do about a failed check. `None` means: fix by hand.
#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Package(&'static str),
    Runsc,
    SubIds,
    Image,
    VmDisk,
}

pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
    pub fix: String,
    pub action: Option<Action>,
}

pub fn family() -> (Family, String) {
    let os = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        os.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim_matches('"').to_string())
            .unwrap_or_default()
    };
    let name = field("PRETTY_NAME");
    let name = if name.is_empty() { "unknown".into() } else { name };
    (Family::detect(&format!("{} {}", field("ID"), field("ID_LIKE"))), name)
}

pub fn run() -> ExitCode {
    let (family, name) = family();
    println!("System: {name}\n");

    let checks = checks(family);
    print_checks(&checks);

    let a_ready = checks.iter().all(|c| c.ok);
    println!("\nMode A: {}", if a_ready { "ready" } else { "not ready (run `safe-browser setup`, or fix the MISS lines by hand)" });

    println!("\nMode B (microVM, also needs everything above):");
    let vm = vm_checks();
    print_checks(&vm);
    let b_ready = a_ready && vm.iter().all(|c| c.ok);
    println!("\nMode B: {}", if b_ready { "ready" } else { "not ready" });
    if a_ready { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn print_checks(checks: &[Check]) {
    for c in checks {
        let mark = if c.ok { "ok  " } else { "MISS" };
        println!("[{mark}] {:<16} {}", c.name, c.detail);
        if !c.ok {
            println!("       fix: {}", c.fix);
        }
    }
}

/// What Mode B needs on top of Mode A: KVM, a tap device, and the VM disk made from the image.
pub fn vm_checks() -> Vec<Check> {
    let kvm = fs::OpenOptions::new().read(true).write(true).open("/dev/kvm").is_ok();
    let tun = Path::new("/dev/net/tun").exists();
    let disk = vm_disk_current();
    vec![
        Check {
            name: "KVM",
            ok: kvm,
            detail: if kvm { "/dev/kvm usable".into() } else { "/dev/kvm missing or not allowed".into() },
            fix: "enable virtualization (VT-x/AMD-V) in the firmware; then: sudo usermod -aG kvm $USER and log in again".into(),
            action: None,
        },
        Check {
            name: "tun device",
            ok: tun,
            detail: if tun { "/dev/net/tun".into() } else { "/dev/net/tun missing".into() },
            fix: "sudo modprobe tun".into(),
            action: None,
        },
        Check {
            name: "VM disk",
            ok: disk,
            detail: if disk { "made from the current image".into() } else { "missing or older than the image".into() },
            fix: "safe-browser setup (makes it from the browser image, ~3 GB)".into(),
            action: Some(Action::VmDisk),
        },
    ]
}

/// `<data>/vm/disk.ext4`: the browser image as a read-only VM disk.
pub fn vm_disk() -> Option<PathBuf> {
    data_dir().map(|d| d.join("vm").join("disk.ext4"))
}

/// Id of the built browser image, if any.
pub fn image_id() -> Option<String> {
    let out = Command::new(which("podman")?).args(["image", "inspect", "--format", "{{.Id}}", IMAGE]).output().ok()?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !id.is_empty()).then_some(id)
}

/// True when the VM disk exists and was made from the current image (its id is stored next to it).
fn vm_disk_current() -> bool {
    let Some(disk) = vm_disk() else { return false };
    let stamp = fs::read_to_string(disk.with_extension("image-id")).unwrap_or_default();
    disk.exists() && image_id().is_some_and(|id| id == stamp.trim())
}

pub fn checks(family: Family) -> Vec<Check> {
    let uid = euid();
    let root = uid == Some(0);
    let mut out = vec![Check {
        name: "normal user",
        ok: !root,
        detail: if root { "running as root".into() } else { "not root".into() },
        fix: "rootless podman needs a normal user: create one (sudo adduser <name>) and log in as it".into(),
        action: None,
    }];

    for (name, pkgs) in [
        ("podman", ("podman", "podman", "podman", "podman")),
        ("newuidmap", ("shadow", "uidmap", "shadow-utils", "shadow")),
    ] {
        out.push(package(name, which(name), family.pick(pkgs), family));
    }
    // The browser window comes through an xpra client; the image has an xpra 6 server.
    let xpra = which("xpra");
    let version = xpra.as_ref().and_then(|p| Command::new(p).arg("--version").output().ok());
    let version = version.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let major = version.trim_start_matches("xpra v").split('.').next().and_then(|m| m.parse::<u32>().ok());
    let mut check = package("xpra client", xpra.filter(|_| major >= Some(6)), "xpra", family);
    if major.is_some_and(|m| m < 6) {
        check.detail = format!("{version} is too old (need 6 or newer)");
    }
    out.push(check);

    let net = which("pasta").or_else(|| which("slirp4netns"));
    out.push(package("pasta", net, "passt", family));

    let url = runsc_url();
    let runsc = runsc_path();
    out.push(Check {
        name: "runsc",
        ok: runsc.is_some(),
        detail: found(&runsc),
        fix: format!(
            "cd \"$(mktemp -d)\" && curl -fsSL -O {url}/gvisor.tar.zstd -O {url}/gvisor.tar.zstd.sha512 && \
             sha512sum -c gvisor.tar.zstd.sha512 && mkdir -p ~/.local/share/safe-browser/gvisor && \
             tar --zstd -xf gvisor.tar.zstd -C ~/.local/share/safe-browser/gvisor"
        ),
        action: Some(Action::Runsc),
    });
    // The gVisor release is a .tar.zstd; minimal installs (Kali, Debian) lack zstd.
    if runsc.is_none() {
        out.push(package("zstd", which("zstd"), "zstd", family));
    }

    // Built from this program's recipe? An older image lacks Mode B parts or fixes.
    let label = which("podman").and_then(|p| {
        let f = format!("{{{{index .Labels \"{RECIPE_LABEL}\"}}}}");
        let o = Command::new(p).args(["image", "inspect", "--format", &f, IMAGE]).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    });
    let image = label.as_deref() == Some(crate::setup::recipe_id().as_str());
    out.push(Check {
        name: "browser image",
        ok: image,
        detail: match (&label, image) {
            (_, true) => IMAGE.into(),
            (Some(_), false) => "older than this program (rebuild)".into(),
            (None, _) => "not built".into(),
        },
        fix: "safe-browser setup (builds it, ~1.6 GB)".into(),
        action: Some(Action::Image),
    });

    if !root {
        let user = user_name(uid);
        for file in ["/etc/subuid", "/etc/subgid"] {
            let ok = has_sub_range(file, user.as_deref(), uid);
            out.push(Check {
                name: if file.ends_with("uid") { "subuid range" } else { "subgid range" },
                ok,
                detail: if ok { format!("{file} has an entry") } else { format!("no entry in {file}") },
                fix: "sudo usermod --add-subuids 100000-165535 --add-subgids 100000-165535 $USER".into(),
                action: Some(Action::SubIds),
            });
        }
    }

    let max_ns = read_num("/proc/sys/user/max_user_namespaces").unwrap_or(0);
    // Only older Debian kernels have this switch; missing means allowed.
    let clone_ok = read_num("/proc/sys/kernel/unprivileged_userns_clone").is_none_or(|v| v == 1);
    out.push(Check {
        name: "user namespaces",
        ok: max_ns > 0 && clone_ok,
        detail: format!("max_user_namespaces={max_ns}"),
        fix: "sudo sysctl kernel.unprivileged_userns_clone=1 user.max_user_namespaces=28633".into(),
        action: None,
    });

    let cg2 = Path::new("/sys/fs/cgroup/cgroup.controllers").exists();
    out.push(Check {
        name: "cgroups v2",
        ok: cg2,
        detail: if cg2 { "unified".into() } else { "v1 or hybrid".into() },
        fix: "add systemd.unified_cgroup_hierarchy=1 to the kernel command line and reboot".into(),
        action: None,
    });

    let display = match (env::var_os("WAYLAND_DISPLAY"), env::var_os("DISPLAY")) {
        (Some(_), _) => Some("Wayland"),
        (None, Some(_)) => Some("X11"),
        _ => None,
    };
    out.push(Check {
        name: "display",
        ok: display.is_some(),
        detail: display.unwrap_or("no WAYLAND_DISPLAY or DISPLAY").into(),
        fix: "run from inside a desktop session".into(),
        action: None,
    });

    out
}

fn package(name: &'static str, path: Option<PathBuf>, pkg: &'static str, family: Family) -> Check {
    let fix = family
        .install_cmds(&[pkg])
        .map(|cmds| cmds.last().unwrap().join(" "))
        .unwrap_or_else(|| format!("install '{pkg}' with your package manager"));
    Check { name, ok: path.is_some(), detail: found(&path), fix, action: Some(Action::Package(pkg)) }
}

fn found(path: &Option<PathBuf>) -> String {
    path.as_ref().map_or("not found".into(), |p| p.display().to_string())
}

/// Official gVisor release folder for this CPU.
pub fn runsc_url() -> String {
    format!("https://storage.googleapis.com/gvisor/releases/release/latest/{}", env::consts::ARCH)
}

/// Program data folder: `$XDG_DATA_HOME/safe-browser`, default `~/.local/share/safe-browser`.
pub fn data_dir() -> Option<PathBuf> {
    let base = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".local/share")))?;
    Some(base.join("safe-browser"))
}

/// Where setup unpacks gVisor (runsc needs its `gvisor-bin/` folder next to it).
pub fn gvisor_dir() -> Option<PathBuf> {
    data_dir().map(|d| d.join("gvisor"))
}

/// runsc from `$PATH`, or the copy setup installed.
pub fn runsc_path() -> Option<PathBuf> {
    which("runsc").or_else(|| gvisor_dir().map(|d| d.join("runsc")).filter(|p| is_exec(p)))
}

/// Finds an executable in `$PATH`, like `command -v`.
pub fn which(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?).map(|dir| dir.join(name)).find(|p| is_exec(p))
}

fn is_exec(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Effective uid from /proc (no libc needed).
pub fn euid() -> Option<u32> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("Uid:"))?;
    line.split_whitespace().nth(2)?.parse().ok()
}

pub fn user_name(uid: Option<u32>) -> Option<String> {
    let uid = uid?.to_string();
    fs::read_to_string("/etc/passwd")
        .ok()?
        .lines()
        .find_map(|l| {
            let mut f = l.split(':');
            let name = f.next()?;
            (f.nth(1)? == uid).then(|| name.to_string())
        })
        .or_else(|| env::var("USER").ok())
}

/// /etc/subuid lines are `name:start:count` or `uid:start:count`.
fn has_sub_range(file: &str, user: Option<&str>, uid: Option<u32>) -> bool {
    let uid = uid.map(|u| u.to_string());
    fs::read_to_string(file).is_ok_and(|s| {
        s.lines().any(|l| {
            let owner = l.split(':').next().unwrap_or("");
            Some(owner) == user || Some(owner) == uid.as_deref()
        })
    })
}

fn read_num(path: &str) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}
