-- SPDX-License-Identifier: MIT
-- A notification centre in a warm editorial style: espresso cards, a serif for names and headlines,
-- small-caps kickers in terracotta and hairline rules instead of boxes. Closed, it is one toast with a
-- "Show all" link; open, it is a dated page with the notifications grouped by app. The column's
-- children slide to their new places when it changes (`reflow`). The notifications are demo data;
-- the date comes from the desktop clock service.
local ui = require("bead.ui")
local kit = require("bead.kit")
local SERIF, SANS = "Fraunces", "Inter" -- both fall back to the system font when they are not installed
local ICON = kit.tokens.fonts.icon
local W = 400
local m = ui.motion

local expanded = ui.resolve_for_check(ui.bind("expanded"))
local quiet = ui.resolve_for_check(ui.bind("quiet"))
local items = ui.resolve_for_check(ui.bind("items")) or {}

local function text(id, value, family, size, color, extra)
    local p = { id = id, text = value, family = family, font_size = size, height = math.ceil(size * 1.4), color = color or "onSurface" }
    for k, v in pairs(extra or {}) do p[k] = v end
    return ui.Text(p)
end
local function kicker(id, value, color)
    return text(id, string.upper(value), SANS, 11, color or "primary", { font_weight = 650, width = "content" })
end
local function rule(id, color) return ui.Box { id = id, width = "fill", height = 1, fill = color or "outlineVariant" } end

-- One notification: kicker, serif title, two lines of body and a close button that shows on hover.
local function entry(item, width, big)
    local row = "note-" .. item.id
    local pad = big and 10 or 6
    return ui.Row { id = row, width = width, gap = 12, padding_top = pad, padding_bottom = pad,
        ui.Box { id = item.id .. "-glyph-box", width = 34, height = 34, radius = 17, fill = "primaryContainer", padding_top = 5,
            ui.Text { id = item.id .. "-glyph", text = item.glyph, family = ICON, font_size = 18, width = 34, height = 25,
                text_align = "center", color = "onPrimaryContainer" } },
        ui.Column { id = item.id .. "-text", width = width - 84, gap = 2,
            -- In a group the app name is the group's heading, so the kicker keeps the time only.
            big and ui.Row { id = item.id .. "-meta", height = 16, gap = 8, kicker(item.id .. "-app", item.app),
                kicker(item.id .. "-time", item.time, "outline") } or kicker(item.id .. "-time", item.time, "outline"),
            text(item.id .. "-title", item.title, SERIF, big and 22 or 17, "onSurface", { font_weight = 560 }),
            kit.Paragraph { id = item.id .. "-body", text = item.body, width = width - 84, font_size = 13, advance = .48,
                max_lines = big and 2 or 1, color = "onSurfaceVariant" } },
        kit.IconButton { id = item.id .. "-close", text = "close", width = 26, height = 26, radius = 13, font_size = 16,
            fill = "transparent", hover_fill = "surfaceContainerHighest", color = "onSurfaceVariant", visible_on_hover = row,
            aria_label = "Dismiss", on_activate = ui.action("dismiss", item.id) } }
end

local function card(id, children)
    children.id, children.width, children.radius, children.padding_left, children.padding_right = id, W, 6, 18, 18
    children.fill, children.border_width, children.border_color = ui.alpha("surface", .94), 1, "outlineVariant"
    children.shadow = { blur = 18, dy = 6, alpha = .45 }
    return ui.Column(children)
end

local function link(id, label, action, color)
    return ui.Button { id = id, text = label, family = SANS, font_size = 13, font_weight = 600, height = 28,
        width = math.ceil(ui.text_width(label, SANS, 13, 600)) + 22,
        padding = 0, padding_left = 10, padding_right = 10, padding_top = 5, radius = 14, fill = "transparent",
        hover_fill = "surfaceContainerHigh", color = color or "primary", on_activate = action }
end

local column = { id = "column", width = W, gap = 8, reflow = m.duration.switch }

if not expanded then
    local first = items[1]
    if first then
        column[#column + 1] = card("toast", { padding_top = 8, padding_bottom = 10, entry(first, W - 36, true), rule("toast-rule"),
            ui.Row { id = "toast-foot", height = 34, align = "center", padding_top = 6,
                text("more", #items > 1 and (#items - 1) .. " more today" or "Nothing else today", SANS, 12, "onSurfaceVariant",
                    { width = 0, grow = 1 }),
                link("show-all", "Show all", ui.action("toggle")) } })
    end
else
    local date = tostring(ui.resolve_for_check(ui.bind("desktop.date")) or "")
    local y, mo, d = string.match(date, "^(%d+)-(%d+)-(%d+)$")
    local months = { "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
        "November", "December" }
    local dateline = y and (tonumber(d) .. " " .. months[tonumber(mo)] .. " " .. y) or "7 December 2026"
    column[#column + 1] = card("masthead", { padding_top = 12, padding_bottom = 10, gap = 4,
        ui.Row { id = "head", height = 52, align = "center",
            ui.Column { id = "titles", width = 0, grow = 1,
                text("today", "Today", SERIF, 34, "onSurface", { font_weight = 600, height = 44 }),
                kicker("dateline", dateline, "outline") },
            ui.Column { id = "quiet-box", width = 64, align = "center", gap = 0,
                kit.Switch { id = "quiet", checked = quiet, on_activate = ui.action("toggle_quiet") },
                kicker("quiet-label", "Quiet", "onSurfaceVariant") } },
        rule("double-1", "outline"), ui.Box { id = "double-gap", width = "fill", height = 2 }, rule("double-2", "outline") })
    -- Group by app, in the order each app first appears.
    local order, groups = {}, {}
    for _, item in items do
        if not groups[item.app] then groups[item.app] = {}; table.insert(order, item.app) end
        table.insert(groups[item.app], item)
    end
    for _, app in order do
        local group = { padding_top = 8, padding_bottom = 2,
            ui.Row { id = "group-head", height = 18, align = "center",
                kicker("group-name", app .. "  ·  " .. #groups[app], "secondary") } }
        for i, item in groups[app] do
            if i > 1 then group[#group + 1] = rule("between-" .. item.id) end
            group[#group + 1] = entry(item, W - 36, false)
        end
        column[#column + 1] = card("group-" .. string.lower(app), group)
    end
    column[#column + 1] = ui.Row { id = "foot", width = W, height = 32, align = "center", justify = "space-between",
        link("collapse", "Close", ui.action("toggle"), "onSurfaceVariant"), link("clear", "Clear all", ui.action("clear")) }
end
if #items == 0 then
    column[#column + 1] = card("empty", { padding_top = 18, padding_bottom = 18, gap = 4,
        text("empty-title", "All caught up", SERIF, 22, "onSurface", { font_weight = 560 }),
        text("empty-body", "Nothing new since this morning.", SANS, 13, "onSurfaceVariant") })
end

return ui.Row { id = "layer", width = "fill", height = "fill", fill = "transparent", input = "children",
    justify = "end", padding_top = 16, padding_right = 16, ui.Column(column) }
