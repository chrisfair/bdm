use mlua::{Lua, LuaSerdeExt, Value as LuaValue};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_LUA_CONFIG_PATH: &str = "/etc/bdm/config.lua";
pub const DEFAULT_TOML_CONFIG_PATH: &str = "/etc/bdm/config.toml";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub compositor: CompositorConfig,
    #[serde(default)]
    pub greeter: GreeterConfig,
    #[serde(default)]
    pub plugins: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonConfig {
    #[serde(default = "default_vt")]
    pub vt: u32,
    #[serde(default = "default_socket_path")]
    pub socket_path: String,
    #[serde(default = "default_state_file")]
    pub state_file: String,
    #[serde(default = "default_pam_service")]
    pub pam_service: String,
    #[serde(default = "default_greeter_user")]
    pub greeter_user: String,
    #[serde(default = "default_restart_delay_ms")]
    pub restart_delay_ms: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            vt: default_vt(),
            socket_path: default_socket_path(),
            state_file: default_state_file(),
            pam_service: default_pam_service(),
            greeter_user: default_greeter_user(),
            restart_delay_ms: default_restart_delay_ms(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositorConfig {
    #[serde(default = "default_compositor_kind")]
    pub kind: String,
    #[serde(default)]
    pub command: Option<Vec<String>>,
}

impl Default for CompositorConfig {
    fn default() -> Self {
        Self {
            kind: default_compositor_kind(),
            command: None,
        }
    }
}

impl CompositorConfig {
    pub fn resolved_command(&self) -> Vec<String> {
        if let Some(cmd) = &self.command {
            if !cmd.is_empty() {
                return cmd.clone();
            }
        }
        match self.kind.to_lowercase().as_str() {
            "cage" => vec![
                "cage".into(),
                "-s".into(),
                "--".into(),
                "/usr/local/bin/bdm-greeter".into(),
            ],
            _ => vec![
                "Hyprland".into(),
                "--config".into(),
                "/etc/bdm/greeter-hyprland.conf".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GreeterConfig {
    #[serde(default = "default_plugin_dirs")]
    pub plugin_dirs: Vec<String>,
    #[serde(default = "default_enabled_plugins")]
    pub enabled_plugins: Vec<String>,
    #[serde(default = "default_true")]
    pub active_monitor_only: bool,
    #[serde(default = "default_true")]
    pub show_clock: bool,
    #[serde(default = "default_true")]
    pub show_hostname: bool,
    #[serde(default = "default_true")]
    pub show_power_buttons: bool,
    #[serde(default = "default_true")]
    pub remember_last_user: bool,
    #[serde(default = "default_true")]
    pub remember_last_session: bool,
    /// Start with the login dialog hidden until a mouse or keyboard event arrives.
    #[serde(default = "default_true")]
    pub start_hidden: bool,
    /// Seconds of inactivity before hiding the login dialog to show unobstructed
    /// screensavers (0 disables auto-hiding; waking brings it back on the cursor's monitor).
    #[serde(default = "default_login_hide_timeout_sec")]
    pub login_hide_timeout_sec: u64,
    /// Seconds of inactivity before blacking out / powering off the display (0 disables).
    #[serde(default = "default_blackout_timeout_sec")]
    pub blackout_timeout_sec: u64,
    /// "dpms" (power off monitors via compositor DPMS, fallback to blank) or "blank" (black screen overlay).
    #[serde(default = "default_blackout_mode")]
    pub blackout_mode: String,
}

impl Default for GreeterConfig {
    fn default() -> Self {
        Self {
            plugin_dirs: default_plugin_dirs(),
            enabled_plugins: default_enabled_plugins(),
            active_monitor_only: true,
            show_clock: true,
            show_hostname: true,
            show_power_buttons: true,
            remember_last_user: true,
            remember_last_session: true,
            start_hidden: true,
            login_hide_timeout_sec: default_login_hide_timeout_sec(),
            blackout_timeout_sec: default_blackout_timeout_sec(),
            blackout_mode: default_blackout_mode(),
        }
    }
}

impl Config {
    /// Returns `/etc/bdm/config.lua` if present, otherwise falls back to
    /// `/etc/bdm/config.toml` for upgrades from earlier versions.
    pub fn default_path() -> PathBuf {
        let lua_path = PathBuf::from(DEFAULT_LUA_CONFIG_PATH);
        if lua_path.exists() {
            return lua_path;
        }
        let toml_path = PathBuf::from(DEFAULT_TOML_CONFIG_PATH);
        if toml_path.exists() {
            return toml_path;
        }
        lua_path
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let resolved = if path.exists() {
            path.to_path_buf()
        } else if path == Path::new(DEFAULT_LUA_CONFIG_PATH)
            && Path::new(DEFAULT_TOML_CONFIG_PATH).exists()
        {
            PathBuf::from(DEFAULT_TOML_CONFIG_PATH)
        } else {
            return Ok(Self::default());
        };

        let raw = fs::read_to_string(&resolved)
            .map_err(|e| format!("failed to read {}: {}", resolved.display(), e))?;

        let is_lua = resolved
            .extension()
            .and_then(|s| s.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("lua"))
            .unwrap_or(false);

        if is_lua {
            Self::from_lua_str(&raw, &resolved.display().to_string())
        } else {
            toml::from_str(&raw)
                .map_err(|e| format!("failed to parse {}: {}", resolved.display(), e))
        }
    }

    pub fn from_lua_str(code: &str, name: &str) -> Result<Self, String> {
        let lua = Lua::new();
        let val: LuaValue = lua
            .load(code)
            .set_name(name)
            .eval()
            .map_err(|e| format!("failed to evaluate {name}: {e}"))?;

        if matches!(val, LuaValue::Nil) {
            return Ok(Self::default());
        }

        lua.from_value::<Config>(val)
            .map_err(|e| format!("failed to decode config table from {name}: {e}"))
    }
}

fn default_vt() -> u32 { 1 }
fn default_socket_path() -> String { "/run/bdm/bdmd.sock".into() }
fn default_state_file() -> String { "/var/lib/bdm/state.json".into() }
fn default_pam_service() -> String { "bdm".into() }
fn default_greeter_user() -> String { "greeter".into() }
fn default_restart_delay_ms() -> u64 { 500 }
fn default_compositor_kind() -> String { "hyprland".into() }
fn default_plugin_dirs() -> Vec<String> {
    vec!["/usr/share/bdm/plugins".into(), "/etc/bdm/plugins".into()]
}
fn default_enabled_plugins() -> Vec<String> { vec!["wscreensavers".into()] }
fn default_true() -> bool { true }
fn default_login_hide_timeout_sec() -> u64 { 15 }
fn default_blackout_timeout_sec() -> u64 { 600 }
fn default_blackout_mode() -> String { "dpms".into() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_and_compositor_presets() {
        let cfg = Config::default();
        assert_eq!(cfg.daemon.vt, 1);
        assert!(cfg.greeter.start_hidden);
        assert_eq!(cfg.greeter.login_hide_timeout_sec, 15);
        assert_eq!(cfg.greeter.blackout_timeout_sec, 600);
        assert_eq!(cfg.greeter.blackout_mode, "dpms");
        assert_eq!(cfg.compositor.resolved_command()[0], "Hyprland");

        let cage = CompositorConfig {
            kind: "cage".into(),
            command: None,
        };
        assert_eq!(cage.resolved_command()[0], "cage");

        let custom = CompositorConfig {
            kind: "hyprland".into(),
            command: Some(vec!["sway".into(), "-c".into(), "/tmp/sway".into()]),
        };
        assert_eq!(custom.resolved_command(), vec!["sway", "-c", "/tmp/sway"]);
    }

    #[test]
    fn parse_lua_config_with_savers_and_blackout() {
        let raw = r#"
return {
    daemon = {
        vt = 2,
    },
    greeter = {
        enabled_plugins = { "wscreensavers" },
        blackout_timeout_sec = 900,
        blackout_mode = "blank",
    },
    plugins = {
        wscreensavers = {
            safe_for_work = true,
            mode = "wallpaper",
            savers = { "glmatrix", "flurry", "pipes3d" },
            per_monitor = {
                ["HDMI-A-1"] = "glmatrix",
                ["DP-2"] = "pipes3d",
            },
            cycle_interval_sec = 180,
        },
    },
}
"#;
        let cfg = Config::from_lua_str(raw, "test.lua").unwrap();
        assert_eq!(cfg.daemon.vt, 2);
        assert_eq!(cfg.greeter.blackout_timeout_sec, 900);
        assert_eq!(cfg.greeter.blackout_mode, "blank");
        let ws = &cfg.plugins["wscreensavers"];
        assert_eq!(ws["savers"][0].as_str(), Some("glmatrix"));
        assert_eq!(ws["savers"][2].as_str(), Some("pipes3d"));
        assert_eq!(ws["per_monitor"]["DP-2"].as_str(), Some("pipes3d"));
        assert_eq!(ws["cycle_interval_sec"].as_u64(), Some(180));
    }

    #[test]
    fn parse_toml_with_plugin_section() {
        let raw = r#"
[daemon]
vt = 2
[greeter]
enabled_plugins = ["wscreensavers", "clock"]
blackout_timeout_sec = 300
[plugins.wscreensavers]
mode = "wallpaper"
saver_id = "starfield"
"#;
        let cfg: Config = toml::from_str(raw).unwrap();
        assert_eq!(cfg.daemon.vt, 2);
        assert_eq!(cfg.greeter.enabled_plugins.len(), 2);
        assert_eq!(cfg.greeter.blackout_timeout_sec, 300);
        assert_eq!(
            cfg.plugins["wscreensavers"]["saver_id"].as_str(),
            Some("starfield")
        );
    }

    #[test]
    fn load_lua_toml_missing_and_invalid_configs() {
        let dir = std::env::temp_dir().join("bdm_cfg_load_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Missing file returns default
        let missing = dir.join("nope.lua");
        let def = Config::load(&missing).unwrap();
        assert_eq!(def.daemon.vt, 1);

        // Lua file returning nil returns default
        let nil_lua = dir.join("nil.lua");
        fs::write(&nil_lua, "-- empty config\nreturn nil\n").unwrap();
        assert_eq!(Config::load(&nil_lua).unwrap().daemon.vt, 1);

        // Valid Lua file
        let ok_lua = dir.join("ok.lua");
        fs::write(
            &ok_lua,
            "return { daemon = { vt = 3 }, greeter = { blackout_timeout_sec = 120 } }",
        )
        .unwrap();
        let loaded_lua = Config::load(&ok_lua).unwrap();
        assert_eq!(loaded_lua.daemon.vt, 3);
        assert_eq!(loaded_lua.greeter.blackout_timeout_sec, 120);

        // Valid TOML file
        let ok_toml = dir.join("ok.toml");
        fs::write(&ok_toml, "[daemon]\nvt = 4\n").unwrap();
        assert_eq!(Config::load(&ok_toml).unwrap().daemon.vt, 4);

        // Invalid Lua syntax
        let bad_lua = dir.join("bad.lua");
        fs::write(&bad_lua, "return { daemon = ").unwrap();
        assert!(Config::load(&bad_lua).is_err());

        // Invalid Lua schema type
        let bad_type = dir.join("bad_type.lua");
        fs::write(&bad_type, "return { daemon = { vt = 'not-a-number' } }").unwrap();
        assert!(Config::load(&bad_type).is_err());

        // Invalid TOML syntax
        let bad_toml = dir.join("bad.toml");
        fs::write(&bad_toml, "[daemon\nvt = ???").unwrap();
        assert!(Config::load(&bad_toml).is_err());

        // default_path returns a path ending in config.lua or config.toml
        let dp = Config::default_path();
        assert!(dp.ends_with("config.lua") || dp.ends_with("config.toml"));

        // Verify shipped config/config.lua parses cleanly
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/config.lua");
        let shipped_cfg = Config::load(&shipped).unwrap();
        assert!(shipped_cfg.greeter.start_hidden);
        assert_eq!(shipped_cfg.greeter.login_hide_timeout_sec, 15);
        assert_eq!(shipped_cfg.greeter.blackout_timeout_sec, 600);
        assert_eq!(shipped_cfg.plugins["wscreensavers"]["savers"][0], "bughouse3d");
        assert_eq!(shipped_cfg.plugins["wscreensavers"]["savers"][1], "surface3d");
        assert_eq!(
            shipped_cfg.plugins["wscreensavers"]["savers"][2],
            "hyperdimension"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
