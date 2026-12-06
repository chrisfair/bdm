-- Default BDM plugin: spreads wscreensavers across all monitors on the
-- Wayland background layer while bdm-greeter renders the login dialog
-- only on the active monitor.
--
-- Safe-for-work filtering is enabled by default so no screensavers with
-- drug references, rude gestures, profanity, or unmoderated internet
-- imagery are launched on the login screen.

local saver_pid = nil

local blocked_savers = {
    handsy = true,
    webcollage = true,
    vidwhacker = true,
    noseguy = true,
    stonerview = true,
}

local function canonical_saver_id(id)
    local s = string.lower(tostring(id or ""))
    s = s:gsub("^%s+", ""):gsub("%s+$", "")
    s = s:gsub("^xss_", "")
    return s
end

bdm.on_init(function()
    local cfg = bdm.plugin_config("wscreensavers")
    local mode = cfg.mode or "wallpaper"
    local safe_for_work = true
    if cfg.safe_for_work == false then
        safe_for_work = false
    end

    local args = {}
    if mode == "saver" then
        table.insert(args, "-saver")
    else
        table.insert(args, "-wallpaper")
    end

    local saver_id = cfg.saver_id or ""
    if saver_id ~= "" then
        local canon = canonical_saver_id(saver_id)
        if safe_for_work and blocked_savers[canon] then
            bdm.log("wscreensavers: blocked non-work-friendly saver '" .. tostring(saver_id) .. "', falling back to glmatrix")
            saver_id = "glmatrix"
        end
        table.insert(args, "-saver-id")
        table.insert(args, tostring(saver_id))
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
