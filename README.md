# BDM (Best Display Manager)

A privilege-separated Linux display manager for Wayland (Hyprland, Sway, Niri, KDE/GNOME Wayland) and X11 desktops, with a GTK4 + `gtk4-layer-shell` greeter and an embedded Lua 5.4 plugin system.

## Architecture

- **`bdmd`** (root daemon, `bdm.service`): Handles PAM authentication (`libpam`), XDG Wayland/X11 session discovery (`/usr/share/wayland-sessions`, `/usr/share/xsessions`), user discovery (`/etc/passwd`), last-user/last-session persistence, power actions (`systemctl`), and a supervising loop that automatically restarts the greeter if it crashes or when a user session exits.
- **`bdm-greeter`** (unprivileged GTK4 + `gtk4-layer-shell` GUI): Runs inside a minimal Wayland compositor (`Hyprland` with `/etc/bdm/greeter-hyprland.conf`, or `cage`), tracks pointer focus across monitors so the login dialog appears only on the active monitor, and runs Lua 5.4 plugins.
- **Default Lua plugin (`plugins/wscreensavers.lua`):** Runs `wscreensavers -wallpaper` across all monitors on the Wayland background layer while the login card floats over the active monitor only.

## Build & Test

```bash
make build
make test
```

## Safe Live Preview (No Logout Required)

Test the greeter, multi-monitor active-screen tracking, and `wscreensavers.lua` plugin directly inside your running Hyprland session:

```bash
make preview
```

Press `Esc` (or enter any non-empty password) to exit preview mode cleanly.

## Lua Plugin API

Place `*.lua` plugins in `/usr/share/bdm/plugins` or `/etc/bdm/plugins` and enable them in `/etc/bdm/config.toml` under `[greeter].enabled_plugins`:

- `bdm.on_init(fn)` — runs on greeter startup
- `bdm.on_monitor_focus(fn)` — called with `{ connector, width, height }` when the active monitor changes
- `bdm.on_auth_success(fn)` — called with `username`
- `bdm.on_auth_fail(fn)` — called with `reason`
- `bdm.on_shutdown(fn)` — runs before greeter exits (all spawned background children are also reaped automatically)
- `bdm.spawn_background(cmd, args)` / `bdm.kill_background(pid)`
- `bdm.plugin_config(name)` — returns the `[plugins.<name>]` table from `config.toml`
- `bdm.set_status(msg)`, `bdm.set_css(css)`, `bdm.log(msg)`

## System Installation

```bash
sudo make install
sudo systemctl disable sddm
sudo systemctl enable bdm
```
