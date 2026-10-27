//! `gui`: one small window over the same commands as the CLI.
//! Buttons run this program's `start` / `stop` in the background, so the window never freezes.

use crate::sandbox::{Browser, Mode, LABEL};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::process::ExitCode;
use std::rc::Rc;

/// Boxes (container names) that run, or whose `start` has not finished yet.
#[derive(Default)]
struct State {
    running: Vec<String>,
    starting: Vec<String>,
}

/// One button per browser and mode.
type Buttons = Rc<Vec<(Browser, Mode, gtk::Button)>>;

pub fn run() -> ExitCode {
    // The id matches the installed launcher and icon (see `install`).
    let app = gtk::Application::builder()
        .application_id(crate::install::APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(build);
    // GTK must not read our own arguments ("gui").
    if app.run_with_args::<&str>(&[]) == glib::ExitCode::SUCCESS {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn build(app: &gtk::Application) {
    gtk::Window::set_default_icon_name(crate::install::APP_ID);
    let state = Rc::new(RefCell::new(State::default()));
    let message = gtk::Label::builder().wrap(true).xalign(0.0).selectable(true).build();
    let count = gtk::Label::builder().hexpand(true).xalign(1.0).build();

    let rows: Vec<(Mode, &str, gtk::Box)> = [(Mode::A, "Mode A  (gVisor box)"), (Mode::B, "Mode B  (Firecracker microVM, stronger)")]
        .into_iter()
        .map(|(m, title)| (m, title, gtk::Box::builder().spacing(8).homogeneous(true).build()))
        .collect();
    let buttons: Buttons = Rc::new(
        rows.iter()
            .flat_map(|(m, _, _)| Browser::ALL.iter().map(move |&b| (b, *m, gtk::Button::builder().label(b.title()).height_request(48).build())))
            .collect(),
    );
    for (b, m, button) in buttons.iter() {
        rows.iter().find(|r| r.0 == *m).expect("row per mode").2.append(button);
        let (b, m, state, buttons, message, count) = (*b, *m, state.clone(), buttons.clone(), message.clone(), count.clone());
        button.connect_clicked(move |_| {
            let name = b.box_name(m);
            state.borrow_mut().starting.push(name.clone());
            show(&state, &buttons, &count);
            message.set_text(&format!("starting {}...", b.title()));
            let (state, buttons, message, count) = (state.clone(), buttons.clone(), message.clone(), count.clone());
            let mode = if m == Mode::A { "a" } else { "b" };
            run_self(&["start", b.name(), "--mode", mode], move |text| {
                state.borrow_mut().starting.retain(|n| *n != name);
                message.set_text(&text);
                refresh(&state, &buttons, &count);
            });
        });
    }

    let stop = gtk::Button::builder().label("Stop all").css_classes(["destructive-action"]).build();
    {
        let (state, buttons, message, count) = (state.clone(), buttons.clone(), message.clone(), count.clone());
        stop.connect_clicked(move |_| {
            message.set_text("stopping...");
            let (state, buttons, message, count) = (state.clone(), buttons.clone(), message.clone(), count.clone());
            run_self(&["stop"], move |text| {
                message.set_text(&text);
                refresh(&state, &buttons, &count);
            });
        });
    }
    let bottom = gtk::Box::builder().spacing(8).build();
    bottom.append(&stop);
    bottom.append(&count);

    let root = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();
    for (_, title, row) in &rows {
        root.append(&gtk::Label::builder().label(*title).css_classes(["heading"]).xalign(0.0).build());
        root.append(row);
    }
    root.append(&bottom);
    root.append(&message);

    gtk::ApplicationWindow::builder()
        .application(app)
        .title("Safe Browser")
        .default_width(420)
        .child(&root)
        .build()
        .present();

    refresh(&state, &buttons, &count);
    glib::timeout_add_seconds_local(3, move || {
        refresh(&state, &buttons, &count);
        glib::ControlFlow::Continue
    });
}

/// Asks podman which boxes run, then updates the buttons.
fn refresh(state: &Rc<RefCell<State>>, buttons: &Buttons, count: &gtk::Label) {
    let filter = format!("label={LABEL}");
    let argv = ["podman", "--cgroup-manager=cgroupfs", "ps", "--filter", &filter, "--format", "{{.Names}}"];
    let argv: Vec<&OsStr> = argv.iter().map(OsStr::new).collect();
    let Ok(p) = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE) else {
        return;
    };
    let (state, buttons, count) = (state.clone(), buttons.clone(), count.clone());
    glib::spawn_future_local(async move {
        if let Ok((Some(out), _)) = p.communicate_utf8_future(None).await {
            state.borrow_mut().running = out.lines().map(String::from).collect();
            show(&state, &buttons, &count);
        }
    });
}

fn show(state: &RefCell<State>, buttons: &[(Browser, Mode, gtk::Button)], count: &gtk::Label) {
    let s = state.borrow();
    for (b, m, button) in buttons {
        let name = b.box_name(*m);
        button.set_sensitive(!s.running.contains(&name) && !s.starting.contains(&name));
    }
    count.set_text(&format!("running: {}", s.running.len()));
}

/// Runs this program with `args` in the background; `done` gets its output.
fn run_self(args: &[&str], done: impl FnOnce(String) + 'static) {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return done(format!("cannot find this program: {e}")),
    };
    let mut argv = vec![exe.as_os_str()];
    argv.extend(args.iter().map(OsStr::new));
    match gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE) {
        Ok(p) => {
            glib::spawn_future_local(async move {
                let text = match p.communicate_utf8_future(None).await {
                    Ok((out, _)) => out.map(|s| s.trim().to_string()).unwrap_or_default(),
                    Err(e) => e.to_string(),
                };
                done(text);
            });
        }
        Err(e) => done(format!("cannot run: {e}")),
    }
}
