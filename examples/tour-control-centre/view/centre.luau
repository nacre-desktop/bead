-- SPDX-License-Identifier: MIT
-- The control centre in soft pastels: big rounded toggles that take a pastel container colour when on,
-- two kit.SliderTiles, a mini player, a power-mode kit.Segment and a battery line. It reveals out of the
-- bar edge with the panel motion profile. Every value is demo state from behavior.luau.
local ui = require("bead.ui")
local kit = require("bead.kit")
local ROUND = "Nunito" -- falls back to the system font when it is not installed
local ICON = kit.tokens.fonts.icon
local W = 360
local m = ui.motion

local function text(id, value, size, color, extra)
    local p = { id = id, text = value, family = ROUND, font_size = size, height = math.ceil(size * 1.4), color = color or "onSurface" }
    for k, v in pairs(extra or {}) do p[k] = v end
    return ui.Text(p)
end
local function round(id, glyph, size, fill, color, action)
    return kit.IconButton { id = id, text = glyph, width = size, height = size, radius = size / 2, padding = 0,
        padding_top = (size - 1.4 * 20) / 2, font_size = 20, fill = fill or "surfaceContainer", hover_fill = "surfaceContainerHigh",
        color = color or "onSurface", aria_label = glyph, on_activate = action or ui.action("noop") }
end

-- A big toggle: pastel container fill when on, a white disc behind the glyph, label and state.
local function toggle(key, label, on_detail, off_detail, glyph, container, ink)
    local on = ui.resolve_for_check(ui.bind(key))
    local fill = on and container or "surfaceContainer"
    return kit.Button { id = key, width = (W - 12) / 2, height = 84, padding = 14, radius = 26, fill = fill,
        hover_fill = ui.tint(fill, "onSurface", .05), press_scale = .96, aria_label = label, on_activate = ui.action("toggle", key),
        ui.Column { id = key .. "-col", width = (W - 12) / 2 - 28, height = 56, justify = "space-between",
            ui.Box { id = key .. "-disc", width = 30, height = 30, radius = 15, padding_top = 3,
                fill = on and ui.alpha("surface", .85) or "surfaceContainerHigh",
                ui.Text { id = key .. "-glyph", text = glyph, family = ICON, font_size = 17, width = 30, height = 24, text_align = "center",
                    color = on and ink or "onSurfaceVariant" } },
            ui.Row { id = key .. "-labels", height = 20, gap = 6, align = "center",
                text(key .. "-label", label, 14, on and ink or "onSurface", { width = "content", font_weight = 800 }),
                text(key .. "-detail", on and on_detail or off_detail, 12, on and ink or "onSurfaceVariant",
                    { width = "content", font_weight = 600 }) } } }
end

local playing = ui.resolve_for_check(ui.bind("playing"))
-- 536 = the content: 2 x 18 padding, 44 + 180 + 56 + 56 + 68 + 36 for the six rows, 5 x 12 gaps.
local body = ui.Column { id = "body", position = "absolute", left = 22, top = 8, width = W + 36, height = 536, padding = 18, gap = 12,
    radius = 30, fill = ui.alpha("surface", .92), border_width = 1, border_color = ui.alpha("surface", 1),
    shadow = { blur = 28, dy = 10, alpha = .16 },
    ui.Row { id = "header", width = W, height = 44, gap = 12, align = "center",
        ui.Box { id = "avatar", width = 40, height = 40, radius = 20, fill = "primaryContainer", padding_top = 9,
            radial = { { cx = .85, cy = .85, rx = .9, ry = .9, stops = { { 0, "secondaryContainer" }, { 1, ui.alpha("secondaryContainer", 0) } } } },
            text("initials", "AM", 14, "onPrimaryContainer", { width = 40, text_align = "center", font_weight = 800 }) },
        ui.Column { id = "hello", width = 0, grow = 1,
            text("hi", "Hi, Alex", 17, "onSurface", { font_weight = 800 }),
            text("battery-line", "86% · about 5 h 20 min left", 12, "onSurfaceVariant", { font_weight = 600 }) },
        round("settings", "settings", 38), round("power", "power_settings_new", 38, "secondaryContainer", "onSecondaryContainer") },
    ui.Grid { id = "toggles", width = W, columns = 2, row_height = 84, gap = 12,
        toggle("wifi", "Wi-Fi", "Home", "Off", "wifi", "primaryContainer", "onPrimaryContainer"),
        toggle("bluetooth", "Bluetooth", "2 on", "Off", "bluetooth", "tertiaryContainer", "onTertiaryContainer"),
        toggle("focus", "Focus", "On", "Off", "do_not_disturb_on", "secondaryContainer", "onSecondaryContainer"),
        toggle("night", "Night light", "On", "Off", "dark_mode", "primaryContainer", "onPrimaryContainer") },
    kit.SliderTile { id = "brightness", width = W, height = 56, label = "Brightness", icon = "light_mode", detail = ui.resolve_for_check(ui.bind("brightness_text")),
        value = ui.bind("brightness"), on_change = "set_brightness", on_toggle = ui.action("noop") },
    kit.SliderTile { id = "volume", width = W, height = 56, label = "Volume", icon = "volume_up", detail = ui.resolve_for_check(ui.bind("volume_text")),
        value = ui.bind("volume"), on_change = "set_volume", on_toggle = ui.action("noop") },
    ui.Row { id = "player", width = W, height = 68, gap = 12, padding = 10, radius = 22, align = "center", fill = "surfaceContainer",
        ui.Box { id = "cover", width = 48, height = 48, radius = 14, fill = "tertiaryContainer", padding_top = 8,
            radial = { { cx = .2, cy = .1, rx = 1, ry = 1, stops = { { 0, "primaryContainer" }, { 1, ui.alpha("primaryContainer", 0) } } } },
            ui.Text { id = "cover-glyph", text = "music_note", family = ICON, font_size = 22, width = 48, height = 31, text_align = "center",
                color = "onTertiaryContainer" } },
        ui.Column { id = "track", width = 0, grow = 1,
            text("track-title", "Paper Lanterns", 14, "onSurface", { font_weight = 800 }),
            text("track-artist", "Demo Artist", 12, "onSurfaceVariant", { font_weight = 600 }) },
        round("play", playing and "pause" or "play_arrow", 40, "primary", "onPrimary", ui.action("play")),
        round("next", "skip_next", 36, "transparent", "onSurface") },
    ui.Row { id = "mode-row", width = W, height = 36, gap = 10, align = "center",
        text("mode-label", "Power", 13, "onSurfaceVariant", { width = 0, grow = 1, font_weight = 700 }),
        kit.Segment { id = "mode", aria_label = "Power mode", value = ui.bind("mode"), on_change = "set_mode",
            options = { { id = "saver", label = "Saver" }, { id = "balanced", label = "Balanced" }, { id = "performance", label = "Boost" } } } },
}

return ui.Panel {
    id = "centre", width = "fill", height = "fill", fill = "transparent", shadow = false, body = "body",
    open = true, reveal = true, edge = "top", fade = true,
    body,
}
