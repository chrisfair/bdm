-- Default BDM plugin: spreads wscreensavers across all monitors on the
-- Wayland background layer while bdm-greeter renders the login dialog
-- only on the active monitor.
--
-- Configured via `plugins.wscreensavers` in /etc/bdm/config.lua:
--   safe_for_work      = true          -- blocks NSFW / rude / drug-themed savers
--   mode               = "wallpaper"   -- "wallpaper" or "saver"
--   savers             = { "bughouse3d", "surface3d", "hyperdimension" }
--   per_monitor        = { ["HDMI-A-1"] = "bughouse3d", ["DP-3"] = "surface3d", ["DP-2"] = "hyperdimension" }
--   cycle_interval_sec = 300           -- rotate through `savers` every N seconds (0 disables)
--   random             = true          -- randomize order when cycling
--   saver_id           = ""            -- single saver fallback when `savers` is empty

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

local function is_allowed(id, safe_for_work)
    if not id or id == "" then
        return false
    end
    if safe_for_work and blocked_savers[canonical_saver_id(id)] then
        return false
    end
    return true
end

bdm.on_init(function()
    local cfg = bdm.plugin_config("wscreensavers")
    local mode = cfg.mode or "wallpaper"
    local safe_for_work = true
    if cfg.safe_for_work == false then
        safe_for_work = false
    end

    -- Filter configured saver list
    local savers = {}
    if type(cfg.savers) == "table" then
        for _, raw_id in ipairs(cfg.savers) do
            local id = tostring(raw_id or "")
            if is_allowed(id, safe_for_work) then
                table.insert(savers, id)
            elseif id ~= "" then
                bdm.log("wscreensavers: skipped non-work-friendly saver '" .. id .. "'")
            end
        end
    end

    -- Filter optional per-monitor saver map
    local per_monitor = {}
    local has_per_monitor = false
    if type(cfg.per_monitor) == "table" then
        for mon, raw_id in pairs(cfg.per_monitor) do
            local id = tostring(raw_id or "")
            if is_allowed(id, safe_for_work) then
                per_monitor[tostring(mon)] = id
                has_per_monitor = true
            elseif id ~= "" then
                bdm.log("wscreensavers: skipped non-work-friendly per-monitor saver '" .. id .. "' on " .. tostring(mon))
            end
        end
    end

    -- Single saver fallback
    local saver_id = tostring(cfg.saver_id or "")
    if saver_id ~= "" and not is_allowed(saver_id, safe_for_work) then
        bdm.log("wscreensavers: blocked non-work-friendly saver '" .. saver_id .. "', falling back to glmatrix")
        saver_id = "glmatrix"
    end

    -- Sync greeter's wscreensavers/config.json so multi-saver rotation, per-monitor
    -- distinct assignment, and SFW filtering take effect natively in wscreensavers.
    local cycle_sec = tonumber(cfg.cycle_interval_sec) or 300
    local cycle_min = 0
    if cycle_sec > 0 then
        cycle_min = math.max(1, math.floor((cycle_sec + 59) / 60))
    end

    local ws_mode = "random"
    if cfg.random == false then
        ws_mode = "cycle"
    end
    local wallpaper_saver = "random"
    local wallpaper_mode = "per-monitor"
    if has_per_monitor then
        wallpaper_mode = "per-monitor"
    elseif #savers == 1 then
        ws_mode = "single"
        wallpaper_mode = "single"
        wallpaper_saver = savers[1]
    elseif #savers > 1 then
        wallpaper_mode = "per-monitor"
        wallpaper_saver = "random"
    elseif saver_id ~= "" then
        ws_mode = "single"
        wallpaper_mode = "single"
        wallpaper_saver = saver_id
    end

    local ws_cfg = {
        mode = ws_mode,
        selectedSaver = (#savers >= 1 and savers[1]) or (saver_id ~= "" and saver_id or "glmatrix"),
        cycleTimeoutMinutes = cycle_min,
        wallpaperMode = wallpaper_mode,
        wallpaperEnabled = true,
        wallpaperSaver = wallpaper_saver,
        safeForWork = safe_for_work,
        dpmsOffMinutes = 0, -- Managed centrally by BDM's greeter.blackout_timeout_sec
    }
    -- Only include non-empty collections so Lua `{}` never serializes as `[]` for a Go map.
    if #savers > 0 then
        ws_cfg.enabledSavers = savers
    end
    if has_per_monitor then
        ws_cfg.wallpaperPerMonitor = per_monitor
    end

    if not bdm.is_preview() then
        local wok, werr = bdm.write_config_json("wscreensavers/config.json", ws_cfg)
        if not wok then
            bdm.log("wscreensavers: failed to write greeter config.json: " .. tostring(werr))
        end
    end

    local args = {}
    if mode == "saver" then
        table.insert(args, "-saver")
    else
        table.insert(args, "-wallpaper")
    end

    -- Pass -saver-id directly when a single saver is pinned (or in preview mode with a list)
    local cli_saver = ""
    if not has_per_monitor then
        if #savers == 1 then
            cli_saver = savers[1]
        elseif #savers > 1 and bdm.is_preview() then
            cli_saver = savers[1]
        elseif #savers == 0 and saver_id ~= "" then
            cli_saver = saver_id
        end
    end

    if cli_saver ~= "" then
        table.insert(args, "-saver-id")
        table.insert(args, cli_saver)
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
