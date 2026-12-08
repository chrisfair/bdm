-- BDM (Best Display Manager) configuration (/etc/bdm/config.lua)
-- Legacy /etc/bdm/config.toml is also still supported as a fallback.

return {
    daemon = {
        vt = 1,
        socket_path = "/run/bdm/bdmd.sock",
        state_file = "/var/lib/bdm/state.json",
        pam_service = "bdm",
        greeter_user = "greeter",
        -- Milliseconds to wait before restarting a crashed greeter compositor
        restart_delay_ms = 500,
    },

    compositor = {
        -- Supported presets: "hyprland", "cage", or set `command = { ... }`
        kind = "hyprland",
        -- command = { "Hyprland", "--config", "/etc/bdm/greeter-hyprland.lua" },
    },

    greeter = {
        -- Directories scanned in order for *.lua plugins
        plugin_dirs = { "/usr/share/bdm/plugins", "/etc/bdm/plugins" },
        enabled_plugins = { "wscreensavers" },
        -- Show the login dialog only on whichever monitor the mouse pointer is on
        active_monitor_only = true,
        show_clock = true,
        show_hostname = true,
        show_power_buttons = true,
        remember_last_user = true,
        remember_last_session = true,
        -- Start with the login dialog invisible until a mouse or keyboard event arrives
        start_hidden = true,
        -- Idle seconds before auto-hiding the login dialog so screensavers show unobstructed
        -- (0 = keep login dialog always visible; moving the mouse or pressing a key wakes it
        -- on whichever monitor the pointer is on)
        login_hide_timeout_sec = 15,
        -- Idle seconds before blacking out / powering off the display (0 = never)
        blackout_timeout_sec = 600,
        -- "dpms" (power off monitors via compositor DPMS, falls back to blank)
        -- or "blank" (solid black overlay)
        blackout_mode = "dpms",
    },

    plugins = {
        wscreensavers = {
            -- Keep login backgrounds work-friendly (blocks rude gestures, drug themes,
            -- profanity, and unmoderated live-internet imagery).
            safe_for_work = true,
            -- "wallpaper" (Wayland background layer-shell) or "saver"
            mode = "wallpaper",
            -- Screensaver IDs to display/cycle across monitors on the login screen.
            -- Leave empty `{}` to use wscreensavers' work-friendly default pool.
            savers = { "bughouse3d", "surface3d", "hyperdimension" },
            -- Optional per-monitor overrides (connector name -> saver ID):
            -- per_monitor = {
            --     ["HDMI-A-1"] = "glmatrix",
            --     ["DP-3"] = "flurry",
            --     ["DP-2"] = "pipes3d",
            -- },
            per_monitor = {},
            -- Rotate through `savers` every N seconds (0 = no rotation)
            cycle_interval_sec = 300,
            -- Randomize rotation order (false = sequential cycle)
            random = true,
            -- Optional single saver fallback when `savers` is empty
            saver_id = "",
        },
    },
}
