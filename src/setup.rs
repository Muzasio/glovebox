//! Installs what the doctor found missing. Every step is shown and asked first.

use crate::doctor::{self, Action};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

const CONTAINERFILE: &str = include_str!("../image/Containerfile");
/// Files the Containerfile copies into the image (name, content, mode).
const CONTEXT: &[(&str, &str, u32)] = &[
    ("sandbox-init", include_str!("../image/sandbox-init"), 0o755),
    ("vm-runner", include_str!("../image/vm-runner"), 0o755),
    ("vm-init", include_str!("../image/vm-init"), 0o755),
    ("vm-bridge.py", include_str!("../image/vm-bridge.py"), 0o644),
];

/// Fingerprint of the image recipe (Containerfile + scripts), stored as an image label,
/// so the doctor can tell when the image is older than this program. (FNV-1a: stable.)
pub fn recipe_id() -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for text in std::iter::once(CONTAINERFILE).chain(CONTEXT.iter().map(|c| c.1)) {
        for b in text.bytes().chain([0]) {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

pub fn run() -> ExitCode {
    let (family, name) = doctor::family();
    println!("System: {name}\n");

    let missing: Vec<_> = doctor::checks(family).into_iter().filter(|c| !c.ok).collect();
    if missing.iter().any(|c| c.name == "normal user") {
        eprintln!("Running as root. Rootless podman needs a normal user: create one (sudo adduser <name>), log in as it, run setup again.");
        return ExitCode::FAILURE;
    }
    let has = |a: Action| missing.iter().any(|c| c.action == Some(a));

    let pkgs: Vec<&str> = missing
        .iter()
        .filter_map(|c| match c.action {
            Some(Action::Package(p)) => Some(p),
            _ => None,
        })
        .collect();
    if !pkgs.is_empty() {
        match family.install_cmds(&pkgs) {
            Some(cmds) => {
                for cmd in cmds {
                    if !ask_run(&cmd) {
                        break;
                    }
                }
            }
            None => println!("Unknown distro: install these by hand: {}", pkgs.join(" ")),
        }
    }
    // Rootless podman needs the id ranges before it can build.
    if has(Action::SubIds) {
        add_sub_ids();
    }
    if has(Action::Runsc) {
        install_runsc();
    }
    if has(Action::Image) {
        build_image();
    }
    // Mode B: the VM disk is made from the image, so it follows every image build.
    if doctor::image_id().is_some() && doctor::vm_checks().iter().any(|c| !c.ok && c.action == Some(Action::VmDisk)) {
        build_vm_disk();
    }
    for c in missing.iter().filter(|c| c.action.is_none()) {
        println!("\n{} must be fixed by hand: {}", c.name, c.fix);
    }

    println!("\nChecking again:\n");
    doctor::run()
}

/// Shows the command, asks y/N, runs it without a shell. True if it ran and succeeded.
fn ask_run(cmd: &[String]) -> bool {
    let mut cmd = cmd.to_vec();
    if cmd[0] == "sudo" && doctor::which("sudo").is_none() {
        match doctor::which("pkexec") {
            Some(_) => cmd[0] = "pkexec".into(),
            None => {
                println!("\nNeither sudo nor pkexec found. Run as an admin: {}", cmd[1..].join(" "));
                return false;
            }
        }
    }
    println!("\n$ {}", cmd.join(" "));
    if !ask("Run it?") {
        return false;
    }
    run_cmd(&cmd, None)
}

fn ask(question: &str) -> bool {
    print!("{question} [y/N] ");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).is_ok() && matches!(answer.trim(), "y" | "Y" | "yes")
}

fn run_cmd(cmd: &[String], dir: Option<&Path>) -> bool {
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..]);
    if let Some(d) = dir {
        c.current_dir(d);
    }
    match c.status() {
        Ok(s) if s.success() => true,
        Ok(s) => {
            println!("failed ({s}): {}", cmd.join(" "));
            false
        }
        Err(e) => {
            println!("could not start {}: {e}", cmd[0]);
            false
        }
    }
}

