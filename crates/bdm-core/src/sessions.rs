use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Wayland,
    X11,
}

impl SessionKind {
    pub fn label(self) -> &'static str {
        match self {
            SessionKind::Wayland => "Wayland",
            SessionKind::X11 => "X11",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionEntry {
    pub id: String,
    pub name: String,
    pub exec: String,
    pub desktop_names: Option<String>,
    pub kind: SessionKind,
}

pub fn discover_sessions() -> Vec<SessionEntry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let dirs = [
        (Path::new("/usr/share/wayland-sessions"), SessionKind::Wayland),
        (Path::new("/usr/local/share/wayland-sessions"), SessionKind::Wayland),
        (Path::new("/usr/share/xsessions"), SessionKind::X11),
        (Path::new("/usr/local/share/xsessions"), SessionKind::X11),
    ];

    for (dir, kind) in dirs {
        for entry in discover_sessions_in_dir(dir, kind) {
            if seen.insert(entry.id.clone()) {
                out.push(entry);
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

pub fn discover_sessions_in_dir(dir: &Path, kind: SessionKind) -> Vec<SessionEntry> {
    let mut entries = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return entries;
    };
    for item in rd.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session");
        if let Some(session) = parse_desktop_entry(stem, &raw, kind) {
            entries.push(session);
        }
    }
    entries
}

pub fn parse_desktop_entry(stem: &str, content: &str, kind: SessionKind) -> Option<SessionEntry> {
    let mut in_desktop_entry = false;
    let mut name: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut desktop_names: Option<String> = None;
    let mut hidden = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "Name" if name.is_none() => name = Some(v.trim().to_string()),
                "Exec" => exec = Some(v.trim().to_string()),
                "DesktopNames" => desktop_names = Some(v.trim().to_string()),
                "Hidden" | "NoDisplay" => {
                    if v.trim().eq_ignore_ascii_case("true") {
                        hidden = true;
                    }
                }
                _ => {}
            }
        }
    }

    if hidden {
        return None;
    }

    let prefix = match kind {
        SessionKind::Wayland => "wayland",
        SessionKind::X11 => "x11",
    };

    Some(SessionEntry {
        id: format!("{prefix}:{stem}"),
        name: name?,
        exec: exec?,
        desktop_names,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wayland_and_skips_hidden() {
        let hypr = r#"
[Desktop Entry]
Name=Hyprland
Comment=Dynamic tiling Wayland compositor
Exec=start-hyprland
Type=Application
DesktopNames=Hyprland
"#;
        let parsed = parse_desktop_entry("hyprland", hypr, SessionKind::Wayland).unwrap();
        assert_eq!(parsed.id, "wayland:hyprland");
        assert_eq!(parsed.name, "Hyprland");
        assert_eq!(parsed.exec, "start-hyprland");
        assert_eq!(parsed.desktop_names.as_deref(), Some("Hyprland"));
        assert_eq!(parsed.kind.label(), "Wayland");

        let hidden = "[Desktop Entry]\nName=Old\nExec=foo\nNoDisplay=true\n";
        assert!(parse_desktop_entry("old", hidden, SessionKind::X11).is_none());
    }

    #[test]
    fn discovers_sessions_in_dir_and_handles_edge_cases() {
        let dir = std::env::temp_dir().join("bdm_sessions_dir_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(
            dir.join("xfce.desktop"),
            "# comment\n[Other]\nName=Ignored\n\n[Desktop Entry]\nName=Xfce\nName=DuplicateIgnored\nExec=startxfce4\nDesktopNames=XFCE\n",
        )
        .unwrap();
        fs::write(
            dir.join("hidden.desktop"),
            "[Desktop Entry]\nName=Hidden\nExec=foo\nHidden=true\n",
        )
        .unwrap();
        fs::write(dir.join("incomplete.desktop"), "[Desktop Entry]\nName=NoExec\n").unwrap();
        fs::write(dir.join("readme.txt"), "not a desktop file").unwrap();

        let found = discover_sessions_in_dir(&dir, SessionKind::X11);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "x11:xfce");
        assert_eq!(found[0].name, "Xfce");
        assert_eq!(found[0].kind.label(), "X11");

        // Nonexistent dir returns empty
        assert!(discover_sessions_in_dir(&dir.join("missing"), SessionKind::Wayland).is_empty());

        // Smoke-test system session discovery
        let _ = discover_sessions();

        let _ = fs::remove_dir_all(&dir);
    }
}
