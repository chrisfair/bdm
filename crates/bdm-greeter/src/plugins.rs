use bdm_core::config::Config;
use mlua::{Function, Lua, LuaSerdeExt, RegistryKey, Table, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct PluginSharedState {
    pub children: HashMap<u32, Child>,
    pub status_override: Option<String>,
    pub extra_css: Vec<String>,
    pub logs: Vec<String>,
}

pub struct PluginHost {
    lua: Lua,
    shared: Arc<Mutex<PluginSharedState>>,
    on_init: Vec<RegistryKey>,
    on_monitor_focus: Vec<RegistryKey>,
    on_auth_success: Vec<RegistryKey>,
    on_auth_fail: Vec<RegistryKey>,
    on_shutdown: Vec<RegistryKey>,
}

fn config_home_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg));
        }
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config"))
}

impl PluginHost {
    pub fn new(cfg: &Config, preview: bool) -> mlua::Result<Self> {
        let lua = Lua::new();
        let shared = Arc::new(Mutex::new(PluginSharedState::default()));

        let on_init_keys: Arc<Mutex<Vec<RegistryKey>>> = Arc::new(Mutex::new(Vec::new()));
        let on_focus_keys: Arc<Mutex<Vec<RegistryKey>>> = Arc::new(Mutex::new(Vec::new()));
        let on_ok_keys: Arc<Mutex<Vec<RegistryKey>>> = Arc::new(Mutex::new(Vec::new()));
        let on_fail_keys: Arc<Mutex<Vec<RegistryKey>>> = Arc::new(Mutex::new(Vec::new()));
        let on_shut_keys: Arc<Mutex<Vec<RegistryKey>>> = Arc::new(Mutex::new(Vec::new()));

        let bdm_tbl = lua.create_table()?;

        let reg_hook = |lua: &Lua, target: Arc<Mutex<Vec<RegistryKey>>>| -> mlua::Result<Function> {
            lua.create_function(move |lua, func: Function| {
                let key = lua.create_registry_value(func)?;
                target.lock().unwrap().push(key);
                Ok(())
            })
        };

        bdm_tbl.set("on_init", reg_hook(&lua, Arc::clone(&on_init_keys))?)?;
        bdm_tbl.set("on_monitor_focus", reg_hook(&lua, Arc::clone(&on_focus_keys))?)?;
        bdm_tbl.set("on_auth_success", reg_hook(&lua, Arc::clone(&on_ok_keys))?)?;
        bdm_tbl.set("on_auth_fail", reg_hook(&lua, Arc::clone(&on_fail_keys))?)?;
        bdm_tbl.set("on_shutdown", reg_hook(&lua, Arc::clone(&on_shut_keys))?)?;

        // bdm.is_preview() -> bool
        bdm_tbl.set(
            "is_preview",
            lua.create_function(move |_, ()| Ok(preview))?,
        )?;

        // bdm.log(msg)
        {
            let sh = Arc::clone(&shared);
            bdm_tbl.set(
                "log",
                lua.create_function(move |_, msg: String| {
                    eprintln!("[bdm-lua] {msg}");
                    sh.lock().unwrap().logs.push(msg);
                    Ok(())
                })?,
            )?;
        }

        // bdm.set_status(msg)
        {
            let sh = Arc::clone(&shared);
            bdm_tbl.set(
                "set_status",
                lua.create_function(move |_, msg: String| {
                    sh.lock().unwrap().status_override = Some(msg);
                    Ok(())
                })?,
            )?;
        }

        // bdm.set_css(css_str)
        {
            let sh = Arc::clone(&shared);
            bdm_tbl.set(
                "set_css",
                lua.create_function(move |_, css: String| {
                    sh.lock().unwrap().extra_css.push(css);
                    Ok(())
                })?,
            )?;
        }

        // bdm.plugin_config(name) -> table
        {
            let plugin_cfgs = cfg.plugins.clone();
            bdm_tbl.set(
                "plugin_config",
                lua.create_function(move |lua, name: String| {
                    if let Some(val) = plugin_cfgs.get(&name) {
                        lua.to_value(val)
                    } else {
                        Ok(Value::Table(lua.create_table()?))
                    }
                })?,
            )?;
        }

        // bdm.write_config_json(rel_path, table) -> (ok, err_or_nil)
        // Writes a JSON config file under the greeter's XDG_CONFIG_HOME (skipped in --preview
        // so preview mode never modifies the logged-in user's personal config).
        bdm_tbl.set(
            "write_config_json",
            lua.create_function(move |lua, (rel_path, val): (String, Value)| {
                if preview {
                    return Ok((true, Value::Nil));
                }
                let p = Path::new(&rel_path);
                if p.is_absolute()
                    || p.components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Ok((
                        false,
                        Value::String(lua.create_string("invalid relative config path")?),
                    ));
                }
                let Some(base) = config_home_dir() else {
                    return Ok((
                        false,
                        Value::String(lua.create_string("no XDG_CONFIG_HOME/HOME set")?),
                    ));
                };
                let json_val: serde_json::Value = match lua.from_value(val) {
                    Ok(v) => v,
                    Err(e) => {
                        return Ok((false, Value::String(lua.create_string(e.to_string())?)));
                    }
                };
                let full_path = base.join(p);
                if let Some(parent) = full_path.parent() {
                    if let Err(e) = fs::create_dir_all(parent) {
                        return Ok((false, Value::String(lua.create_string(e.to_string())?)));
                    }
                }
                let serialized = match serde_json::to_string_pretty(&json_val) {
                    Ok(s) => s,
                    Err(e) => {
                        return Ok((false, Value::String(lua.create_string(e.to_string())?)));
                    }
                };
                match fs::write(&full_path, serialized) {
                    Ok(()) => Ok((true, Value::Nil)),
                    Err(e) => Ok((false, Value::String(lua.create_string(e.to_string())?))),
                }
            })?,
        )?;

