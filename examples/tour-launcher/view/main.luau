-- SPDX-License-Identifier: MIT
-- The launcher's trigger: one search button centred in a transparent strip. Flat and bold: cream, ink
-- borders, a yellow key cap and a hard print shadow, no blur or translucency anywhere.
local ui = require("bead.ui")
local kit = require("bead.kit")
local style = require("style")

local face = { id = "open-button", padding = 0, fill = "surfaceContainerLow", hover_fill = "primaryContainer",
    press_scale = .97, aria_label = "Open the launcher", on_activate = ui.action("panel.toggle", "launcher"),
    ui.Row { id = "search-row", width = 380, height = 44, gap = 10, padding_left = 14, padding_right = 8, align = "center",
        ui.Text { id = "glyph", text = "search", family = kit.tokens.fonts.icon, font_size = 22, width = 24, height = 30,
            color = "onSurface" },
        style.text("hint", "Search apps, files, commands", 15, "onSurfaceVariant", { width = 0, grow = 1, font_weight = 500 }),
        ui.Box { id = "key", width = 92, height = 28, radius = 6, fill = "primary", border_width = 2, border_color = "outline",
            padding_top = 4, style.text("key-text", "super + space", 12, "onPrimary", { text_align = "center" }) } } }

return ui.Row { id = "strip", width = "fill", height = "fill", fill = "transparent", input = "children",
    justify = "center", align = "center", style.hard("open", 380, 44, 12, ui.Button, face) }