/// Downloads the official gVisor release, checks its sha512, unpacks it into the data folder.
fn install_runsc() {
    let (Some(data), Some(dest)) = (doctor::data_dir(), doctor::gvisor_dir()) else {
        println!("\nrunsc: HOME is not set, cannot pick an install folder");
        return;
    };
    for tool in ["curl", "zstd"] {
        if doctor::which(tool).is_none() {
            println!("\nrunsc: needs {tool}. Install it first, then run setup again.");
            return;
        }
    }
    let url = doctor::runsc_url();
    println!("\nrunsc (gVisor, ~60 MB): download {url}/gvisor.tar.zstd, check sha512, unpack to {}", dest.display());
    if !ask("Do it?") {
        return;
    }

    // Staging folder next to the target, so the final move is one rename.
    let Some(stage) = private_dir(&data, "download") else { return };
    if let Err(e) = fs::create_dir(stage.join("gvisor")) {
        println!("runsc: {e}");
        let _ = fs::remove_dir_all(&stage);
        return;
    }
    let files = ["gvisor.tar.zstd", "gvisor.tar.zstd.sha512"];
    let ok = files.iter().all(|f| {
        let cmd = ["curl", "-fsSL", "--proto", "=https", "-o", f, &format!("{url}/{f}")];
        run_cmd(&cmd.map(String::from), Some(&stage))
    }) && run_cmd(&["sha512sum", "-c", files[1]].map(String::from), Some(&stage))
        && run_cmd(&["tar", "--zstd", "-xf", files[0], "-C", "gvisor"].map(String::from), Some(&stage))
        && replace_dir(&stage.join("gvisor"), &dest);
    let _ = fs::remove_dir_all(&stage);
    if ok {
        println!("runsc installed: {}", dest.join("runsc").display());
    }
}

/// New `<data>/.<name>-<pid>` folder, mode 0700. `create` fails if the name
/// already exists, so a planted folder is never reused.
fn private_dir(data: &Path, name: &str) -> Option<std::path::PathBuf> {
    let dir = data.join(format!(".{name}-{}", std::process::id()));
    fs::create_dir_all(data)
        .and_then(|_| fs::set_permissions(data, fs::Permissions::from_mode(0o700)))
        .and_then(|_| fs::DirBuilder::new().mode(0o700).create(&dir))
        .map_err(|e| println!("cannot create {}: {e}", dir.display()))
        .ok()
        .map(|_| dir)
}

/// Builds the browser image from the Containerfile embedded in this program.
fn build_image() {
    let Some(data) = doctor::data_dir() else {
        println!("
image: HOME is not set");
        return;
    };
    println!("
Browser image (Tor Browser, Mullvad Browser, LibreWolf, Xpra; ~1.6 GB): build {}", doctor::IMAGE);
    if !ask("Do it?") {
        return;
    }
    // The build context holds only the image scripts embedded in this program.
    let Some(ctx) = private_dir(&data, "build") else { return };
    for (name, text, mode) in CONTEXT {
        let path = ctx.join(name);
        if let Err(e) = fs::write(&path, text).and_then(|_| fs::set_permissions(&path, fs::Permissions::from_mode(*mode))) {
            println!("cannot write {}: {e}", path.display());
            let _ = fs::remove_dir_all(&ctx);
            return;
        }
    }
    let mut build = Command::new("podman");
    build.args(["build", "-t", doctor::IMAGE, "-f", "-"]);
    build.arg("--label").arg(format!("{}={}", doctor::RECIPE_LABEL, recipe_id()));
    // Optional faster Debian mirror, e.g. SAFE_BROWSER_MIRROR=http://cdn-aws.deb.debian.org
    if let Some(m) = std::env::var("SAFE_BROWSER_MIRROR").ok().filter(|m| mirror_ok(m)) {
        build.arg("--build-arg").arg(format!("MIRROR={m}"));
    }
    let child = build
        .arg(&ctx)
        .stdin(Stdio::piped())
        .spawn();
    let ok = child.and_then(|mut c| {
        c.stdin.take().unwrap().write_all(CONTAINERFILE.as_bytes())?;
        c.wait()
    });
    let _ = fs::remove_dir_all(&ctx);
    match ok {
        Ok(s) if s.success() => println!("image built: {}", doctor::IMAGE),
        Ok(s) => println!("image build failed ({s}); run setup again (downloads can fail on slow networks)"),
        Err(e) => println!("could not start podman: {e}"),
    }
}

/// `http(s)://host[/path]` with plain characters only (it ends up in a sed command in the build).
fn mirror_ok(m: &str) -> bool {
    let rest = m.strip_prefix("http://").or_else(|| m.strip_prefix("https://"));
    let ok = rest.is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || "-./_".contains(c)));
    if !ok {
        println!("ignoring SAFE_BROWSER_MIRROR (use http://host/path)");
    }
    ok
}

