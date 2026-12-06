use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserEntry {
    pub username: String,
    pub display_name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

pub fn discover_users() -> Vec<UserEntry> {
    let Ok(raw) = fs::read_to_string("/etc/passwd") else {
        return Vec::new();
    };
    parse_passwd(&raw)
}

pub fn parse_passwd(content: &str) -> Vec<UserEntry> {
    let mut users = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split(':').collect();
        if parts.len() < 7 {
            continue;
        }
        let Ok(uid) = parts[2].parse::<u32>() else {
            continue;
        };
        let Ok(gid) = parts[3].parse::<u32>() else {
            continue;
        };
        if !(1000..=60000).contains(&uid) {
            continue;
        }
        let shell = parts[6];
        if shell.ends_with("/nologin") || shell.ends_with("/false") || shell.is_empty() {
            continue;
        }
        let username = parts[0].to_string();
        let gecos = parts[4].split(',').next().unwrap_or("").trim();
        let display_name = if gecos.is_empty() {
            username.clone()
        } else {
            gecos.to_string()
        };
        users.push(UserEntry {
            username,
            display_name,
            uid,
            gid,
            home: parts[5].to_string(),
            shell: shell.to_string(),
        });
    }
    users.sort_by(|a, b| a.username.cmp(&b.username));
    users
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_human_login_accounts() {
        let sample = "\
root:x:0:0:root:/root:/bin/bash
nobody:x:65534:65534:Nobody:/:/usr/bin/nologin
greeter:x:970:970:BDM Greeter:/var/lib/bdm:/usr/bin/nologin
christopher:x:1000:1000:Christopher Fair,,,:/home/christopher:/usr/bin/zsh
alice:x:1001:1001::/home/alice:/bin/bash
svc:x:1002:1002:Service:/srv:/usr/bin/false
";
        let users = parse_passwd(sample);
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].username, "alice");
        assert_eq!(users[0].display_name, "alice");
        assert_eq!(users[1].username, "christopher");
        assert_eq!(users[1].display_name, "Christopher Fair");
    }

    #[test]
    fn ignores_malformed_passwd_lines_and_discovers_system_users() {
        let sample = "\n# comment\nshort:line\nbaduid:x:abc:1000::/home/a:/bin/bash\nbadgid:x:1001:xyz::/home/b:/bin/bash\nnoshell:x:1002:1002::/home/c:\n";
        assert!(parse_passwd(sample).is_empty());
        let _ = discover_users();
    }
}
