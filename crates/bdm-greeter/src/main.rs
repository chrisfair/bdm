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
    EventControllerKey, EventControllerMotion, GestureClick, Label, Orientation, PasswordEntry,
    StringList,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use plugins::PluginHost;
use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

const DEFAULT_CSS: &str = include_str!("style.css");

#[derive(Debug, PartialEq, Eq)]
struct CliArgs {
    config_path: PathBuf,
    plugin_dir_override: Option<String>,
    preview: bool,
}

fn parse_args() -> CliArgs {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I: IntoIterator<Item = String>>(iter: I) -> CliArgs {
    let mut config_path = Config::default_path();
    let mut plugin_dir_override = None;
    let mut preview = false;

    let mut it = iter.into_iter();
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdleWake {
    show_login: bool,
    wake_display: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdleAction {
    hide_login: bool,
    blackout_display: bool,
}

struct IdleTracker {
    last_activity: Instant,
    login_hidden: bool,
    blacked_out: bool,
}

impl IdleTracker {
    #[cfg(test)]
    fn new(now: Instant) -> Self {
        Self::with_start_hidden(now, false)
    }

    fn with_start_hidden(now: Instant, start_hidden: bool) -> Self {
        Self {
            last_activity: now,
            login_hidden: start_hidden,
            blacked_out: false,
        }
    }

    /// Record user activity; reports whether the login dialog or display needs to wake.
    fn note_activity(&mut self, now: Instant) -> IdleWake {
        self.last_activity = now;
        let wake = IdleWake {
            show_login: self.login_hidden,
            wake_display: self.blacked_out,
        };
        self.login_hidden = false;
        self.blacked_out = false;
        wake
    }

    /// Evaluates idle timeouts; returns which stage(s) newly triggered.
    fn check_idle(&mut self, now: Instant, login_hide_secs: u64, blackout_secs: u64) -> IdleAction {
        let elapsed = now.saturating_duration_since(self.last_activity);
        let mut action = IdleAction {
            hide_login: false,
            blackout_display: false,
        };
        if login_hide_secs > 0 && !self.login_hidden && elapsed >= Duration::from_secs(login_hide_secs) {
            self.login_hidden = true;
            action.hide_login = true;
        }
        if blackout_secs > 0 && !self.blacked_out && elapsed >= Duration::from_secs(blackout_secs) {
            self.blacked_out = true;
            action.blackout_display = true;
        }
        action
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

fn hyprland_socket_path() -> Option<String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok()?;
    Some(format!("{runtime}/hypr/{sig}/.socket.sock"))
}

fn hyprland_ipc_query_at_timeout(sock_path: &str, cmd: &str, timeout: Duration) -> Option<String> {
    let mut s = UnixStream::connect(sock_path).ok()?;
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(timeout));
    s.write_all(cmd.as_bytes()).ok()?;
    let mut buf = String::new();
    s.read_to_string(&mut buf).ok()?;
    Some(buf)
}

fn hyprland_ipc_query_at(sock_path: &str, cmd: &str) -> Option<String> {
    hyprland_ipc_query_at_timeout(sock_path, cmd, Duration::from_millis(50))
}

fn hyprland_ipc_query(cmd: &str) -> Option<String> {
    let sock_path = hyprland_socket_path()?;
    hyprland_ipc_query_at(&sock_path, cmd)
}

fn hyprland_set_dpms_at(sock_path: &str, on: bool) -> bool {
    // Hyprland 0.57+ Lua IPC expects `dispatch hl.dsp.dpms("on"|"off")`, while older
    // Hyprland releases accept `dispatch dpms on|off`. Use a 2s timeout because DRM
    // DPMS power-off across multiple monitors can take several hundred milliseconds.
    let (lua_cmd, legacy_cmd) = if on {
        ("dispatch hl.dsp.dpms(\"on\")", "dispatch dpms on")
    } else {
        ("dispatch hl.dsp.dpms(\"off\")", "dispatch dpms off")
    };
    let timeout = Duration::from_millis(2000);
    if hyprland_ipc_query_at_timeout(sock_path, lua_cmd, timeout)
        .map(|resp| resp.trim().eq_ignore_ascii_case("ok"))
        .unwrap_or(false)
    {
        return true;
    }
    hyprland_ipc_query_at_timeout(sock_path, legacy_cmd, timeout)
        .map(|resp| resp.trim().eq_ignore_ascii_case("ok"))
        .unwrap_or(false)
}

fn hyprland_set_dpms(on: bool) -> bool {
    let Some(sock_path) = hyprland_socket_path() else {
        return false;
    };
    hyprland_set_dpms_at(&sock_path, on)
}

fn parse_cursor_state_json(cursor_json: &str, mons_json: &str) -> Option<(i64, i64, String)> {
    let cursor_val: serde_json::Value = serde_json::from_str(cursor_json).ok()?;
    let cx = cursor_val.get("x")?.as_f64()?;
    let cy = cursor_val.get("y")?.as_f64()?;

    let mons_val: serde_json::Value = serde_json::from_str(mons_json).ok()?;
    let mons = mons_val.as_array()?;

    let mut focused_fallback: Option<String> = None;
    for m in mons {
        let name = m.get("name")?.as_str()?;
        if m.get("focused").and_then(|v| v.as_bool()).unwrap_or(false) {
            focused_fallback = Some(name.to_string());
        }
        let mx = m.get("x")?.as_f64()?;
        let my = m.get("y")?.as_f64()?;
        let scale = m
            .get("scale")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0)
            .max(0.1);
        let mut mw = m.get("width")?.as_f64()? / scale;
        let mut mh = m.get("height")?.as_f64()? / scale;
        let transform = m.get("transform").and_then(|v| v.as_i64()).unwrap_or(0);
        if matches!(transform, 1 | 3 | 5 | 7) {
            std::mem::swap(&mut mw, &mut mh);
        }
        if cx >= mx && cx < mx + mw && cy >= my && cy < my + mh {
            return Some((cx.round() as i64, cy.round() as i64, name.to_string()));
        }
    }

    focused_fallback.map(|m| (cx.round() as i64, cy.round() as i64, m))
}

/// Query Hyprland's local IPC socket directly (no subprocess) to find the
/// cursor coordinates and which monitor currently contains the mouse pointer.
fn hyprland_cursor_state() -> Option<(i64, i64, String)> {
    let cursor_json = hyprland_ipc_query("j/cursorpos")?;
    let mons_json = hyprland_ipc_query("j/monitors")?;
    parse_cursor_state_json(&cursor_json, &mons_json)
}

fn hyprland_cursor_monitor() -> Option<String> {
    hyprland_cursor_state().map(|(_, _, mon)| mon)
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

struct LoginCardWidgets {
    card: GtkBox,
    #[allow(dead_code)]
    user_dropdown: DropDown,
    #[allow(dead_code)]
    sess_dropdown: DropDown,
    pass_entry: PasswordEntry,
    caps_lbl: Label,
    #[allow(dead_code)]
    status_lbl: Label,
    #[allow(dead_code)]
    login_btn: Button,
    #[allow(dead_code)]
    power_buttons: Vec<Button>,
}

fn build_login_card(
    cfg: &Config,
    state: &client::GreeterState,
    preview_flag: bool,
    backend: Rc<Backend>,
    host: Rc<RefCell<PluginHost>>,
    on_auth_done: Rc<dyn Fn()>,
) -> LoginCardWidgets {
    let card = GtkBox::new(Orientation::Vertical, 6);
    card.add_css_class("bdm-card");
    card.set_halign(Align::Center);
    card.set_valign(Align::Center);

    if cfg.greeter.show_clock {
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

    if cfg.greeter.show_hostname {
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

    let mut power_buttons = Vec::new();
    if cfg.greeter.show_power_buttons {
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
            let backend_p = Rc::clone(&backend);
            let status_p = status_lbl.clone();
            btn.connect_clicked(move |_| {
                if let Err(e) = backend_p.power_action(op) {
                    status_p.set_text(&e);
                }
            });
            pbox.append(&btn);
            power_buttons.push(btn);
        }
        card.append(&pbox);
    }

    let do_login = {
        let user_dropdown = user_dropdown.clone();
        let sess_dropdown = sess_dropdown.clone();
        let pass_entry = pass_entry.clone();
        let status_lbl = status_lbl.clone();
        let user_names = Rc::new(user_names);
        let sess_ids = Rc::new(sess_ids);
        let backend = Rc::clone(&backend);
        let host = Rc::clone(&host);
        let done = Rc::clone(&on_auth_done);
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
                    done();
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

    LoginCardWidgets {
        card,
        user_dropdown,
        sess_dropdown,
        pass_entry,
        caps_lbl,
        status_lbl,
        login_btn,
        power_buttons,
    }
}

fn handle_greeter_key(
    keyval: gdk::Key,
    state: gdk::ModifierType,
    preview_flag: bool,
    caps_lbl: &Label,
    note_activity: &dyn Fn(),
    on_escape: &dyn Fn(),
) -> glib::Propagation {
    note_activity();
    if state.contains(gdk::ModifierType::LOCK_MASK) {
        caps_lbl.set_text("Caps Lock is ON");
    } else {
        caps_lbl.set_text("");
    }
    if preview_flag && keyval == gdk::Key::Escape {
        on_escape();
        return glib::Propagation::Stop;
    }
    glib::Propagation::Proceed
}

fn create_blackout_curtain(
    app: &Application,
    mon: &gdk::Monitor,
    layer_shell_ok: bool,
    act_wake: Rc<dyn Fn()>,
) -> ApplicationWindow {
    let curtain = ApplicationWindow::builder()
        .application(app)
        .decorated(false)
        .build();
    curtain.add_css_class("bdm-blackout");
    if layer_shell_ok {
        curtain.init_layer_shell();
        curtain.set_layer(Layer::Overlay);
        curtain.set_keyboard_mode(KeyboardMode::Exclusive);
        curtain.set_namespace(Some("bdm-blackout"));
        curtain.set_monitor(Some(mon));
        curtain.set_anchor(Edge::Top, true);
        curtain.set_anchor(Edge::Bottom, true);
        curtain.set_anchor(Edge::Left, true);
        curtain.set_anchor(Edge::Right, true);
    }

    let bx = GtkBox::new(Orientation::Vertical, 0);
    bx.set_hexpand(true);
    bx.set_vexpand(true);

    let wake_m = EventControllerMotion::new();
    let w1 = Rc::clone(&act_wake);
    wake_m.connect_motion(move |_, _, _| w1());
    bx.add_controller(wake_m);

    let wake_k = EventControllerKey::new();
    let w2 = Rc::clone(&act_wake);
    wake_k.connect_key_pressed(move |_, _, _, _| {
        w2();
        glib::Propagation::Stop
    });
    curtain.add_controller(wake_k);

    curtain.set_child(Some(&bx));
    curtain.present();
    curtain
}

fn create_monitor_watcher(
    app: &Application,
    mon: &gdk::Monitor,
    preview_flag: bool,
    move_fn: Rc<dyn Fn(&gdk::Monitor)>,
    act_fn: Rc<dyn Fn(Option<&gdk::Monitor>)>,
    on_escape: Rc<dyn Fn()>,
) -> ApplicationWindow {
    let watcher = ApplicationWindow::builder()
        .application(app)
        .decorated(false)
        .build();
    watcher.add_css_class("bdm-watcher");
    watcher.init_layer_shell();
    watcher.set_layer(Layer::Top);
    watcher.set_keyboard_mode(KeyboardMode::None);
    watcher.set_namespace(Some("bdm-watcher"));
    watcher.set_monitor(Some(mon));
    watcher.set_anchor(Edge::Top, true);
    watcher.set_anchor(Edge::Bottom, true);
    watcher.set_anchor(Edge::Left, true);
    watcher.set_anchor(Edge::Right, true);

    let surface_box = GtkBox::new(Orientation::Vertical, 0);
    surface_box.set_hexpand(true);
    surface_box.set_vexpand(true);

    let motion = EventControllerMotion::new();
    let move_enter = Rc::clone(&move_fn);
    let act_enter = Rc::clone(&act_fn);
    let mon_enter = mon.clone();
    let created_at = Instant::now();
    motion.connect_enter(move |_, _, _| {
        // Wayland fires a synthetic enter event when a fullscreen watcher surface
        // first maps under a stationary pointer; ignore that initial map event so
        // start_hidden stays invisible until the user actually moves the mouse.
        if created_at.elapsed() < Duration::from_millis(500) {
            return;
        }
        act_enter(Some(&mon_enter));
        move_enter(&mon_enter);
    });
    let move_move = Rc::clone(&move_fn);
    let act_move = Rc::clone(&act_fn);
    let mon_move = mon.clone();
    motion.connect_motion(move |_, _, _| {
        act_move(Some(&mon_move));
        move_move(&mon_move);
    });
    surface_box.add_controller(motion);

    let click = GestureClick::new();
    let move_click = Rc::clone(&move_fn);
    let act_click = Rc::clone(&act_fn);
    let mon_click = mon.clone();
    click.connect_pressed(move |_, _, _, _| {
        act_click(Some(&mon_click));
        move_click(&mon_click);
    });
    surface_box.add_controller(click);

    let wake_key = EventControllerKey::new();
    let act_key = Rc::clone(&act_fn);
    let esc_cb = Rc::clone(&on_escape);
    wake_key.connect_key_pressed(move |_, keyval, _, _| {
        if preview_flag && keyval == gdk::Key::Escape {
            esc_cb();
            return glib::Propagation::Stop;
        }
        act_key(None);
        glib::Propagation::Stop
    });
    watcher.add_controller(wake_key);

    watcher.set_child(Some(&surface_box));
    watcher.present();
    watcher
}

fn apply_monitor_move<F>(
    mon: &gdk::Monitor,
    layer_shell_ok: bool,
    active_mon_conn: &RefCell<Option<String>>,
    login_win: &ApplicationWindow,
    pass_entry: &PasswordEntry,
    host: &RefCell<PluginHost>,
    set_monitor: F,
) where
    F: FnOnce(&gdk::Monitor),
{
    if !layer_shell_ok {
        return;
    }
    let conn = mon
        .connector()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "monitor".into());
    if active_mon_conn.borrow().as_deref() == Some(conn.as_str()) {
        return;
    }
    *active_mon_conn.borrow_mut() = Some(conn.clone());
    set_monitor(mon);
    if login_win.is_visible() {
        pass_entry.grab_focus();
    }
    let geo = mon.geometry();
    host.borrow()
        .emit_monitor_focus(&conn, geo.width(), geo.height());
}

#[allow(clippy::too_many_arguments)]
fn apply_user_activity<FD, FR, FM>(
    now: Instant,
    target_mon: Option<&gdk::Monitor>,
    layer_shell_ok: bool,
    tracker: &RefCell<IdleTracker>,
    blackout_windows: &RefCell<Vec<ApplicationWindow>>,
    watcher_windows: &RefCell<Vec<ApplicationWindow>>,
    login_win: &ApplicationWindow,
    pass_entry: &PasswordEntry,
    set_dpms: FD,
    resolve_cursor_mon: FR,
    move_to_mon: FM,
) where
    FD: FnOnce(bool) -> bool,
    FR: FnOnce() -> Option<gdk::Monitor>,
    FM: FnOnce(&gdk::Monitor),
{
    let wake = tracker.borrow_mut().note_activity(now);
    if wake.wake_display {
        let _ = set_dpms(true);
        for w in blackout_windows.borrow_mut().drain(..) {
            w.close();
        }
        eprintln!("bdm-greeter: display woke on user activity");
    }
    if wake.show_login {
        if layer_shell_ok {
            for w in watcher_windows.borrow().iter() {
                w.set_keyboard_mode(KeyboardMode::None);
            }
        }
        let resolved_mon = target_mon.cloned().or_else(resolve_cursor_mon);
        if let Some(mon) = resolved_mon.as_ref() {
            move_to_mon(mon);
        }
        login_win.set_visible(true);
        login_win.present();
        pass_entry.grab_focus();
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_idle_tick<FD, FM, FC>(
    now: Instant,
    login_hide_secs: u64,
    blackout_secs: u64,
    mode: &str,
    layer_shell_ok: bool,
    tracker: &RefCell<IdleTracker>,
    blackout_windows: &RefCell<Vec<ApplicationWindow>>,
    watcher_windows: &RefCell<Vec<ApplicationWindow>>,
    login_win: &ApplicationWindow,
    set_dpms: FD,
    get_monitors: FM,
    make_curtain: FC,
) where
    FD: FnOnce(bool) -> bool,
    FM: FnOnce() -> Vec<gdk::Monitor>,
    FC: Fn(&gdk::Monitor) -> ApplicationWindow,
{
    let action = tracker
        .borrow_mut()
        .check_idle(now, login_hide_secs, blackout_secs);
    if action.hide_login {
        login_win.set_visible(false);
        if layer_shell_ok {
            if let Some(first_watcher) = watcher_windows.borrow().first() {
                first_watcher.set_keyboard_mode(KeyboardMode::Exclusive);
            }
        }
    }
    if action.blackout_display {
        eprintln!(
            "bdm-greeter: idle timeout ({blackout_secs}s) reached, blacking out display (mode={mode})"
        );
        let used_dpms = mode != "blank" && set_dpms(false);
        if !used_dpms && layer_shell_ok {
            let mut curtains = blackout_windows.borrow_mut();
            for mon in get_monitors() {
                curtains.push(make_curtain(&mon));
            }
        }
    }
}

fn apply_cursor_poll<FF, FA, FM>(
    cursor_state: Option<(i64, i64, String)>,
    active_only: bool,
    last_pos: &RefCell<Option<(i64, i64)>>,
    active_mon_conn: &RefCell<Option<String>>,
    find_mon: FF,
    on_activity: FA,
    on_move_mon: FM,
) where
    FF: FnOnce(&str) -> Option<gdk::Monitor>,
    FA: FnOnce(Option<&gdk::Monitor>),
    FM: FnOnce(&gdk::Monitor),
{
    if let Some((cx, cy, conn)) = cursor_state {
        let moved = match *last_pos.borrow() {
            Some((px, py)) => px != cx || py != cy,
            None => false,
        };
        *last_pos.borrow_mut() = Some((cx, cy));
        let cursor_mon = find_mon(&conn);
        if moved {
            on_activity(cursor_mon.as_ref());
        }
        if active_only && active_mon_conn.borrow().as_deref() != Some(conn.as_str()) {
            if let Some(mon) = cursor_mon.as_ref() {
                on_move_mon(mon);
            }
        }
    }
}

fn build_greeter_app(
    cfg: Rc<Config>,
    backend: Rc<Backend>,
    plugin_host: Rc<RefCell<PluginHost>>,
    preview_flag: bool,
) -> Application {
    let app = Application::builder()
        .application_id("org.bdm.greeter")
        .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let host_activate = Rc::clone(&plugin_host);
    let cfg_activate = Rc::clone(&cfg);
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

        let app_done = app.clone();
        let widgets = build_login_card(
            &cfg_activate,
            &state,
            preview_flag,
            Rc::clone(&backend_activate),
            Rc::clone(&host_activate),
            Rc::new(move || app_done.quit()),
        );
        let card = widgets.card;
        let pass_entry = widgets.pass_entry;
        let caps_lbl = widgets.caps_lbl;

        // Idle auto-hide & DPMS blackout management
        let start_hidden = layer_shell_ok && cfg_activate.greeter.start_hidden;
        let idle_tracker = Rc::new(RefCell::new(IdleTracker::with_start_hidden(
            Instant::now(),
            start_hidden,
        )));
        let blackout_windows: Rc<RefCell<Vec<ApplicationWindow>>> = Rc::new(RefCell::new(Vec::new()));
        let watcher_windows: Rc<RefCell<Vec<ApplicationWindow>>> = Rc::new(RefCell::new(Vec::new()));

        let move_login_to_monitor: Rc<dyn Fn(&gdk::Monitor)> = {
            let login_ref = login_win.clone();
            let pass_ref = pass_entry.clone();
            let host_ref = Rc::clone(&host_activate);
            let active_ref = Rc::clone(&active_mon_conn);
            Rc::new(move |mon: &gdk::Monitor| {
                // libgtk4-layer-shell remaps the layer surface onto the new output cleanly.
                apply_monitor_move(
                    mon,
                    layer_shell_ok,
                    &active_ref,
                    &login_ref,
                    &pass_ref,
                    &host_ref,
                    |m| login_ref.set_monitor(Some(m)),
                );
            })
        };

        let note_activity: Rc<dyn Fn(Option<&gdk::Monitor>)> = {
            let tracker_ref = Rc::clone(&idle_tracker);
            let wins_ref = Rc::clone(&blackout_windows);
            let watchers_ref = Rc::clone(&watcher_windows);
            let login_ref = login_win.clone();
            let pass_ref = pass_entry.clone();
            let move_ref = Rc::clone(&move_login_to_monitor);
            Rc::new(move |target_mon: Option<&gdk::Monitor>| {
                apply_user_activity(
                    Instant::now(),
                    target_mon,
                    layer_shell_ok,
                    &tracker_ref,
                    &wins_ref,
                    &watchers_ref,
                    &login_ref,
                    &pass_ref,
                    hyprland_set_dpms,
                    || hyprland_cursor_monitor().and_then(|c| find_monitor_by_connector(&c)),
                    |mon| move_ref(mon),
                );
            })
        };

        // Track mouse motion and clicks over the login card itself as activity
        {
            let login_motion = EventControllerMotion::new();
            let act_enter = Rc::clone(&note_activity);
            login_motion.connect_enter(move |_, _, _| act_enter(None));
            let act_move = Rc::clone(&note_activity);
            login_motion.connect_motion(move |_, _, _| act_move(None));
            login_win.add_controller(login_motion);

            let login_click = GestureClick::new();
            let act_click = Rc::clone(&note_activity);
            login_click.connect_pressed(move |_, _, _, _| act_click(None));
            login_win.add_controller(login_click);
        }

        let on_preview_escape: Rc<dyn Fn()> = {
            let app_esc = app.clone();
            let host_esc = Rc::clone(&host_activate);
            Rc::new(move || {
                host_esc.borrow().emit_shutdown();
                app_esc.quit();
            })
        };

        // Keyboard controller: Esc exits in preview mode; update CapsLock warning & activity
        let key_ctrl = EventControllerKey::new();
        let caps_key = caps_lbl.clone();
        let act_key = Rc::clone(&note_activity);
        let esc_key = Rc::clone(&on_preview_escape);
        key_ctrl.connect_key_pressed(move |_, keyval, _, state| {
            handle_greeter_key(
                keyval,
                state,
                preview_flag,
                &caps_key,
                &|| act_key(None),
                &*esc_key,
            )
        });
        login_win.add_controller(key_ctrl);

        login_win.set_child(Some(&card));
        if start_hidden {
            login_win.set_visible(false);
        } else {
            login_win.present();
            pass_entry.grab_focus();
        }

        // Idle timer:
        //   1) Hides the login card after `login_hide_timeout_sec` (default 15s) so
        //      screensavers run unobstructed; touching mouse or keys brings it back
        //      on whichever monitor the pointer is on.
        //   2) Powers off / blacks out monitors after `blackout_timeout_sec` (disabled in --preview).
        let login_hide_secs = cfg_activate.greeter.login_hide_timeout_sec;
        let blackout_secs = if preview_flag {
            0
        } else {
            cfg_activate.greeter.blackout_timeout_sec
        };
        if login_hide_secs > 0 || blackout_secs > 0 {
            let mode = cfg_activate.greeter.blackout_mode.to_lowercase();
            let tracker_ref = Rc::clone(&idle_tracker);
            let wins_ref = Rc::clone(&blackout_windows);
            let watchers_ref = Rc::clone(&watcher_windows);
            let login_ref = login_win.clone();
            let app_ref = app.clone();
            let act_wake = Rc::clone(&note_activity);
            glib::timeout_add_seconds_local(1, move || {
                apply_idle_tick(
                    Instant::now(),
                    login_hide_secs,
                    blackout_secs,
                    &mode,
                    layer_shell_ok,
                    &tracker_ref,
                    &wins_ref,
                    &watchers_ref,
                    &login_ref,
                    hyprland_set_dpms,
                    collect_monitors,
                    |mon| {
                        let wake_curtain = Rc::clone(&act_wake);
                        create_blackout_curtain(
                            &app_ref,
                            mon,
                            layer_shell_ok,
                            Rc::new(move || wake_curtain(None)),
                        )
                    },
                );
                glib::ControlFlow::Continue
            });
        }

        // Multi-monitor active-screen & pointer wake tracking:
        // Place transparent pointer watchers on every monitor so moving the mouse
        // wakes a hidden login card and moves it to whichever monitor the pointer is on.
        if layer_shell_ok
            && (cfg_activate.greeter.active_monitor_only || login_hide_secs > 0 || start_hidden)
        {
            let watched: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(HashSet::new()));
            let attach_watchers: Rc<dyn Fn()> = {
                let app_ref = app.clone();
                let watched_ref = Rc::clone(&watched);
                let watchers_store = Rc::clone(&watcher_windows);
                let tracker_ref = Rc::clone(&idle_tracker);
                let move_fn = Rc::clone(&move_login_to_monitor);
                let act_fn = Rc::clone(&note_activity);
                let esc_fn = Rc::clone(&on_preview_escape);
                Rc::new(move || {
                    for mon in collect_monitors() {
                        let conn = mon
                            .connector()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "monitor".into());
                        if !watched_ref.borrow_mut().insert(conn) {
                            continue;
                        }
                        let w = create_monitor_watcher(
                            &app_ref,
                            &mon,
                            preview_flag,
                            Rc::clone(&move_fn),
                            Rc::clone(&act_fn),
                            Rc::clone(&esc_fn),
                        );
                        let mut store = watchers_store.borrow_mut();
                        if store.is_empty() && tracker_ref.borrow().login_hidden {
                            w.set_keyboard_mode(KeyboardMode::Exclusive);
                        }
                        store.push(w);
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

            if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
                let move_poll = Rc::clone(&move_login_to_monitor);
                let active_poll = Rc::clone(&active_mon_conn);
                let act_poll = Rc::clone(&note_activity);
                let active_only = cfg_activate.greeter.active_monitor_only;
                let last_pos: Rc<RefCell<Option<(i64, i64)>>> = Rc::new(RefCell::new(None));
                glib::timeout_add_local(Duration::from_millis(120), move || {
                    apply_cursor_poll(
                        hyprland_cursor_state(),
                        active_only,
                        &last_pos,
                        &active_poll,
                        find_monitor_by_connector,
                        |mon| act_poll(mon),
                        |mon| move_poll(mon),
                    );
                    glib::ControlFlow::Continue
                });
            }
        }
    });

    app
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
        PluginHost::new(&cfg, cli.preview).expect("failed to initialize Lua plugin host"),
    ));

    let app = build_greeter_app(Rc::new(cfg), backend, Rc::clone(&plugin_host), cli.preview);
    app.run_with_args::<&str>(&[]);
    plugin_host.borrow().emit_shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_core::sessions::{SessionEntry, SessionKind};
    use bdm_core::users::UserEntry;
    use std::cell::Cell;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn parses_cli_flags_and_defaults() {
        let cli = parse_args_from(vec![
            "--preview".into(),
            "--config".into(),
            "/tmp/custom.lua".into(),
            "--plugin-dir".into(),
            "/tmp/plugins".into(),
            "--ignored".into(),
        ]);
        assert!(cli.preview);
        assert_eq!(cli.config_path, PathBuf::from("/tmp/custom.lua"));
        assert_eq!(cli.plugin_dir_override.as_deref(), Some("/tmp/plugins"));

        let def = parse_args_from(Vec::<String>::new());
        assert!(!def.preview);
        assert!(def.plugin_dir_override.is_none());
    }

    #[test]
    fn idle_tracker_transitions_into_and_out_of_blackout() {
        let t0 = Instant::now();
        let mut tr = IdleTracker::new(t0);

        // Disabled timeouts never fire
        assert_eq!(
            tr.check_idle(t0 + Duration::from_secs(9999), 0, 0),
            IdleAction {
                hide_login: false,
                blackout_display: false,
            }
        );
        // Before 5s does not hide login card
        assert_eq!(
            tr.check_idle(t0 + Duration::from_secs(4), 5, 600),
            IdleAction {
                hide_login: false,
                blackout_display: false,
            }
        );
        // At 5s hides login card only
        assert_eq!(
            tr.check_idle(t0 + Duration::from_secs(5), 5, 600),
            IdleAction {
                hide_login: true,
                blackout_display: false,
            }
        );
        // Subsequent check at 10s does not re-hide
        assert_eq!(
            tr.check_idle(t0 + Duration::from_secs(10), 5, 600),
            IdleAction {
                hide_login: false,
                blackout_display: false,
            }
        );
        // Touching mouse/keys wakes login card (display was still on)
        assert_eq!(
            tr.note_activity(t0 + Duration::from_secs(11)),
            IdleWake {
                show_login: true,
                wake_display: false,
            }
        );
        // Second activity while awake is a no-op
        assert_eq!(
            tr.note_activity(t0 + Duration::from_secs(12)),
            IdleWake {
                show_login: false,
                wake_display: false,
            }
        );
        // Long idle triggers both login hide and DPMS blackout
        assert_eq!(
            tr.check_idle(t0 + Duration::from_secs(620), 5, 600),
            IdleAction {
                hide_login: true,
                blackout_display: true,
            }
        );
        // Activity wakes both display and login card
        assert_eq!(
            tr.note_activity(t0 + Duration::from_secs(625)),
            IdleWake {
                show_login: true,
                wake_display: true,
            }
        );

        // Start-hidden mode begins invisible, wakes on first input, then hides again after 15s
        let mut hidden = IdleTracker::with_start_hidden(t0, true);
        assert_eq!(
            hidden.check_idle(t0 + Duration::from_secs(20), 15, 600),
            IdleAction {
                hide_login: false,
                blackout_display: false,
            }
        );
        assert_eq!(
            hidden.note_activity(t0 + Duration::from_secs(21)),
            IdleWake {
                show_login: true,
                wake_display: false,
            }
        );
        assert_eq!(
            hidden.check_idle(t0 + Duration::from_secs(35), 15, 600),
            IdleAction {
                hide_login: false,
                blackout_display: false,
            }
        );
        assert_eq!(
            hidden.check_idle(t0 + Duration::from_secs(36), 15, 600),
            IdleAction {
                hide_login: true,
                blackout_display: false,
            }
        );
    }

    #[test]
    fn parses_hyprland_cursor_monitor_with_scale_rotation_and_fallback() {
        let mons = r#"[
            {"name":"HDMI-A-1","x":0,"y":0,"width":2560,"height":1440,"scale":1.0,"transform":0,"focused":false},
            {"name":"DP-3","x":2560,"y":0,"width":2560,"height":1440,"scale":1.0,"transform":0,"focused":true},
            {"name":"DP-2","x":5120,"y":0,"width":3840,"height":2160,"scale":1.5,"transform":1,"focused":false}
        ]"#;

        // Left monitor
        assert_eq!(
            parse_cursor_state_json(r#"{"x":100,"y":200}"#, mons),
            Some((100, 200, "HDMI-A-1".into()))
        );
        // Center monitor
        assert_eq!(
            parse_cursor_state_json(r#"{"x":3000,"y":700}"#, mons),
            Some((3000, 700, "DP-3".into()))
        );
        // Right portrait-rotated scaled monitor: logical 1440x2560 at x=5120
        assert_eq!(
            parse_cursor_state_json(r#"{"x":5500,"y":2000}"#, mons),
            Some((5500, 2000, "DP-2".into()))
        );
        // Out of bounds falls back to focused monitor (DP-3)
        assert_eq!(
            parse_cursor_state_json(r#"{"x":99999,"y":99999}"#, mons),
            Some((99999, 99999, "DP-3".into()))
        );
        // Invalid JSON
        assert!(parse_cursor_state_json("not json", mons).is_none());
        assert!(parse_cursor_state_json(r#"{"x":0,"y":0}"#, "not json").is_none());
    }

    #[test]
    fn hyprland_ipc_socket_query_and_dpms_dispatch() {
        let sock_path = std::env::temp_dir().join(format!("bdm_hypr_ipc_test_{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = thread::spawn(move || {
            // 1) Lua-syntax DPMS off succeeds on first attempt
            // 2) Lua-syntax DPMS on returns error -> falls back to legacy `dispatch dpms on`
            // 3) Legacy `dispatch dpms on` succeeds
            // 4) j/cursorpos query
            for _ in 0..4 {
                let (mut conn, _) = listener.accept().unwrap();
                let mut buf = [0u8; 128];
                let n = conn.read(&mut buf).unwrap();
                let cmd = std::str::from_utf8(&buf[..n]).unwrap();
                let reply = match cmd {
                    "dispatch hl.dsp.dpms(\"off\")" | "dispatch dpms on" => "ok",
                    "j/cursorpos" => r#"{"x":10,"y":20}"#,
                    _ => "err",
                };
                conn.write_all(reply.as_bytes()).unwrap();
            }
        });

        let sp = sock_path.to_string_lossy().into_owned();
        assert!(hyprland_set_dpms_at(&sp, false));
        assert!(hyprland_set_dpms_at(&sp, true));
        assert_eq!(hyprland_ipc_query_at(&sp, "j/cursorpos").as_deref(), Some(r#"{"x":10,"y":20}"#));
        srv.join().unwrap();

        let _ = std::fs::remove_file(&sock_path);
        assert!(!hyprland_set_dpms_at(&sp, true));
    }

    #[test]
    fn builds_gtk4_login_card_and_exercises_auth_and_power_controls() {
        // Gracefully skip GTK4 widget assertions in pure headless environments
        if gtk4::init().is_err() {
            return;
        }

        apply_css(&["window { opacity: 0.99; }".into()]);
        let _ = collect_monitors();
        let _ = find_monitor_by_connector("NONEXISTENT-OUTPUT-99");

        let mut cfg = Config::default();
        cfg.greeter.enabled_plugins.clear();

        let state = client::GreeterState {
            hostname: "dadsdesktop".into(),
            users: vec![
                UserEntry {
                    username: "alice".into(),
                    display_name: "Alice".into(),
                    uid: 1001,
                    gid: 1001,
                    home: "/home/alice".into(),
                    shell: "/bin/bash".into(),
                },
                UserEntry {
                    username: "christopher".into(),
                    display_name: "Christopher".into(),
                    uid: 1000,
                    gid: 1000,
                    home: "/home/christopher".into(),
                    shell: "/usr/bin/zsh".into(),
                },
            ],
            sessions: vec![
                SessionEntry {
                    id: "wayland:hyprland".into(),
                    name: "Hyprland".into(),
                    exec: "start-hyprland".into(),
                    desktop_names: Some("Hyprland".into()),
                    kind: SessionKind::Wayland,
                },
                SessionEntry {
                    id: "wayland:hyprland-uwsm".into(),
                    name: "Hyprland (uwsm-managed)".into(),
                    exec: "uwsm start -e -D Hyprland hyprland.desktop".into(),
                    desktop_names: Some("Hyprland".into()),
                    kind: SessionKind::Wayland,
                },
            ],
            last_user: Some("christopher".into()),
            last_session: Some("wayland:hyprland-uwsm".into()),
        };

        let host = Rc::new(RefCell::new(PluginHost::new(&cfg, true).unwrap()));
        let done_flag = Rc::new(Cell::new(false));
        let done_cb = {
            let f = Rc::clone(&done_flag);
            Rc::new(move || f.set(true))
        };

        let w = build_login_card(
            &cfg,
            &state,
            true,
            Rc::new(Backend::Preview),
            Rc::clone(&host),
            done_cb,
        );

        // Last user & last session pre-selected
        assert_eq!(w.user_dropdown.selected(), 1);
        assert_eq!(w.sess_dropdown.selected(), 1);
        assert_eq!(w.power_buttons.len(), 3);

        // Clicking power button in preview mode sets status message
        w.power_buttons[0].emit_clicked();
        assert!(w.status_lbl.text().contains("Preview mode"));

        // Submitting empty password fails in preview mode
        w.pass_entry.set_text("");
        w.login_btn.emit_clicked();
        assert!(!done_flag.get());
        assert!(!w.status_lbl.text().is_empty());

        // Submitting non-empty password succeeds in preview mode
        w.pass_entry.set_text("preview-pass");
        w.login_btn.emit_clicked();
        assert!(done_flag.get());

        // Empty user/session lists show validation message
        let empty_state = client::GreeterState {
            hostname: "empty".into(),
            users: Vec::new(),
            sessions: Vec::new(),
            last_user: None,
            last_session: None,
        };
        let done_empty = Rc::new(Cell::new(false));
        let done_empty_cb = {
            let f = Rc::clone(&done_empty);
            Rc::new(move || f.set(true))
        };
        let w2 = build_login_card(
            &cfg,
            &empty_state,
            false,
            Rc::new(Backend::Preview),
            Rc::clone(&host),
            done_empty_cb,
        );
        w2.login_btn.emit_clicked();
        assert!(!done_empty.get());
        assert_eq!(w2.status_lbl.text(), "Select a user and session.");

        // Test CapsLock + Esc key handler logic
        let activity_hits = Cell::new(0);
        let escaped = Cell::new(false);
        assert_eq!(
            handle_greeter_key(
                gdk::Key::a,
                gdk::ModifierType::LOCK_MASK,
                true,
                &w.caps_lbl,
                &|| activity_hits.set(activity_hits.get() + 1),
                &|| escaped.set(true),
            ),
            glib::Propagation::Proceed
        );
        assert_eq!(w.caps_lbl.text(), "Caps Lock is ON");
        assert!(!escaped.get());

        assert_eq!(
            handle_greeter_key(
                gdk::Key::Escape,
                gdk::ModifierType::empty(),
                false,
                &w.caps_lbl,
                &|| activity_hits.set(activity_hits.get() + 1),
                &|| escaped.set(true),
            ),
            glib::Propagation::Proceed
        );
        assert_eq!(w.caps_lbl.text(), "");
        assert!(!escaped.get());

        assert_eq!(
            handle_greeter_key(
                gdk::Key::Escape,
                gdk::ModifierType::empty(),
                true,
                &w.caps_lbl,
                &|| activity_hits.set(activity_hits.get() + 1),
                &|| escaped.set(true),
            ),
            glib::Propagation::Stop
        );
        assert!(escaped.get());
        assert_eq!(activity_hits.get(), 3);

        // Smoke-test full GTK4 greeter activation + curtain creation + immediate clean quit
        let app = build_greeter_app(
            Rc::new(cfg.clone()),
            Rc::new(Backend::Preview),
            Rc::clone(&host),
            true,
        );
        let app_q = app.clone();
        let host_idle = Rc::clone(&host);
        app.connect_activate(move |a| {
            let monitors = collect_monitors();
            if let Some(mon) = monitors.first() {
                let c = create_blackout_curtain(a, mon, false, Rc::new(|| {}));
                c.close();
                if gtk4_layer_shell::is_supported() {
                    let c_ls = create_blackout_curtain(a, mon, true, Rc::new(|| {}));
                    c_ls.close();
                }

                // Test monitor move helper (layer_shell disabled, first move, duplicate no-op)
                let login_win = ApplicationWindow::builder().application(a).build();
                login_win.set_visible(true);
                let pass = PasswordEntry::new();
                let active_conn: RefCell<Option<String>> = RefCell::new(None);
                let moved_count = Cell::new(0);

                apply_monitor_move(mon, false, &active_conn, &login_win, &pass, &host_idle, |_| {
                    moved_count.set(moved_count.get() + 1);
                });
                assert_eq!(moved_count.get(), 0);

                apply_monitor_move(mon, true, &active_conn, &login_win, &pass, &host_idle, |_| {
                    moved_count.set(moved_count.get() + 1);
                });
                assert_eq!(moved_count.get(), 1);

                // Moving to the same monitor again is a no-op
                apply_monitor_move(mon, true, &active_conn, &login_win, &pass, &host_idle, |_| {
                    moved_count.set(moved_count.get() + 1);
                });
                assert_eq!(moved_count.get(), 1);

                // Test 5s auto-hide -> 600s blackout curtain -> activity wake lifecycle
                let t0 = Instant::now();
                let tracker = RefCell::new(IdleTracker::new(t0));
                let blackout_wins: RefCell<Vec<ApplicationWindow>> = RefCell::new(Vec::new());
                let watchers: RefCell<Vec<ApplicationWindow>> = RefCell::new(Vec::new());

                // At 5s: login hides, no blackout yet
                apply_idle_tick(
                    t0 + Duration::from_secs(5),
                    5,
                    600,
                    "dpms",
                    false,
                    &tracker,
                    &blackout_wins,
                    &watchers,
                    &login_win,
                    |_| false,
                    || monitors.clone(),
                    |m| create_blackout_curtain(a, m, false, Rc::new(|| {})),
                );
                assert!(!login_win.is_visible());
                assert!(blackout_wins.borrow().is_empty());

                // At 600s in blank mode with layer_shell_ok=true: creates blackout curtains
                apply_idle_tick(
                    t0 + Duration::from_secs(600),
                    5,
                    600,
                    "blank",
                    true,
                    &tracker,
                    &blackout_wins,
                    &watchers,
                    &login_win,
                    |_| false,
                    || vec![mon.clone()],
                    |m| create_blackout_curtain(a, m, false, Rc::new(|| {})),
                );
                assert_eq!(blackout_wins.borrow().len(), 1);

                // Activity wakes both blackout curtain and hidden login card onto target monitor
                let dpms_on_called = Cell::new(false);
                let woke_to_mon = Cell::new(false);
                apply_user_activity(
                    t0 + Duration::from_secs(605),
                    None,
                    false,
                    &tracker,
                    &blackout_wins,
                    &watchers,
                    &login_win,
                    &pass,
                    |on| {
                        dpms_on_called.set(on);
                        true
                    },
                    || Some(mon.clone()),
                    |_| woke_to_mon.set(true),
                );
                assert!(dpms_on_called.get());
                assert!(woke_to_mon.get());
                assert!(blackout_wins.borrow().is_empty());
                assert!(login_win.is_visible());

                // Test cursor poll tracking (initial sample -> moved -> monitor switch)
                let last_pos: RefCell<Option<(i64, i64)>> = RefCell::new(None);
                let active_poll: RefCell<Option<String>> = RefCell::new(Some("OLD-MON".into()));
                let poll_act = Cell::new(0);
                let poll_move = Cell::new(0);
                let conn_name = mon
                    .connector()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "MON-1".into());

                // First sample sets baseline without activity, switches monitor
                apply_cursor_poll(
                    Some((100, 200, conn_name.clone())),
                    true,
                    &last_pos,
                    &active_poll,
                    |_| Some(mon.clone()),
                    |_| poll_act.set(poll_act.get() + 1),
                    |_| poll_move.set(poll_move.get() + 1),
                );
                assert_eq!(poll_act.get(), 0);
                assert_eq!(poll_move.get(), 1);
                *active_poll.borrow_mut() = Some(conn_name.clone());

                // Second sample with moved pointer fires activity, skips redundant monitor move
                apply_cursor_poll(
                    Some((150, 220, conn_name)),
                    true,
                    &last_pos,
                    &active_poll,
                    |_| Some(mon.clone()),
                    |_| poll_act.set(poll_act.get() + 1),
                    |_| poll_move.set(poll_move.get() + 1),
                );
                assert_eq!(poll_act.get(), 1);
                assert_eq!(poll_move.get(), 1);

                login_win.close();
            }
            let a_close = app_q.clone();
            glib::timeout_add_local_once(Duration::from_millis(160), move || {
                a_close.quit();
            });
        });
        app.run_with_args::<&str>(&[]);

        // Exercise non-preview Daemon fallback + live 1-second login auto-hide tick on GTK main loop
        let mut idle_cfg = cfg.clone();
        idle_cfg.greeter.login_hide_timeout_sec = 1;
        idle_cfg.greeter.blackout_timeout_sec = 0;
        let app2 = build_greeter_app(
            Rc::new(idle_cfg),
            Rc::new(Backend::Daemon {
                socket_path: "/tmp/bdm-nonexistent-test.sock".into(),
            }),
            Rc::clone(&host),
            false,
        );
        let app2_q = app2.clone();
        app2.connect_activate(move |_| {
            let a_close = app2_q.clone();
            glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                a_close.quit();
            });
        });
        app2.run_with_args::<&str>(&[]);
    }
}
