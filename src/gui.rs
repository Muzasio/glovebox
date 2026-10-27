//! `gui`: one small window over the same commands as the CLI.
//! Buttons run this program's `start` / `stop` in the background, so the window never freezes.

use crate::sandbox::{Browser, LABEL};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::process::ExitCode;
use std::rc::Rc;

/// Browsers whose box is running, or whose `start` has not finished yet.
#[derive(Default)]
struct State {
    running: Vec<String>,
    starting: Vec<&'static str>,
}

pub fn run() -> ExitCode {
    let app = gtk::Application::builder().flags(gio::ApplicationFlags::NON_UNIQUE).build();
    app.connect_activate(build);
    // GTK must not read our own arguments ("gui").
    if app.run_with_args::<&str>(&[]) == glib::ExitCode::SUCCESS {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn build(app: &gtk::Application) {
    let state = Rc::new(RefCell::new(State::default()));
    let message = gtk::Label::builder().wrap(true).xalign(0.0).selectable(true).build();
    let count = gtk::Label::builder().hexpand(true).xalign(1.0).build();

    let row = gtk::Box::builder().spacing(8).homogeneous(true).build();
    let buttons: Rc<Vec<(Browser, gtk::Button)>> = Rc::new(
        Browser::ALL.iter().map(|&b| (b, gtk::Button::builder().label(b.title()).height_request(48).build())).collect(),
    );
    for (b, button) in buttons.iter() {
        row.append(button);
        let (b, state, buttons, message, count) = (*b, state.clone(), buttons.clone(), message.clone(), count.clone());
        button.connect_clicked(move |_| {
            state.borrow_mut().starting.push(b.name());
            show(&state, &buttons, &count);
            message.set_text(&format!("starting {}...", b.title()));
            let (state, buttons, message, count) = (state.clone(), buttons.clone(), message.clone(), count.clone());
            run_self(&["start", b.name()], move |text| {
                state.borrow_mut().starting.retain(|n| *n != b.name());
                message.set_text(&text);
                refresh(&state, &buttons, &count);
            });
        });
    }

    let mode_b = gtk::Button::builder()
        .label("Mode B  (microVM, coming later)")
        .height_request(48)
        .sensitive(false)
        .build();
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
    root.append(&gtk::Label::builder().label("Mode A  (gVisor box)").css_classes(["heading"]).xalign(0.0).build());
    root.append(&row);
    root.append(&mode_b);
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
fn refresh(state: &Rc<RefCell<State>>, buttons: &Rc<Vec<(Browser, gtk::Button)>>, count: &gtk::Label) {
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

fn show(state: &RefCell<State>, buttons: &[(Browser, gtk::Button)], count: &gtk::Label) {
    let s = state.borrow();
    for (b, button) in buttons {
        button.set_sensitive(!s.running.contains(&b.box_name()) && !s.starting.contains(&b.name()));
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
