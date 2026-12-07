-- SPDX-License-Identifier: MIT
-- A lock screen look in smoked glass: the photo fills the window (`image_fit = "cover"`), a radial
-- vignette darkens the edges, a thin oversized clock (the desktop clock service) sits over a frosted
-- card with an avatar, a masked password field (kit.PasswordField) and a status line. The user, the
-- media line and the battery are demo data; the photo is CC0 (see README.md).
local ui = require("bead.ui")
local kit = require("bead.kit")
local SANS = "Inter" -- falls back to the system font when it is not installed
local ICON = kit.tokens.fonts.icon
local WEEKDAYS = { "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday" }
local MONTHS = { "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
    "November", "December" }

-- "Monday 7 December" from the clock's date; a demo date when there is none (as in `bead check`).
local y, mo, d = string.match(tostring(ui.resolve_for_check(ui.bind("desktop.date")) or ""), "^(%d+)-(%d+)-(%d+)$")
y, mo, d = tonumber(y) or 2026, tonumber(mo) or 12, tonumber(d) or 7
local yy = mo < 3 and y - 1 or y
local weekday = (yy + yy // 4 - yy // 100 + yy // 400 + ({ 0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4 })[mo] + d + 6) % 7 + 1

local function text(id, value, size, color, extra)
    local p = { id = id, text = value, family = SANS, font_size = size, height = math.ceil(size * 1.4), color = color or "onSurface",
        text_align = "center" }
    for k, v in pairs(extra or {}) do p[k] = v end
    return ui.Text(p)
end
local function glyph(id, name, size, color)
    return ui.Text { id = id, text = name, family = ICON, font_size = size, width = size + 2, height = math.ceil(size * 1.4), color = color }
end
local function pill(id, children)
    children.id, children.height, children.gap, children.align = id, 36, 8, "center"
    children.padding_left, children.padding_right, children.radius = 14, 14, 18
    children.fill, children.border_width, children.border_color = ui.alpha("surface", .42), 1, ui.alpha("onSurface", .12)
    return ui.Row(children)
end

local card = ui.Column { id = "card", width = 360, padding = 22, gap = 14, align = "center", radius = 28,
    fill = ui.alpha("surface", .46), border_width = 1, border_color = ui.alpha("onSurface", .16),
    shadow = { blur = 30, dy = 12, alpha = .45 },
    radial = { { cx = .2, cy = -.2, rx = 1, ry = .8, stops = { { 0, ui.alpha("onSurface", .1) }, { 1, ui.alpha("onSurface", 0) } } } },
    ui.Box { id = "avatar", width = 76, height = 76, radius = 38, padding_top = 18, fill = "primaryContainer",
        border_width = 2, border_color = ui.alpha("onSurface", .5),
        radial = { { cx = .8, cy = .9, rx = .9, ry = .9, stops = { { 0, ui.alpha("secondary", .85) }, { 1, ui.alpha("secondary", 0) } } } },
        text("initials", "AM", 26, "onPrimaryContainer", { font_weight = 600, width = 72 }) },
    text("name", "Alex Morgan", 18, "onSurface", { font_weight = 600, width = 316 }),
    kit.PasswordField { id = "password", width = 316, text = ui.bind("password.secret"), placeholder = "Password",
        revealed = ui.bind("revealed"), on_toggle = ui.action("reveal"), on_activate = ui.action("submit"),
        show_label = "Show password", hide_label = "Hide password", aria_label = "Password" },
    text("hint", ui.bind("hint"), 12, "onSurfaceVariant", { width = 316 }) }

return ui.Box { id = "lock", width = "fill", height = "fill", fill = "surface",
    ui.Image { id = "photo", path = "view/aurora.jpg", position = "absolute", left = 0, top = 0, width = "100%", height = "100%",
        image_fit = "cover" },
    ui.Box { id = "vignette", position = "absolute", left = 0, top = 0, width = "100%", height = "100%",
        radial = { { cx = .5, cy = .42, rx = .85, ry = .95, stops = { { 0, ui.alpha("surface", .05) }, { .6, ui.alpha("surface", .3) },
            { 1, ui.alpha("surface", .78) } } } } },
    ui.Column { id = "centre", position = "absolute", left = 0, top = 0, width = "100%", height = "100%", align = "center",
        justify = "center", gap = 0,
        glyph("lock-glyph", "lock", 20, "onSurfaceVariant"),
        text("clock", ui.bind("desktop.clock"), 132, "onSurface", { font_weight = 200, width = 640, height = 184,
            text_shadow_blur = 24, text_shadow_color = ui.alpha("surface", .55), font_features = "tnum" }),
        text("date", WEEKDAYS[weekday] .. " " .. d .. " " .. MONTHS[mo], 21, "onSurface", { width = 640, font_weight = 400,
            text_shadow_blur = 12, text_shadow_color = ui.alpha("surface", .6) }),
        ui.Box { id = "spacer", width = 1, height = 44 },
        card },
    ui.Row { id = "status", position = "absolute", left = 28, right = 28, bottom = 24, height = 36, align = "center",
        pill("media", { glyph("media-glyph", "music_note", 18, "primary"),
            text("media-text", "Midnight Arcade · Demo Artist", 13, "onSurface", { width = "content", text_align = "left" }) }),
        ui.Box { id = "gap", width = 0, grow = 1, height = 1 },
        pill("system", { glyph("wifi", "wifi", 18, "onSurface"), glyph("battery", "battery_full", 18, "onSurface"),
            text("battery-text", "86%", 13, "onSurface", { width = "content" }) }),
        ui.Box { id = "gap2", width = 10, height = 1 },
        kit.IconButton { id = "power", text = "power_settings_new", width = 36, height = 36, radius = 18, padding = 0, padding_top = 4,
            font_size = 20, fill = ui.alpha("surface", .42), hover_fill = ui.alpha("surface", .62), color = "onSurface",
            border_width = 1, border_color = ui.alpha("onSurface", .12), aria_label = "Power", on_activate = ui.action("noop") } },
}
