# BDM (Best Display Manager)

A privilege-separated Linux display manager for Wayland (Hyprland, Sway, Niri, KDE/GNOME Wayland) and X11 desktops, with a GTK4 + `gtk4-layer-shell` greeter, Lua configuration, and an embedded Lua 5.4 plugin system.

## Architecture

- **`bdmd`** (root daemon, `bdm.service`): Runs greeter and user sessions in isolated worker processes (`--greeter-worker` / `--session-worker`) so `systemd-logind` and `pam_loginuid` keep session scopes clean. Handles PAM authentication (`libpam`), XDG Wayland/X11 session discovery (`/usr/share/wayland-sessions`, `/usr/share/xsessions`), user discovery (`/etc/passwd`), last-user/last-session persistence, power actions (`systemctl`), and auto-restarts the greeter if it crashes.
- **`bdm-greeter`** (unprivileged GTK4 + `gtk4-layer-shell` GUI): Runs inside a minimal Wayland compositor (`Hyprland` with auto-detected `/etc/bdm/greeter-hyprland.lua` or `.conf`, or `cage`), places the login card on whichever monitor the mouse pointer is on, handles idle display blackout/DPMS power-off, and runs Lua 5.4 plugins.
- **Default Lua plugin (`plugins/wscreensavers.lua`):** Runs `wscreensavers -wallpaper` across all monitors on the Wayland background layer while keeping login backgrounds work-friendly (`safe_for_work = true` by default).

## Configuration (`/etc/bdm/config.lua`)

BDM reads `/etc/bdm/config.lua` (with legacy `/etc/bdm/config.toml` still accepted as a fallback). Example:

```lua
return {
    greeter = {
        active_monitor_only = true,
        login_hide_timeout_sec = 5, -- auto-hide login card after 5s idle (0 disables)
        blackout_timeout_sec = 600, -- 0 disables display blackout
        blackout_mode = "dpms",     -- "dpms" or "blank"
    },
    plugins = {
        wscreensavers = {
            safe_for_work = true,
            mode = "wallpaper",
            savers = { "glmatrix", "flurry", "pipes3d" },
            per_monitor = {
                -- ["HDMI-A-1"] = "glmatrix",
                -- ["DP-2"] = "pipes3d",
            },
            cycle_interval_sec = 300,
            random = true,
        },
    },
}
```

See `man 5 bdm.conf`, `man 8 bdmd`, and `man 1 bdm-greeter` for the full reference.

## Build & Test

```bash
make build
make test
make coverage
```

## Safe Live Preview (No Logout Required)

Test the greeter, pointer monitor tracking, and `wscreensavers.lua` directly inside your running Wayland session:

```bash
make preview
```

Press `Esc` (or enter any non-empty password) to exit preview mode cleanly.

## Lua Plugin API

Place `*.lua` plugins in `/usr/share/bdm/plugins` or `/etc/bdm/plugins` and enable them in `/etc/bdm/config.lua` under `greeter.enabled_plugins`:

- `bdm.on_init(fn)` - runs on greeter startup
- `bdm.on_monitor_focus(fn)` - called with `{ connector, width, height }` when the active monitor changes
- `bdm.on_auth_success(fn)` - called with `username`
- `bdm.on_auth_fail(fn)` - called with `reason`
- `bdm.on_shutdown(fn)` - runs before greeter exits (all spawned background children are also reaped automatically)
- `bdm.spawn_background(cmd, args)` / `bdm.kill_background(pid)`
- `bdm.plugin_config(name)` - returns the `plugins.<name>` table from `/etc/bdm/config.lua`
- `bdm.is_preview()`, `bdm.write_config_json(rel_path, table)`
- `bdm.set_status(msg)`, `bdm.set_css(css)`, `bdm.log(msg)`

## System Installation

```bash
sudo make install PREFIX=/usr
sudo systemctl enable --force bdm.service
```

Licensed under GPL-3.0-or-later.
