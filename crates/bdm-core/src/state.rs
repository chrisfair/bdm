use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct PersistentState {
    pub last_user: Option<String>,
    pub last_session: Option<String>,
}

impl PersistentState {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, data)?;
        fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_reload_state_atomically() {
        let dir = std::env::temp_dir().join("bdm_state_test");
        let path = dir.join("state.json");
        let st = PersistentState {
            last_user: Some("christopher".into()),
            last_session: Some("wayland:hyprland".into()),
        };
        st.save(&path).unwrap();
        let loaded = PersistentState::load(&path);
        assert_eq!(st, loaded);

        // Missing or corrupt files gracefully fall back to defaults
        assert_eq!(PersistentState::load(&dir.join("missing.json")), PersistentState::default());
        fs::write(&path, "not valid json").unwrap();
        assert_eq!(PersistentState::load(&path), PersistentState::default());

        let _ = fs::remove_dir_all(&dir);
    }
}
