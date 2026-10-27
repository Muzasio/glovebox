mod doctor;
mod gui;
mod install;
mod sandbox;
mod settings;
mod setup;

use std::process::ExitCode;

const HELP: &str = "\
Usage: safe-browser <command>

Commands:
  gui                            open the window (browsers for Mode A and B, Stop all)
  doctor                         check what Mode A needs and how to fix what is missing
  setup                          install what is missing (asks before every step)
  start [tor|mullvad|librewolf]  open a browser in a sandbox (no name: the `browser` setting)
         [--mode a|b]               a = gVisor box, b = Firecracker microVM
         [--memory 4G] [--tasks N]  flags change a setting for this run only
         [--timeout S] [--home 1G]
  config                         show settings (encrypted file, env SAFE_BROWSER_<KEY>)
  config set <key> <value>       change a setting
  config reset                   back to defaults
  stop                           stop and delete every sandbox
  status                         list running sandboxes
  install                        add the `safe-browser` command, icon and app-menu launcher
  uninstall                      remove those three again
  help                           show this text";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("doctor") => doctor::run(),
        Some("setup") => setup::run(),
        Some("start") => sandbox::start(&args[1..]),
        Some("config") => settings::run(&args[1..]),
        Some("gui") => gui::run(),
        Some("install") => install::install(),
        Some("uninstall") => install::uninstall(),
        Some("stop") => sandbox::stop(),
        Some("status") => sandbox::status(),
        // Internal: started by `start`, shows the window and cleans up after it.
        Some("_attach") => sandbox::attach(args.get(1).map(String::as_str), args.get(2).map(String::as_str)),
        None | Some("help" | "-h" | "--help") => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("unknown command: {other}\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}
