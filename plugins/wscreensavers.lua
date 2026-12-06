-- Default BDM plugin: spreads wscreensavers across all monitors on the
-- Wayland background layer while bdm-greeter renders the login dialog
-- only on the active monitor.

local saver_pid = nil

bdm.on_init(function()
    local cfg = bdm.plugin_config("wscreensavers")
    local mode = cfg.mode or "wallpaper"
    local args = {}

    if mode == "saver" then
        table.insert(args, "-saver")
    else
        table.insert(args, "-wallpaper")
    end

    if cfg.saver_id and cfg.saver_id ~= "" then
        table.insert(args, "-saver-id")
        table.insert(args, tostring(cfg.saver_id))
    end

    local ok, pid_or_err = bdm.spawn_background("wscreensavers", args)
    if ok then
        saver_pid = pid_or_err
        bdm.log("wscreensavers started across all monitors (pid " .. tostring(saver_pid) .. ")")
    else
        bdm.log("wscreensavers not started: " .. tostring(pid_or_err))
    end
end)

bdm.on_monitor_focus(function(monitor)
    if monitor and monitor.connector then
        bdm.log("Active login monitor: " .. monitor.connector)
    end
end)

bdm.on_auth_fail(function(msg)
    bdm.set_status("Authentication failed: " .. tostring(msg))
end)

bdm.on_shutdown(function()
    if saver_pid then
        bdm.kill_background(saver_pid)
        saver_pid = nil
    end
end)
