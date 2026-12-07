-- SPDX-License-Identifier: MIT
-- A soft pastel top bar of three floating pills: workspace dots, the clock (desktop clock service) and a
-- status pill that opens the control centre. The bar's own background is transparent and only the
-- pills take input (`input = "children"`). Workspaces and status icons are demo data.
local ui = require("bead.ui")
local kit = require("bead.kit")
local ROUND = "Nunito" -- falls back to the system font when it is not installed
local ICON = kit.tokens.fonts.icon
local m = ui.motion

local function pill(id, props)
    props.id, props.height, props.radius, props.align, props.gap = id, 32, 16, "center", props.gap or 8
    props.padding_left, props.padding_right = props.padding_left or 12, props.padding_right or 12
    props.fill = props.fill or ui.alpha("surface", .84)
    props.border_width, props.border_color, props.shadow = 1, ui.alpha("surface", .9), { blur = 10, dy = 2, alpha = .14 }
    return props
end

local current = ui.resolve_for_check(ui.bind("workspace"))
local dots = pill("workspaces", { gap = 6 })
for n = 1, 5 do
    local on = n == current
    dots[n] = ui.Button { id = "ws" .. n, padding = 0, radius = 5, height = 10, press_scale = .9, aria_label = "Workspace " .. n,
        width = ui.animated("ws" .. n .. ".w", on and 28 or 10, m.duration.switch, m.curve.out_cubic),
        fill = on and "primary" or "surfaceContainerHighest", hover_fill = on and "primary" or "outline",
        on_activate = ui.action("workspace", n), ui.Box { id = "hit", width = "100%", height = "100%" } }
end

local function icon(id, name)
    return ui.Text { id = id, text = name, family = ICON, font_size = 17, width = 19, height = 24, color = "onSurface" }
end

return ui.Row { id = "bar", width = "fill", height = "fill", fill = "transparent", input = "children", align = "center",
    padding_left = 12, padding_right = 12, padding_top = 6,
    ui.Row(dots),
    ui.Box { id = "left-space", width = 0, grow = 1, height = 1 },
    ui.Row(pill("clock", { padding_left = 16, padding_right = 16,
        ui.Text { id = "time", text = ui.bind("desktop.clock"), family = ROUND, font_size = 15, font_weight = 800, width = "content",
            height = 21, color = "onSurface", font_features = "tnum" } })),
    ui.Box { id = "right-space", width = 0, grow = 1, height = 1 },
    ui.Button(pill("status", { padding = 0, padding_left = 12, padding_right = 14, hover_fill = "surface", press_scale = .96,
        aria_label = "Control centre", on_activate = ui.action("panel.toggle", "centre"),
        ui.Row { id = "status-row", height = 32, gap = 8, align = "center",
            icon("wifi", "wifi"), icon("bluetooth", "bluetooth"), icon("volume", "volume_up"), icon("battery", "battery_full"),
            ui.Text { id = "battery-text", text = "86%", family = ROUND, font_size = 13, font_weight = 700, width = "content",
                height = 18, color = "onSurface" } } })),
}
