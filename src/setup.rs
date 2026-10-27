//! Installs what the doctor found missing. Every step is shown and asked first.

use crate::doctor::{self, Action};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

const CONTAINERFILE: &str = include_str!("../image/Containerfile");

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
    // The build needs a context folder; the Containerfile copies nothing from it.
    let Some(ctx) = private_dir(&data, "build") else { return };
    let child = Command::new("podman")
        .args(["build", "-t", doctor::IMAGE, "-f", "-"])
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
