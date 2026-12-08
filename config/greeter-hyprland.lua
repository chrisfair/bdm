-- Minimal Hyprland Lua config for hosting bdm-greeter on the login VT.
hl.monitor({ output = "", mode = "preferred", position = "auto", scale = "1" })

hl.config({
    misc = {
        disable_hyprland_logo = true,
        disable_splash_rendering = true,
        disable_watchdog_warning = true,
        disable_xdg_env_checks = true,
        disable_hyprland_guiutils_check = true,
        disable_scale_notification = true,
        disable_autoreload = true,
        force_default_wallpaper = 0,
        mouse_move_enables_dpms = true,
        key_press_enables_dpms = true,
    },
    input = {
        follow_mouse = 1,
        numlock_by_default = true,
    },
})

hl.on("hyprland.start", function()
    hl.exec_cmd("(/usr/local/bin/bdm-greeter 2>&1 | systemd-cat -t bdm-greeter; hyprctl dispatch 'hl.dsp.exit()' || hyprctl dispatch exit) </dev/null >/dev/null 2>&1 &")
end)