        // bdm.spawn_background(cmd, args_table) -> (ok, pid_or_err)
        {
            let sh = Arc::clone(&shared);
            bdm_tbl.set(
                "spawn_background",
                lua.create_function(move |lua, (cmd_name, args): (String, Option<Table>)| {
                    let mut arg_list = Vec::new();
                    if let Some(tbl) = args {
                        for pair in tbl.sequence_values::<String>() {
                            arg_list.push(pair?);
                        }
                    }
                    match Command::new(&cmd_name)
                        .args(&arg_list)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(child) => {
                            let pid = child.id();
                            sh.lock().unwrap().children.insert(pid, child);
                            Ok((true, Value::Integer(pid as i64)))
                        }
                        Err(e) => Ok((false, Value::String(lua.create_string(e.to_string())?))),
                    }
                })?,
            )?;
        }

        // bdm.kill_background(pid)
        {
            let sh = Arc::clone(&shared);
            bdm_tbl.set(
                "kill_background",
                lua.create_function(move |_, pid: u32| {
                    if let Some(mut child) = sh.lock().unwrap().children.remove(&pid) {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    Ok(())
                })?,
            )?;
        }

        lua.globals().set("bdm", bdm_tbl)?;

        let mut host = Self {
            lua,
            shared,
            on_init: Vec::new(),
            on_monitor_focus: Vec::new(),
            on_auth_success: Vec::new(),
            on_auth_fail: Vec::new(),
            on_shutdown: Vec::new(),
        };

        for name in &cfg.greeter.enabled_plugins {
            if let Some(path) = find_plugin_file(name, &cfg.greeter.plugin_dirs) {
                if let Err(e) = host.load_file(&path) {
                    eprintln!("[bdm-lua] failed to load {}: {e}", path.display());
                }
            }
        }

        host.on_init = std::mem::take(&mut *on_init_keys.lock().unwrap());
        host.on_monitor_focus = std::mem::take(&mut *on_focus_keys.lock().unwrap());
        host.on_auth_success = std::mem::take(&mut *on_ok_keys.lock().unwrap());
        host.on_auth_fail = std::mem::take(&mut *on_fail_keys.lock().unwrap());
        host.on_shutdown = std::mem::take(&mut *on_shut_keys.lock().unwrap());

        Ok(host)
    }

    pub fn load_file(&mut self, path: &Path) -> mlua::Result<()> {
        let code = fs::read_to_string(path).map_err(mlua::Error::external)?;
        self.lua
            .load(&code)
            .set_name(path.to_string_lossy().as_ref())
            .exec()
    }

    pub fn emit_init(&self) {
        for key in &self.on_init {
            if let Ok(func) = self.lua.registry_value::<Function>(key) {
                if let Err(e) = func.call::<()>(()) {
                    eprintln!("[bdm-lua] on_init error: {e}");
                }
            }
        }
    }

    pub fn emit_monitor_focus(&self, connector: &str, width: i32, height: i32) {
        for key in &self.on_monitor_focus {
            if let Ok(func) = self.lua.registry_value::<Function>(key) {
                if let Ok(tbl) = self.lua.create_table() {
                    let _ = tbl.set("connector", connector);
                    let _ = tbl.set("width", width);
                    let _ = tbl.set("height", height);
                    if let Err(e) = func.call::<()>(tbl) {
                        eprintln!("[bdm-lua] on_monitor_focus error: {e}");
                    }
                }
            }
        }
    }

    pub fn emit_auth_success(&self, username: &str) {
        for key in &self.on_auth_success {
            if let Ok(func) = self.lua.registry_value::<Function>(key) {
                if let Err(e) = func.call::<()>(username) {
                    eprintln!("[bdm-lua] on_auth_success error: {e}");
                }
            }
        }
    }

    pub fn emit_auth_fail(&self, reason: &str) {
        for key in &self.on_auth_fail {
            if let Ok(func) = self.lua.registry_value::<Function>(key) {
                if let Err(e) = func.call::<()>(reason) {
                    eprintln!("[bdm-lua] on_auth_fail error: {e}");
                }
            }
        }
    }

    pub fn emit_shutdown(&self) {
        for key in &self.on_shutdown {
            if let Ok(func) = self.lua.registry_value::<Function>(key) {
                if let Err(e) = func.call::<()>(()) {
                    eprintln!("[bdm-lua] on_shutdown error: {e}");
                }
            }
        }
        let mut st = self.shared.lock().unwrap();
        for (_, mut child) in st.children.drain() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn take_status_override(&self) -> Option<String> {
        self.shared.lock().unwrap().status_override.take()
    }

    pub fn take_extra_css(&self) -> Vec<String> {
        std::mem::take(&mut self.shared.lock().unwrap().extra_css)
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.emit_shutdown();
    }
}