/// Mode B: turns the browser image into a read-only VM disk (ext4), without root:
/// a throwaway box with no network reads the image and runs mkfs.ext4 on it.
fn build_vm_disk() {
    let (Some(disk), Some(id)) = (doctor::vm_disk(), doctor::image_id()) else { return };
    println!("\nMode B VM disk (~3 GB, from the browser image): make {}", disk.display());
    if !ask("Do it?") {
        return;
    }
    let dir = disk.parent().expect("disk has a folder");
    if let Err(e) = fs::DirBuilder::new().recursive(true).mode(0o700).create(dir) {
        println!("cannot create {}: {e}", dir.display());
        return;
    }
    // Size: what the image uses plus room for ext4's own data.
    let script = "s=$(du -sm /src | cut -f1) && mkfs.ext4 -q -d /src -L sb-root /out/disk.ext4.new $((s * 12 / 10 + 300))M";
    let ok = Command::new("podman")
        .args(["run", "--rm", "--pull=never", "--network=none", "--cap-drop=ALL", "--read-only"])
        // Read every file of the image (some folders are private to their owner); nothing else.
        .arg("--cap-add=DAC_READ_SEARCH")
        .arg("--mount")
        .arg(format!("type=image,source={},target=/src", doctor::IMAGE))
        .arg("--volume")
        .arg(format!("{}:/out:rw", dir.display()))
        .args(["--user", "root", "--entrypoint", "sh", doctor::IMAGE, "-c", script])
        .status()
        .is_ok_and(|s| s.success());
    let new = dir.join("disk.ext4.new");
    let saved = ok
        // Readable by the box user that runs Firecracker; the 0700 folder keeps others out.
        && fs::set_permissions(&new, fs::Permissions::from_mode(0o644)).is_ok()
        && fs::rename(&new, &disk).is_ok()
        && fs::write(disk.with_extension("image-id"), &id).is_ok();
    if saved {
        println!("VM disk made: {}", disk.display());
    } else {
        let _ = fs::remove_file(&new);
        println!("VM disk failed; run setup again");
    }
}

fn replace_dir(from: &Path, to: &Path) -> bool {
    let res = match fs::remove_dir_all(to) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => fs::rename(from, to),
    };
    res.map_err(|e| println!("runsc: cannot install to {}: {e}", to.display())).is_ok()
}

/// Adds a 65536-id range for this user, after every range already in use.
fn add_sub_ids() {
    let Some(user) = doctor::user_name(doctor::euid()) else {
        println!("\nsubuid/subgid: cannot find your user name");
        return;
    };
    let end_of = |file| {
        fs::read_to_string(file).unwrap_or_default().lines().filter_map(|l| {
            let mut f = l.split(':').skip(1).map(|n| n.trim().parse::<u64>());
            Some(f.next()?.ok()? + f.next()?.ok()?)
        }).max().unwrap_or(0)
    };
    let start = end_of("/etc/subuid").max(end_of("/etc/subgid")).max(100_000);
    let range = format!("{start}-{}", start + 65_535);
    let cmd = ["sudo", "usermod", "--add-subuids", &range, "--add-subgids", &range, &user];
    if ask_run(&cmd.map(String::from)) {
        // Podman must pick up the new ranges.
        let _ = run_cmd(&["podman".into(), "system".into(), "migrate".into()], None);
    }
}
