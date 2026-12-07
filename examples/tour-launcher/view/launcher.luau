-- SPDX-License-Identifier: MIT
-- The launcher: a search field, category chips, pinned apps as big flat tiles and a result list that
-- filters as you type (`computed.results` in behavior.luau). Flat and bold: ink borders, hard print
-- shadows from style.luau, three loud palette roles (primary, secondary, tertiary) and no translucency.
local ui = require("bead.ui")
local kit = require("bead.kit")
local style = require("style")
local ICON = kit.tokens.fonts.icon
local m = ui.motion
local text = style.text

local category = ui.resolve_for_check(ui.bind("category"))
local function chip(id, label)
    local on = category == id
    return kit.Button { id = "cat-" .. id, width = math.ceil(ui.text_width(label, style.FONT, 14, 700)) + 32, height = 34, padding = 0,
        padding_top = 6, radius = 17, family = style.FONT, font_size = 14, font_weight = 700, text = label, text_align = "center",
        fill = on and "onSurface" or "transparent", color = on and "surface" or "onSurface", border_width = 2,
        border_color = "outline", hover_fill = on and "onSurface" or "primaryContainer", on_activate = ui.action("set_category", id) }
end

local function tile(id, name, glyph, fill)
    local ink = ui.ink_on(fill, "onSurface", "surfaceContainerLow")
    local face = { id = id .. "-face", padding = 14, fill = fill, hover_fill = ui.tint(fill, "surfaceContainerLow", .2),
        press_scale = .96, aria_label = name, on_activate = ui.action("open", id),
        ui.Column { id = id .. "-col", width = 100, height = 84, justify = "space-between",
            ui.Text { id = id .. "-glyph", text = glyph, family = ICON, font_size = 34, width = 40, height = 44, color = ink },
            text(id .. "-name", name, 15, ink, { font_weight = 700 }) } }
    return style.hard(id, 128, 112, 14, ui.Button, face)
end

local function result(item)
    local on = item.first
    return ui.Button { id = "result", width = 255, height = 46, padding = 0, radius = 10, fill = on and "primary" or "transparent",
        hover_fill = on and "primary" or "surfaceContainer", border_width = on and 2 or 0, border_color = "outline",
        aria_label = item.name, on_activate = ui.action("open", item.id),
        ui.Row { id = "row", width = 255, height = 46, gap = 10, padding_left = 10, padding_right = 12, align = "center",
            ui.Box { id = "icon", width = 30, height = 30, radius = 8, fill = on and "onSurface" or "surfaceContainerHigh", padding_top = 3,
                ui.Text { id = "glyph", text = item.glyph, family = ICON, font_size = 18, width = 30, height = 25, text_align = "center",
                    color = on and "primary" or "onSurface" } },
            text("name", item.name, 14, "onSurface", { width = 0, grow = 1 }),
            text("kind", item.kind, 12, "onSurfaceVariant", { width = "content", font_weight = 500 }) } }
end

local function key(id, cap, label)
    return ui.Row { id = id, height = 26, gap = 6, align = "center",
        ui.Box { id = id .. "-cap", height = 24, width = math.ceil(ui.text_width(cap, style.FONT, 12, 700)) + 16, radius = 6,
            border_width = 2, border_color = "outline", fill = "surfaceContainerLow", padding_top = 3,
            text(id .. "-cap-text", cap, 12, "onSurface", { text_align = "center", font_weight = 700 }) },
        text(id .. "-label", label, 13, "onSurfaceVariant", { width = "content", font_weight = 500 }) }
end

local field = { id = "field-face", fill = "surfaceContainerLow", gap = 12, padding_left = 16, padding_right = 12, align = "center",
    ui.Text { id = "field-glyph", text = "search", family = ICON, font_size = 26, width = 28, height = 36, color = "onSurface" },
    ui.TextInput { id = "query", text = ui.bind("query"), placeholder = "Search apps, files and commands", width = 0, grow = 1,
        height = 40, padding = 6, fill = "transparent", family = style.FONT, font_size = 20, font_weight = 600, color = "onSurface",
        on_activate = ui.action("open_first") },
    ui.Box { id = "esc", width = 46, height = 28, radius = 6, fill = "secondary", border_width = 2, border_color = "outline", padding_top = 4,
        text("esc-text", "esc", 12, "onSecondary", { text_align = "center", font_weight = 700 }) } }

local body = ui.Column { id = "body", position = "absolute", left = 16, top = 6, width = 740, height = 496, radius = 18,
    fill = "surface", border_width = 3, border_color = "outline", padding = 22, gap = 12,
    style.hard("field", 690, 58, 12, ui.Row, field),
    ui.Row { id = "chips", height = 36, gap = 10, align = "center",
        chip("all", "All"), chip("apps", "Apps"), chip("files", "Files"), chip("commands", "Commands") },
    ui.Row { id = "main", height = 272, gap = 20,
        ui.Column { id = "pinned", width = 417, gap = 8,
            text("pinned-title", "Pinned", 13, "onSurfaceVariant", { font_weight = 700 }),
            ui.Grid { id = "tiles", width = 417, columns = 3, row_height = 117, gap = 9,
                tile("files", "Files", "folder", "primary"), tile("browser", "Browser", "public", "tertiary"),
                tile("terminal", "Terminal", "terminal", "onSurface"), tile("music", "Music", "music_note", "secondary"),
                tile("notes", "Notes", "description", "surfaceContainerLow"), tile("settings", "Settings", "settings", "primaryContainer") } },
        ui.Column { id = "results", width = 259, gap = 8,
            text("results-title", ui.bind("heading"), 13, "onSurfaceVariant", { font_weight = 700 }),
            ui.Column { id = "list", width = 259, gap = 4, reflow = m.duration.switch,
                ui.Repeat { id = "items", model = ui.bind("results"), key = "id", render = result } } } },
    ui.Box { id = "rule", width = "fill", height = 3, radius = 2, fill = "outline" },
    ui.Row { id = "keys", height = 28, gap = 22, align = "center",
        key("move", "↑ ↓", "select"), key("enter", "enter", "open"), key("tab", "tab", "next field"), key("esc-key", "esc", "close") },
}

return ui.Panel {
    id = "launcher", width = "fill", height = "fill", fill = "transparent", shadow = false, body = "body",
    open = true, reveal = false, slide_distance = 40, edge = "top", fade = true, duration = m.duration.open,
    ui.Box { id = "body-ink", position = "absolute", left = 24, top = 14, width = 740, height = 496, radius = 18, fill = "outline" },
    body,
}