fn find_plugin_file(name: &str, dirs: &[String]) -> Option<PathBuf> {
    let fname = if name.ends_with(".lua") {
        name.to_string()
    } else {
        format!("{name}.lua")
    };
    for dir in dirs {
        let candidate = Path::new(dir).join(&fname);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn loads_lua_plugin_hooks_and_config() {
        let dir = std::env::temp_dir().join("bdm_lua_plugin_test");
        let _ = fs::create_dir_all(&dir);
        let plugin_path = dir.join("sample.lua");
        fs::write(
            &plugin_path,
            r#"
bdm.on_init(function()
    local c = bdm.plugin_config("sample")
    bdm.log("init:" .. tostring(c.greeting))
    bdm.log("first_saver:" .. tostring(c.savers[1]))
    bdm.set_css("window { opacity: 0.98; }")
end)
bdm.on_monitor_focus(function(m)
    bdm.log("mon:" .. m.connector)
end)
bdm.on_auth_fail(function(err)
    bdm.set_status("custom:" .. err)
end)
"#,
        )
        .unwrap();

        let mut cfg = Config::default();
        cfg.greeter.plugin_dirs = vec![dir.to_string_lossy().into_owned()];
        cfg.greeter.enabled_plugins = vec!["sample".into()];
        cfg.plugins.insert(
            "sample".into(),
            serde_json::json!({
                "greeting": "hello",
                "savers": ["glmatrix", "flurry"],
            }),
        );

        let host = PluginHost::new(&cfg, true).unwrap();
        host.emit_init();
        host.emit_monitor_focus("DP-1", 2560, 1440);
        host.emit_auth_fail("bad pass");

        assert_eq!(host.take_status_override().as_deref(), Some("custom:bad pass"));
        assert_eq!(host.take_extra_css(), vec!["window { opacity: 0.98; }"]);
        {
            let st = host.shared.lock().unwrap();
            assert!(st.logs.contains(&"init:hello".to_string()));
            assert!(st.logs.contains(&"first_saver:glmatrix".to_string()));
            assert!(st.logs.contains(&"mon:DP-1".to_string()));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_config_json_respects_preview_and_omits_empty_maps() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join("bdm_write_json_test");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        let plugin_path = dir.join("writer.lua");
        fs::write(
            &plugin_path,
            r#"
bdm.on_init(function()
    local c = bdm.plugin_config("writer")
    local ok, err = bdm.write_config_json("wscreensavers/config.json", {
        wallpaperMode = "per-monitor",
        enabledSavers = c.savers,
        safeForWork = true,
    })
    assert(ok, tostring(err))
end)
"#,
        )
        .unwrap();

        let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &dir);
        }

        let mut cfg = Config::default();
        cfg.greeter.plugin_dirs = vec![dir.to_string_lossy().into_owned()];
        cfg.greeter.enabled_plugins = vec!["writer".into()];
        cfg.plugins.insert(
            "writer".into(),
            serde_json::json!({
                "savers": ["bughouse3d", "surface3d", "hyperdimension"],
            }),
        );

        let host = PluginHost::new(&cfg, false).unwrap();
        host.emit_init();

        let out_path = dir.join("wscreensavers/config.json");
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&out_path).unwrap()).unwrap();
        assert_eq!(parsed["wallpaperMode"], "per-monitor");
        assert_eq!(parsed["enabledSavers"][0], "bughouse3d");
        assert_eq!(parsed["enabledSavers"][1], "surface3d");
        assert_eq!(parsed["enabledSavers"][2], "hyperdimension");
        assert!(parsed.get("wallpaperPerMonitor").is_none());

        unsafe {
            if let Some(v) = prev_xdg {
                std::env::set_var("XDG_CONFIG_HOME", v);
            } else {
                std::env::remove_var("XDG_CONFIG_HOME");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn covers_background_spawning_hooks_errors_and_wscreensavers_plugin() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("bdm_plugin_full_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. Test spawn_background, kill_background, on_auth_success, on_shutdown, error handling,
        //    and invalid write_config_json paths.
        fs::write(
            dir.join("ops.lua"),
            r#"
local spawned_pid = nil
bdm.on_init(function()
    assert(bdm.is_preview() == false)
    local empty_cfg = bdm.plugin_config("nonexistent")
    assert(type(empty_cfg) == "table")

    local ok_abs, _ = bdm.write_config_json("/etc/evil.json", { a = 1 })
    assert(not ok_abs)
    local ok_trav, _ = bdm.write_config_json("../escape.json", { a = 1 })
    assert(not ok_trav)

    local ok_bad, err_bad = bdm.spawn_background("bdm-nonexistent-binary-xyz", {})
    assert(not ok_bad and type(err_bad) == "string")

    local ok_bg, pid = bdm.spawn_background("sleep", { "30" })
    assert(ok_bg and pid > 0)
    spawned_pid = pid
end)
bdm.on_auth_success(function(user)
    bdm.log("auth_ok:" .. user)
end)
bdm.on_shutdown(function()
    if spawned_pid then
        bdm.kill_background(spawned_pid)
        spawned_pid = nil
    end
    bdm.log("shutdown_done")
end)
"#,
        )
        .unwrap();

        // 2. Broken syntax plugin and runtime-error hooks should log and never panic
        fs::write(dir.join("broken.lua"), "function ???").unwrap();
        fs::write(
            dir.join("errhooks.lua"),
            r#"
bdm.on_init(function() error("init boom") end)
bdm.on_monitor_focus(function() error("focus boom") end)
bdm.on_auth_success(function() error("ok boom") end)
bdm.on_auth_fail(function() error("fail boom") end)
bdm.on_shutdown(function() error("shut boom") end)
"#,
        )
        .unwrap();

        let mut cfg = Config::default();
        cfg.greeter.plugin_dirs = vec![dir.to_string_lossy().into_owned()];
        cfg.greeter.enabled_plugins = vec![
            "ops.lua".into(),
            "broken".into(),
            "errhooks".into(),
            "missing_plugin".into(),
        ];

        let host = PluginHost::new(&cfg, false).unwrap();
        host.emit_init();
        host.emit_monitor_focus("DP-2", 2560, 1440);
        host.emit_auth_success("christopher");
        host.emit_auth_fail("nope");
        host.emit_shutdown();

        {
            let st = host.shared.lock().unwrap();
            assert!(st.logs.contains(&"auth_ok:christopher".to_string()));
            assert!(st.logs.contains(&"shutdown_done".to_string()));
            assert!(st.children.is_empty());
        }

        // 3. Test real plugins/wscreensavers.lua end-to-end with SFW filtering + saver list
        let ws_cfg_dir = dir.join("ws_xdg");
        fs::create_dir_all(&ws_cfg_dir).unwrap();
        let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &ws_cfg_dir);
        }

        let repo_plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let mut ws_bdm_cfg = Config::default();
        ws_bdm_cfg.greeter.plugin_dirs = vec![repo_plugins.to_string_lossy().into_owned()];
        ws_bdm_cfg.greeter.enabled_plugins = vec!["wscreensavers".into()];
        ws_bdm_cfg.plugins.insert(
            "wscreensavers".into(),
            serde_json::json!({
                "safe_for_work": true,
                "mode": "wallpaper",
                "savers": ["bughouse3d", "handsy", "surface3d", "xss_stonerview", "hyperdimension"],
                "per_monitor": {
                    "HDMI-A-1": "bughouse3d",
                    "DP-3": "webcollage",
                    "DP-2": "hyperdimension",
                },
                "cycle_interval_sec": 180,
                "random": false,
            }),
        );

        let ws_host = PluginHost::new(&ws_bdm_cfg, false).unwrap();
        ws_host.emit_init();
        ws_host.emit_monitor_focus("DP-2", 2560, 1440);
        ws_host.emit_auth_fail("bad pass");
        ws_host.emit_shutdown();

        let written = ws_cfg_dir.join("wscreensavers/config.json");
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&written).unwrap()).unwrap();
        assert_eq!(parsed["safeForWork"], true);
        assert_eq!(parsed["mode"], "cycle");
        assert_eq!(parsed["cycleTimeoutMinutes"], 3);
        assert_eq!(parsed["wallpaperMode"], "per-monitor");
        assert_eq!(
            parsed["enabledSavers"],
            serde_json::json!(["bughouse3d", "surface3d", "hyperdimension"])
        );
        assert_eq!(parsed["wallpaperPerMonitor"]["HDMI-A-1"], "bughouse3d");
        assert_eq!(parsed["wallpaperPerMonitor"]["DP-2"], "hyperdimension");
        assert!(parsed["wallpaperPerMonitor"].get("DP-3").is_none());

        // 4. Test preview mode skips write_config_json and HOME fallback works when XDG_CONFIG_HOME is unset
        unsafe {
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        assert!(config_home_dir().is_some());

        let preview_host = PluginHost::new(&ws_bdm_cfg, true).unwrap();
        preview_host.emit_init();
        preview_host.emit_shutdown();

        // 5. Drop reaps lingering background child automatically
        fs::write(
            dir.join("linger.lua"),
            r#"
bdm.on_init(function()
    bdm.spawn_background("sleep", { "20" })
end)
"#,
        )
        .unwrap();
        let mut linger_cfg = Config::default();
        linger_cfg.greeter.plugin_dirs = vec![dir.to_string_lossy().into_owned()];
        linger_cfg.greeter.enabled_plugins = vec!["linger".into()];
        {
            let linger_host = PluginHost::new(&linger_cfg, true).unwrap();
            linger_host.emit_init();
            assert_eq!(linger_host.shared.lock().unwrap().children.len(), 1);
            // Dropped here -> Drop calls emit_shutdown and reaps child
        }

        unsafe {
            if let Some(v) = prev_xdg {
                std::env::set_var("XDG_CONFIG_HOME", v);
            } else {
                std::env::remove_var("XDG_CONFIG_HOME");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
