-- SPDX-License-Identifier: MIT
-- A floating glass dock: a translucent shelf with a light border, a soft shadow and a radial sheen, app
-- tiles that press to .97 (kit.Button) and a name tag that fades in over the tile under the pointer
-- (`visible_on_hover`, no Luau per frame). The apps and their running dots are demo data; a click only
-- records which app was asked for. Tile colours are palette roles, so another palette re-themes the dock.
local ui = require("bead.ui")
local kit = require("bead.kit")
local SANS = "Inter" -- falls back to the system font when it is not installed
local ICON = kit.tokens.fonts.icon
local SHEEN = { 255, 255, 255, 70 } -- white light on glass: a material constant, not a theme colour
local CLEAR = { 255, 255, 255, 0 }

local function app(id, name, glyph, fill, running)
    local group = "app-" .. id
    return ui.Column { id = group, width = 54, height = 56, align = "center",
        ui.Text { id = id .. "-name", text = name, family = SANS, font_size = 12, font_weight = 500, position = "absolute",
            top = -42, left = -21, width = 96, height = 24, padding_top = 4, radius = 12, text_align = "center",
            fill = ui.alpha("onSurface", .78), color = "surface", visible_on_hover = group },
        kit.Button { id = id, text = glyph, family = ICON, font_size = 28, width = 52, height = 52, radius = 15, padding = 0,
            padding_top = 6, text_align = "center", fill = fill, hover_fill = ui.tint(fill, "surface", .12),
            color = ui.ink_on(fill, "onSurface", "surface"), aria_label = name, on_activate = ui.action("open", id),
            radial = { { cx = .3, cy = -.1, rx = 1.1, ry = .9, stops = { { 0, SHEEN }, { 1, CLEAR } } } } },
        ui.Box { id = id .. "-dot", position = "absolute", top = 56, left = 24, width = 6, height = 4, radius = 2,
            fill = ui.alpha("onSurface", running and .75 or 0) } }
end

return ui.Row { id = "layer", width = "fill", height = "fill", fill = "transparent", input = "children",
    justify = "center", align = "end", padding_bottom = 12,
    ui.Row { id = "shelf", height = 76, padding = 10, gap = 10, radius = 26, align = "center",
        fill = ui.alpha("surface", .42), border_width = 1, border_color = ui.alpha("surface", .75),
        shadow = { blur = 24, dy = 8, alpha = .45 },
        radial = { { cx = .5, cy = -.6, rx = .9, ry = 1.4, stops = { { 0, SHEEN }, { 1, CLEAR } } } },
        app("files", "Files", "folder", "primary", true),
        app("browser", "Browser", "public", "secondary", true),
        app("terminal", "Terminal", "terminal", "onSurface", true),
        app("music", "Music", "music_note", "error", true),
        app("mail", "Mail", "mail", "primaryContainer", false),
        app("photos", "Photos", "photo_camera", "secondaryContainer", false),
        app("code", "Code", "code", "tertiary", false),
        app("settings", "Settings", "settings", "surfaceContainerHighest", false),
        ui.Box { id = "divider", width = 1, height = 40, fill = ui.alpha("onSurface", .2) },
        app("downloads", "Downloads", "download", ui.alpha("surface", .55), false),
        app("trash", "Trash", "delete", ui.alpha("surface", .55), false) },
}
