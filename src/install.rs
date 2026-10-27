//! `install` / `uninstall`: puts this program, its icon and a desktop launcher in your
//! home folder (no root). Paths are found at run time from XDG / HOME.

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// GTK application id; the launcher and icon carry the same name, so the desktop
/// can match the window to its icon.
pub const APP_ID: &str = "local.SafeBrowser";
const ICON: &str = include_str!("../assets/safe-browser.svg");

struct Paths {
    bin: PathBuf,
    desktop: PathBuf,
    icon: PathBuf,
}

fn paths() -> Option<Paths> {
    let home = PathBuf::from(env::var_os("HOME")?);
    if !home.is_absolute() {
        return None;
    }
    let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or(home.join(".local/share"));
    Some(Paths {
        bin: home.join(".local/bin/safe-browser"),
        desktop: data.join("applications").join(format!("{APP_ID}.desktop")),
        icon: data.join("icons/hicolor/scalable/apps").join(format!("{APP_ID}.svg")),
    })
}

/// Writes next to the target, then renames, so a half-written file never replaces a good one.
fn write(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = path.with_extension("new");
    fs::write(&tmp, data)
        .and_then(|_| fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)))
        .and_then(|_| fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("{}: {e}", path.display())
        })
}

pub fn install() -> ExitCode {
    let Some(p) = paths() else {
        eprintln!("HOME is not set");
        return ExitCode::FAILURE;
    };
    let exe = match env::current_exe().and_then(fs::read) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("cannot read this program: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Desktop files quote paths with "..."; these characters would break that.
    let bin = p.bin.display().to_string();
    if bin.contains(['"', '`', '$', '\\', '\n']) {
        eprintln!("unsupported characters in {bin}");
        return ExitCode::FAILURE;
    }
    let desktop = format!(
        "[Desktop Entry]\nType=Application\nName=Safe Browser\n\
         Comment=Open untrusted links in a throwaway sandbox browser\n\
         Exec=\"{bin}\" gui\nIcon={APP_ID}\nStartupWMClass={APP_ID}\nTerminal=false\n\
         Categories=System;Security;\n"
    );
    let res = write(&p.bin, &exe, 0o755)
        .and_then(|_| write(&p.icon, ICON.as_bytes(), 0o644))
        .and_then(|_| write(&p.desktop, desktop.as_bytes(), 0o644));
    if let Err(e) = res {
        eprintln!("install failed: {e}");
        return ExitCode::FAILURE;
    }
    for f in [&p.bin, &p.icon, &p.desktop] {
        println!("installed {}", f.display());
    }
    let on_path = env::var_os("PATH").is_some_and(|v| env::split_paths(&v).any(|d| Some(d.as_path()) == p.bin.parent()));
    if !on_path {
        println!("note: {} is not in your PATH; add it to use `safe-browser` in a terminal", p.bin.parent().unwrap().display());
    }
    println!("\"Safe Browser\" is now in your app menu.");
    ExitCode::SUCCESS
}

pub fn uninstall() -> ExitCode {
    let Some(p) = paths() else {
        eprintln!("HOME is not set");
        return ExitCode::FAILURE;
    };
    for f in [&p.desktop, &p.icon, &p.bin] {
        match fs::remove_file(f) {
            Ok(()) => println!("removed {}", f.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("cannot remove {}: {e}", f.display()),
        }
    }
    println!("Settings, the browser image and the VM disk stay (remove them with podman / by hand).");
    ExitCode::SUCCESS
}
