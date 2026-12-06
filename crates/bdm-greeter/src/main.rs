mod client;
mod plugins;

use bdm_core::config::Config;
use bdm_core::protocol::PowerOp;
use chrono::Local;
use client::Backend;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, CssProvider, DropDown,
    EventControllerKey, EventControllerMotion, Label, Orientation, PasswordEntry, StringList,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use plugins::PluginHost;
use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

const DEFAULT_CSS: &str = include_str!("style.css");

struct CliArgs {
    config_path: PathBuf,
    plugin_dir_override: Option<String>,
    preview: bool,
}

fn parse_args() -> CliArgs {
    let mut config_path = PathBuf::from("/etc/bdm/config.toml");
    let mut plugin_dir_override = None;
    let mut preview = false;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--preview" => preview = true,
            "--config" => {
                if let Some(p) = it.next() {
                    config_path = PathBuf::from(p);
                }
            }
            "--plugin-dir" => {
                if let Some(p) = it.next() {
                    plugin_dir_override = Some(p);
                }
            }
            _ => {}
        }
    }

    CliArgs {
        config_path,
        plugin_dir_override,
        preview,
    }
}

fn collect_monitors() -> Vec<gdk::Monitor> {
    let Some(display) = gdk::Display::default() else {
        return Vec::new();
    };
    let list = display.monitors();
    let mut out = Vec::new();
    for i in 0..list.n_items() {
        if let Some(obj) = list.item(i) {
            if let Ok(mon) = obj.downcast::<gdk::Monitor>() {
                out.push(mon);
            }
        }
    }
    out
}

fn find_monitor_by_connector(connector: &str) -> Option<gdk::Monitor> {
    collect_monitors().into_iter().find(|m| {
        m.connector()
            .map(|c| c.as_str() == connector)
            .unwrap_or(false)
    })
}

/// Query Hyprland's local IPC socket directly (no subprocess) to find which
/// monitor currently contains the mouse pointer (falling back to the focused monitor).
fn hyprland_cursor_monitor() -> Option<String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let sock_path = format!("{runtime}/hypr/{sig}/.socket.sock");

    let query = |cmd: &str| -> Option<String> {
        let mut s = UnixStream::connect(&sock_path).ok()?;
        let _ = s.set_read_timeout(Some(Duration::from_millis(50)));
        let _ = s.set_write_timeout(Some(Duration::from_millis(50)));
        s.write_all(cmd.as_bytes()).ok()?;
        let mut buf = String::new();
        s.read_to_string(&mut buf).ok()?;
        Some(buf)
    };

    let cursor_val: serde_json::Value = serde_json::from_str(&query("j/cursorpos")?).ok()?;
    let cx = cursor_val.get("x")?.as_f64()?;
    let cy = cursor_val.get("y")?.as_f64()?;

    let mons_val: serde_json::Value = serde_json::from_str(&query("j/monitors")?).ok()?;
    let mons = mons_val.as_array()?;

    let mut focused_fallback: Option<String> = None;
    for m in mons {
        let name = m.get("name")?.as_str()?;
        if m.get("focused").and_then(|v| v.as_bool()).unwrap_or(false) {
            focused_fallback = Some(name.to_string());
        }
        let mx = m.get("x")?.as_f64()?;
        let my = m.get("y")?.as_f64()?;
        let scale = m.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0).max(0.1);
        let mut mw = m.get("width")?.as_f64()? / scale;
        let mut mh = m.get("height")?.as_f64()? / scale;
        let transform = m.get("transform").and_then(|v| v.as_i64()).unwrap_or(0);
        if matches!(transform, 1 | 3 | 5 | 7) {
            std::mem::swap(&mut mw, &mut mh);
        }
        if cx >= mx && cx < mx + mw && cy >= my && cy < my + mh {
            return Some(name.to_string());
        }
    }

    focused_fallback
}

