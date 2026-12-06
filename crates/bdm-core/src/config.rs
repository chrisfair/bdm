use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub compositor: CompositorConfig,
    #[serde(default)]
    pub greeter: GreeterConfig,
    #[serde(default)]
    pub plugins: HashMap<String, toml::Table>,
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
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {}", path.display(), e))?;
        toml::from_str(&raw).map_err(|e| format!("failed to parse {}: {}", path.display(), e))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_and_compositor_presets() {
        let cfg = Config::default();
        assert_eq!(cfg.daemon.vt, 1);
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
    fn parse_toml_with_plugin_section() {
        let raw = r#"
[daemon]
vt = 2
[greeter]
enabled_plugins = ["wscreensavers", "clock"]
[plugins.wscreensavers]
mode = "wallpaper"
saver_id = "starfield"
"#;
        let cfg: Config = toml::from_str(raw).unwrap();
        assert_eq!(cfg.daemon.vt, 2);
        assert_eq!(cfg.greeter.enabled_plugins.len(), 2);
        assert_eq!(
            cfg.plugins["wscreensavers"]["saver_id"].as_str(),
            Some("starfield")
        );
    }
}
