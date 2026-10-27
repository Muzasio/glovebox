//! Settings: a small encrypted file, overridable by env vars and `start` flags.
//! Encrypted and tamper-checked by `systemd-creds --user` (systemd holds the key:
//! host key, plus the TPM when there is one). Never written as plain text.

use crate::sandbox::Browser;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

/// Ties the encrypted file to this program: decrypting it under another name fails.
const CRED_NAME: &str = "safe-browser";

struct Key {
    name: &'static str,
    default: &'static str,
    help: &'static str,
    check: fn(&str) -> bool,
}

const KEYS: &[Key] = &[
    Key { name: "browser", default: "tor", help: "box for `start` without a name: tor, mullvad or librewolf", check: |v| Browser::from_name(v).is_some() },
    Key { name: "mode", default: "a", help: "a = gVisor box, b = Firecracker microVM (stronger, needs KVM)", check: |v| crate::sandbox::Mode::from_name(v).is_some() },
    Key { name: "memory", default: "4G", help: "memory limit for the whole box, 512M to 64G", check: |v| size_in(v, 512 << 20, 64 << 30) },
    Key { name: "tasks", default: "1024", help: "process and thread limit, 64 to 65536", check: |v| num_in(v, 64, 65_536) },
    Key { name: "timeout", default: "7200", help: "seconds until the box stops by itself, 60 to 86400", check: |v| num_in(v, 60, 86_400) },
    Key { name: "home", default: "1G", help: "RAM size of the browser's home folder, 64M to 16G", check: |v| size_in(v, 64 << 20, 16 << 30) },
];

fn num_in(v: &str, min: u64, max: u64) -> bool {
    v.parse::<u64>().is_ok_and(|n| (min..=max).contains(&n))
}

/// Sizes like `512M` or `4G` (no other forms, so systemd and tmpfs read them the same).
fn size_in(v: &str, min: u64, max: u64) -> bool {
    let (num, unit) = v.split_at(v.len().saturating_sub(1));
    let shift = match unit {
        "M" => 20,
        "G" => 30,
        _ => return false,
    };
    num.parse::<u64>().ok().and_then(|n| n.checked_shl(shift)).is_some_and(|b| (min..=max).contains(&b))
}

/// `(name, value)` pairs given as `start` flags.
pub type Flags = Vec<(String, String)>;

/// Final values, in `KEYS` order.
pub struct Settings(Vec<String>);

impl Settings {
    pub fn get(&self, name: &str) -> &str {
        let i = KEYS.iter().position(|k| k.name == name).expect("known setting");
        &self.0[i]
    }
}

/// Resolves every setting: flag > env var > file > default. `flags` are `(name, value)` pairs.
pub fn load(flags: &Flags) -> Result<Settings, String> {
    let file = read_file()?;
    let mut out = Vec::new();
    for k in KEYS {
        let (value, from) = source(k, flags, &file);
        if !(k.check)(&value) {
            return Err(format!("{}: bad value \"{value}\" from {from} ({})", k.name, k.help));
        }
        out.push(value);
    }
    Ok(Settings(out))
}

fn source(k: &Key, flags: &[(String, String)], file: &[(String, String)]) -> (String, String) {
    let env_name = format!("SAFE_BROWSER_{}", k.name.to_uppercase());
    if let Some((_, v)) = flags.iter().rev().find(|(n, _)| n == k.name) {
        (v.clone(), format!("--{}", k.name))
    } else if let Ok(v) = std::env::var(&env_name) {
        (v, env_name)
    } else if let Some((_, v)) = file.iter().find(|(n, _)| n == k.name) {
        (v.clone(), "settings file".into())
    } else {
        (k.default.into(), "default".into())
    }
}

/// `$XDG_CONFIG_HOME/safe-browser/settings.cred` (or `~/.config/...`).
fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    base.is_absolute().then(|| base.join("safe-browser").join("settings.cred"))
}

fn creds(action: &str) -> Command {
    let mut c = Command::new("systemd-creds");
    c.args([action, "--user", &format!("--name={CRED_NAME}")]);
    c
}

/// Saved `key=value` pairs; none when there is no file.
fn read_file() -> Result<Vec<(String, String)>, String> {
    let Some(p) = path().filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let out = creds("decrypt").arg(&p).arg("-").stderr(Stdio::null()).output();
    match out {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| l.split_once('='))
            .filter(|(k, _)| KEYS.iter().any(|key| key.name == *k))
            .map(|(k, v)| (k.into(), v.into()))
            .collect()),
        _ => Err(format!(
            "cannot decrypt {} (changed, or made by another user or machine): safe-browser config reset",
            p.display()
        )),
    }
}

/// Encrypts and saves the pairs (only values that differ from the default).
fn write_file(pairs: &[(String, String)]) -> Result<(), String> {
    let p = path().ok_or("HOME is not set")?;
    let text: String = pairs.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let child = creds("encrypt").args(["-", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = child.map_err(|_| "systemd-creds not found: encrypted settings need systemd 256 or newer")?;
    child.stdin.take().unwrap().write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "systemd-creds could not encrypt (needs systemd 256+ with --user): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let dir = p.parent().expect("file has a folder");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    // Write next to it, then rename: the old file stays whole if anything fails.
    let tmp = dir.join(".settings.cred.new");
    let _ = fs::remove_file(&tmp);
    let res = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(&out.stdout))
        .and_then(|_| fs::rename(&tmp, &p));
    res.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot save {}: {e}", p.display())
    })
}

/// `config`, `config set <key> <value>`, `config reset`.
pub fn run(args: &[String]) -> ExitCode {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let res = match args.as_slice() {
        [] => show(),
        ["set", key, value] => set(key, value),
        ["reset"] => reset(),
        _ => Err("usage: safe-browser config [set <key> <value> | reset]".into()),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn show() -> Result<(), String> {
    let file = read_file()?;
    for k in KEYS {
        let (value, from) = source(k, &[], &file);
        println!("{:<8} {value:<6} ({from})  {}", k.name, k.help);
    }
    println!("\nchange: safe-browser config set <key> <value>   once: start --<key> <value>   env: SAFE_BROWSER_<KEY>");
    Ok(())
}

fn set(key: &str, value: &str) -> Result<(), String> {
    let k = KEYS.iter().find(|k| k.name == key).ok_or_else(|| {
        let names: Vec<_> = KEYS.iter().map(|k| k.name).collect();
        format!("unknown setting \"{key}\" (one of: {})", names.join(", "))
    })?;
    if !(k.check)(value) {
        return Err(format!("{key}: bad value \"{value}\" ({})", k.help));
    }
    let mut pairs: Vec<_> = read_file()?.into_iter().filter(|(n, _)| n != key).collect();
    if value != k.default {
        pairs.push((key.into(), value.into()));
    }
    write_file(&pairs)?;
    println!("{key} = {value} (saved, encrypted)");
    Ok(())
}

fn reset() -> Result<(), String> {
    match path() {
        Some(p) if p.exists() => fs::remove_file(&p).map_err(|e| format!("cannot remove {}: {e}", p.display()))?,
        _ => {}
    }
    println!("settings back to defaults");
    Ok(())
}
