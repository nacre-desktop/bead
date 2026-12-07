-- SPDX-License-Identifier: MIT
-- `cal` as a dropdown: the month of the desktop clock's date (a demo month when there is none, as in
-- `bead check`), Monday first, today in an inverse block, and a demo uptime line. It slides out of the bar.
local ui = require("bead.ui")
local MONO = "JetBrains Mono"
local m = ui.motion
local MONTHS = { "january", "february", "march", "april", "may", "june", "july", "august", "september", "october",
    "november", "december" }

local y, mo, today = string.match(tostring(ui.resolve_for_check(ui.bind("desktop.date")) or ""), "^(%d+)-(%d+)-(%d+)$")
y, mo, today = tonumber(y) or 2026, tonumber(mo) or 12, tonumber(today) or 12
-- Sakamoto's weekday of the 1st, shifted so Monday is column 1.
local offsets = { 0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4 }
local yy = mo < 3 and y - 1 or y
local first = (yy + yy // 4 - yy // 100 + yy // 400 + offsets[mo] + 1 + 6) % 7
local leap = (y % 4 == 0 and y % 100 ~= 0) or y % 400 == 0
local days = ({ 31, leap and 29 or 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31 })[mo]

local function t(id, text, color, extra)
    local p = { id = id, text = text, family = MONO, font_size = 13, height = 18, color = color }
    for k, v in pairs(extra or {}) do p[k] = v end
    return ui.Text(p)
end

local rows = {}
for week = 0, 5 do
    local row = { id = "week" .. week, height = 24, gap = 0 }
    for col = 1, 7 do
        local day = week * 7 + col - first
        local shown, on = day >= 1 and day <= days, day == today
        row[col] = ui.Box { id = "d" .. week .. col, width = 36, height = 24, radius = 0, padding_top = 3, fill = on and "primary" or "transparent",
            t("n" .. week .. col, shown and string.format("%2d", day) or "", on and "onPrimary" or (col > 5 and "onSurfaceVariant" or "onSurface"),
                { width = 36, text_align = "center" }) }
    end
    rows[#rows + 1] = ui.Row(row)
end

return ui.Panel {
    id = "cal", width = "fill", height = "fill", fill = "transparent", shadow = false, body = "body",
    open = true, reveal = true, edge = "top", fade = true, duration = m.duration.peek,
    ui.Column { id = "body", position = "absolute", top = 0, left = 8, width = 284, height = 254, padding = 12, gap = 2,
        fill = ui.alpha("surface", .96), border_width = 1, border_color = "outline", radius = 0, join_edge = "top",
        ui.Row { id = "title", height = 22, gap = 0,
            t("prompt", "$ ", "outline", { width = "content" }), t("cmd", "cal", "primary", { width = "content" }),
            t("month", "  " .. MONTHS[mo] .. " " .. y, "onSurfaceVariant", { width = "content" }) },
        ui.Row { id = "head", height = 22, gap = 0,
            t("h1", "mo", "outline", { width = 36, text_align = "center" }), t("h2", "tu", "outline", { width = 36, text_align = "center" }),
            t("h3", "we", "outline", { width = 36, text_align = "center" }), t("h4", "th", "outline", { width = 36, text_align = "center" }),
            t("h5", "fr", "outline", { width = 36, text_align = "center" }), t("h6", "sa", "outline", { width = 36, text_align = "center" }),
            t("h7", "su", "outline", { width = 36, text_align = "center" }) },
        ui.Column { id = "grid", height = 148, gap = 0, table.unpack(rows) },
        ui.Box { id = "rule", width = "fill", height = 1, fill = "outlineVariant" },
        t("uptime", "up 3d 4h · load 0.42 0.38 0.31", "onSurfaceVariant", { height = 22, padding_top = 4 }) },
}