fn apply_css(extra: &[String]) {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let provider = CssProvider::new();
    let mut full = String::from(DEFAULT_CSS);
    for snippet in extra {
        full.push('\n');
        full.push_str(snippet);
    }
    provider.load_from_string(&full);
    gtk4::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn main() {
    let cli = parse_args();
    let mut cfg = Config::load(&cli.config_path).unwrap_or_default();
    if let Some(pdir) = cli.plugin_dir_override {
        cfg.greeter.plugin_dirs.insert(0, pdir);
    }

    let socket_path = std::env::var("BDM_SOCKET").unwrap_or_else(|_| cfg.daemon.socket_path.clone());
    let backend = Rc::new(if cli.preview {
        Backend::Preview
    } else {
        Backend::Daemon { socket_path }
    });

    let plugin_host = Rc::new(RefCell::new(
        PluginHost::new(&cfg).expect("failed to initialize Lua plugin host"),
    ));

    let app = Application::builder()
        .application_id("org.bdm.greeter")
        .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let cfg_rc = Rc::new(cfg);
    let preview_flag = cli.preview;

    let host_activate = Rc::clone(&plugin_host);
    let cfg_activate = Rc::clone(&cfg_rc);
    let backend_activate = Rc::clone(&backend);

    app.connect_activate(move |app| {
        host_activate.borrow().emit_init();
        let extra_css = host_activate.borrow().take_extra_css();
        apply_css(&extra_css);

        let state = backend_activate.fetch_state().unwrap_or_else(|e| {
            eprintln!("bdm-greeter: {e}");
            client::GreeterState {
                hostname: "linux".into(),
                users: Vec::new(),
                sessions: Vec::new(),
                last_user: None,
                last_session: None,
            }
        });

        let monitors = collect_monitors();
        let layer_shell_ok = gtk4_layer_shell::is_supported();

        // Primary login dialog window — placed ONLY on the active monitor
        let login_win = ApplicationWindow::builder()
            .application(app)
            .title("BDM Login")
            .decorated(false)
            .build();
        login_win.add_css_class("bdm-window");

        let active_mon_conn: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

        if layer_shell_ok {
            login_win.init_layer_shell();
            login_win.set_layer(Layer::Overlay);
            login_win.set_keyboard_mode(KeyboardMode::Exclusive);
            login_win.set_namespace(Some("bdm-greeter"));
            let initial_mon = hyprland_cursor_monitor()
                .and_then(|name| {
                    monitors.iter().find(|m| {
                        m.connector()
                            .map(|c| c.as_str() == name)
                            .unwrap_or(false)
                    })
                })
                .or_else(|| monitors.first());
            if let Some(mon) = initial_mon {
                login_win.set_monitor(Some(mon));
                let conn = mon
                    .connector()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "monitor-0".into());
                *active_mon_conn.borrow_mut() = Some(conn.clone());
                let geo = mon.geometry();
                host_activate
                    .borrow()
                    .emit_monitor_focus(&conn, geo.width(), geo.height());
            }
        }

        // Build sleek centered login card
        let card = GtkBox::new(Orientation::Vertical, 6);
        card.add_css_class("bdm-card");
        card.set_halign(Align::Center);
        card.set_valign(Align::Center);

        if cfg_activate.greeter.show_clock {
            let clock_lbl = Label::new(None);
            clock_lbl.add_css_class("bdm-clock");
            let date_lbl = Label::new(None);
            date_lbl.add_css_class("bdm-date");

            let update_clock = {
                let clock_lbl = clock_lbl.clone();
                let date_lbl = date_lbl.clone();
                move || {
                    let now = Local::now();
                    clock_lbl.set_text(&now.format("%H:%M").to_string());
                    date_lbl.set_text(&now.format("%A, %B %e").to_string());
                    glib::ControlFlow::Continue
                }
            };
            update_clock();
            glib::timeout_add_seconds_local(1, update_clock);

            card.append(&clock_lbl);
            card.append(&date_lbl);
        }

        if cfg_activate.greeter.show_hostname {
            let host_text = if preview_flag {
                format!("{}  •  BDM Preview (Esc to exit)", state.hostname)
            } else {
                state.hostname.clone()
            };
            let host_lbl = Label::new(Some(&host_text));
            host_lbl.add_css_class("bdm-hostname");
            card.append(&host_lbl);
        }

        // User picker
        let user_lbl = Label::new(Some("User"));
        user_lbl.set_halign(Align::Start);
        user_lbl.add_css_class("bdm-label");
        card.append(&user_lbl);

        let user_names: Vec<String> = state.users.iter().map(|u| u.username.clone()).collect();
        let user_refs: Vec<&str> = user_names.iter().map(|s| s.as_str()).collect();
        let user_model = StringList::new(&user_refs);
        let user_dropdown = DropDown::new(Some(user_model), gtk4::Expression::NONE);
        if let Some(last_u) = &state.last_user {
            if let Some(pos) = user_names.iter().position(|u| u == last_u) {
                user_dropdown.set_selected(pos as u32);
            }
        }
        card.append(&user_dropdown);

        // Session picker (Wayland & X11)
        let sess_lbl = Label::new(Some("Session"));
        sess_lbl.set_halign(Align::Start);
        sess_lbl.add_css_class("bdm-label");
        card.append(&sess_lbl);

        let sess_labels: Vec<String> = state
            .sessions
            .iter()
            .map(|s| format!("{} [{}]", s.name, s.kind.label()))
            .collect();
        let sess_ids: Vec<String> = state.sessions.iter().map(|s| s.id.clone()).collect();
        let sess_refs: Vec<&str> = sess_labels.iter().map(|s| s.as_str()).collect();
        let sess_model = StringList::new(&sess_refs);
        let sess_dropdown = DropDown::new(Some(sess_model), gtk4::Expression::NONE);
        if let Some(last_s) = &state.last_session {
            if let Some(pos) = sess_ids.iter().position(|id| id == last_s) {
                sess_dropdown.set_selected(pos as u32);
            }
        }
        card.append(&sess_dropdown);

        // Password entry + CapsLock warning
        let pass_lbl = Label::new(Some("Password"));
        pass_lbl.set_halign(Align::Start);
        pass_lbl.add_css_class("bdm-label");
        card.append(&pass_lbl);

        let pass_entry = PasswordEntry::new();
        pass_entry.set_show_peek_icon(true);
        card.append(&pass_entry);

        let caps_lbl = Label::new(None);
        caps_lbl.add_css_class("bdm-caps");
        caps_lbl.set_halign(Align::Start);
        card.append(&caps_lbl);

        let status_lbl = Label::new(None);
        status_lbl.add_css_class("bdm-status");
        status_lbl.set_wrap(true);
        card.append(&status_lbl);

        let login_btn = Button::with_label("Sign In");
        login_btn.add_css_class("bdm-login");
        card.append(&login_btn);

        // Power controls
        if cfg_activate.greeter.show_power_buttons {
            let pbox = GtkBox::new(Orientation::Horizontal, 8);
            pbox.set_halign(Align::Center);
            pbox.set_margin_top(12);

            for (label, op) in [
                ("Suspend", PowerOp::Suspend),
                ("Reboot", PowerOp::Reboot),
                ("Power Off", PowerOp::PowerOff),
            ] {
                let btn = Button::with_label(label);
                btn.add_css_class("bdm-power");
                let backend_p = Rc::clone(&backend_activate);
                let status_p = status_lbl.clone();
                btn.connect_clicked(move |_| {
                    if let Err(e) = backend_p.power_action(op) {
                        status_p.set_text(&e);
                    }
                });
                pbox.append(&btn);
            }
            card.append(&pbox);
        }

        // Auth submit handler
        let do_login = {
            let user_dropdown = user_dropdown.clone();
            let sess_dropdown = sess_dropdown.clone();
            let pass_entry = pass_entry.clone();
            let status_lbl = status_lbl.clone();
            let user_names = Rc::new(user_names);
            let sess_ids = Rc::new(sess_ids);
            let backend = Rc::clone(&backend_activate);
            let host = Rc::clone(&host_activate);
            let app_ref = app.clone();
            move || {
                let u_idx = user_dropdown.selected() as usize;
                let s_idx = sess_dropdown.selected() as usize;
                let username = user_names.get(u_idx).cloned().unwrap_or_default();
                let session_id = sess_ids.get(s_idx).cloned().unwrap_or_default();
                let password = pass_entry.text().to_string();

                if username.is_empty() || session_id.is_empty() {
                    status_lbl.set_text("Select a user and session.");
                    return;
                }
                match backend.authenticate(&username, &password, &session_id) {
                    Ok(()) => {
                        host.borrow().emit_auth_success(&username);
                        host.borrow().emit_shutdown();
                        app_ref.quit();
                    }
                    Err(err) => {
                        host.borrow().emit_auth_fail(&err);
                        let msg = host.borrow().take_status_override().unwrap_or(err);
                        status_lbl.set_text(&msg);
                        pass_entry.set_text("");
                        pass_entry.grab_focus();
                    }
                }
            }
        };

        let do_login_btn = do_login.clone();
        login_btn.connect_clicked(move |_| do_login_btn());
        let do_login_enter = do_login.clone();
        pass_entry.connect_activate(move |_| do_login_enter());

        // Keyboard controller: Esc exits in preview mode; update CapsLock warning
        let key_ctrl = EventControllerKey::new();
        let app_esc = app.clone();
        let host_esc = Rc::clone(&host_activate);
        let caps_key = caps_lbl.clone();
        key_ctrl.connect_key_pressed(move |_, keyval, _, state| {
            if state.contains(gdk::ModifierType::LOCK_MASK) {
                caps_key.set_text("Caps Lock is ON");
            } else {
                caps_key.set_text("");
            }
            if preview_flag && keyval == gdk::Key::Escape {
                host_esc.borrow().emit_shutdown();
                app_esc.quit();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        login_win.add_controller(key_ctrl);

        login_win.set_child(Some(&card));
        login_win.present();
        pass_entry.grab_focus();

        // Multi-monitor active-screen tracking:
        // Move the login dialog cleanly to whichever monitor the mouse pointer is on,
        // leaving all other monitors completely clear for wscreensavers.
        if layer_shell_ok && cfg_activate.greeter.active_monitor_only {
            let move_login_to_monitor: Rc<dyn Fn(&gdk::Monitor)> = {
                let login_ref = login_win.clone();
                let pass_ref = pass_entry.clone();
                let host_ref = Rc::clone(&host_activate);
                let active_ref = Rc::clone(&active_mon_conn);
                Rc::new(move |mon: &gdk::Monitor| {
                    let conn = mon
                        .connector()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "monitor".into());
                    if active_ref.borrow().as_deref() == Some(conn.as_str()) {
                        return;
                    }
                    *active_ref.borrow_mut() = Some(conn.clone());
                    // libgtk4-layer-shell remaps the layer surface onto the new output cleanly.
                    login_ref.set_monitor(Some(mon));
                    pass_ref.grab_focus();
                    let geo = mon.geometry();
                    host_ref
                        .borrow()
                        .emit_monitor_focus(&conn, geo.width(), geo.height());
                })
            };

            // Track watched connectors so dynamically hotplugged monitors also get watchers.
            let watched: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));
            let attach_watchers: Rc<dyn Fn()> = {
                let app_ref = app.clone();
                let watched_ref = Rc::clone(&watched);
                let move_fn = Rc::clone(&move_login_to_monitor);
                Rc::new(move || {
                    for mon in collect_monitors() {
                        let conn = mon
                            .connector()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "monitor".into());
                        if !watched_ref.borrow_mut().insert(conn) {
                            continue;
                        }
                        let watcher = ApplicationWindow::builder()
                            .application(&app_ref)
                            .decorated(false)
                            .build();
                        watcher.add_css_class("bdm-watcher");
                        watcher.init_layer_shell();
                        watcher.set_layer(Layer::Top);
                        watcher.set_keyboard_mode(KeyboardMode::None);
                        watcher.set_namespace(Some("bdm-watcher"));
                        watcher.set_monitor(Some(&mon));
                        watcher.set_anchor(Edge::Top, true);
                        watcher.set_anchor(Edge::Bottom, true);
                        watcher.set_anchor(Edge::Left, true);
                        watcher.set_anchor(Edge::Right, true);

                        let surface_box = GtkBox::new(Orientation::Vertical, 0);
                        surface_box.set_hexpand(true);
                        surface_box.set_vexpand(true);

                        let motion = EventControllerMotion::new();
                        let move_enter = Rc::clone(&move_fn);
                        let mon_enter = mon.clone();
                        motion.connect_enter(move |_, _, _| {
                            move_enter(&mon_enter);
                        });
                        let move_move = Rc::clone(&move_fn);
                        let mon_move = mon.clone();
                        motion.connect_motion(move |_, _, _| {
                            move_move(&mon_move);
                        });
                        surface_box.add_controller(motion);
                        watcher.set_child(Some(&surface_box));
                        watcher.present();
                    }
                })
            };

            attach_watchers();

            if let Some(display) = gdk::Display::default() {
                let attach_on_change = Rc::clone(&attach_watchers);
                display.monitors().connect_items_changed(move |_, _, _, _| {
                    attach_on_change();
                });
            }

            // On Hyprland, also poll cursor monitor via direct IPC socket so the login card
            // immediately follows the mouse pointer even before crossing a watcher edge.
            if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
                let move_poll = Rc::clone(&move_login_to_monitor);
                let active_poll = Rc::clone(&active_mon_conn);
                glib::timeout_add_local(Duration::from_millis(120), move || {
                    if let Some(conn) = hyprland_cursor_monitor() {
                        if active_poll.borrow().as_deref() != Some(conn.as_str()) {
                            if let Some(mon) = find_monitor_by_connector(&conn) {
                                move_poll(&mon);
                            }
                        }
                    }
                    glib::ControlFlow::Continue
                });
            }
        }
    });

    app.run_with_args::<&str>(&[]);
    plugin_host.borrow().emit_shutdown();
}
