-- SPDX-License-Identifier: MIT
-- Shared look for the strip and the panel: a bold grotesque and print-style hard shadows, an `outline`
-- box set 5 px down and right behind a face that keeps its own fill and 3 px `outline` border.
local ui = require("bead.ui")
local style = { FONT = "Space Grotesk", OFFSET = 5 } -- the face falls back to the system font when missing

-- The face is `ctor(props)`, placed at the top left of a box one offset larger than it.
function style.hard(id, w, h, radius, ctor, props)
    props.position, props.left, props.top, props.width, props.height = "absolute", 0, 0, w, h
    props.radius, props.border_width, props.border_color = radius, 3, "outline"
    return ui.Box { id = id, width = w + style.OFFSET, height = h + style.OFFSET, shrink = 0,
        ui.Box { id = id .. "-ink", position = "absolute", left = style.OFFSET, top = style.OFFSET, width = w, height = h,
            radius = radius, fill = "outline" },
        ctor(props) }
end

function style.text(id, text, size, color, extra)
    local p = { id = id, text = text, family = style.FONT, font_size = size, font_weight = 600, height = math.ceil(size * 1.4),
        color = color or "onSurface" }
    for k, v in pairs(extra or {}) do p[k] = v end
    return ui.Text(p)
end

return style
