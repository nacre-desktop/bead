-- SPDX-License-Identifier: MIT
-- Demo notifications: every sender, message and number is made up. "Show all" opens the centre,
-- a card's close button dismisses it, Quiet is a plain toggle and "Clear all" empties the list.
local ITEMS = {
    { id = "m1", app = "Messages", glyph = "chat", time = "now", title = "Mira Okafor",
        body = "Proofs are in. I left two notes on the cover; lunch after the review?" },
    { id = "c1", app = "Calendar", glyph = "event", time = "in 15 min", title = "Design review",
        body = "Room 4B with Jonas, Mira and Ilse. Bring the type specimens." },
    { id = "m2", app = "Messages", glyph = "chat", time = "12 min", title = "Jonas Brandt",
        body = "Printer is fixed. The second run of the zine is on your desk." },
    { id = "b1", app = "Builds", glyph = "check_circle", time = "40 min", title = "Release build passed",
        body = "main · 214 tests · 4 m 12 s" },
    { id = "w1", app = "Weather", glyph = "rainy", time = "1 h", title = "Rain from 16:00",
        body = "Light showers until the evening. Take a coat." },
}

return {
    stores = { expanded = false, quiet = false, items = ITEMS },
    actions = {
        toggle = function(s) s.expanded = not s.expanded end,
        toggle_quiet = function(s) s.quiet = not s.quiet end,
        dismiss = function(s, id)
            local kept = {}
            for _, item in s.items do if item.id ~= id then table.insert(kept, item) end end
            s.items = kept
        end,
        clear = function(s) s.items, s.expanded = {}, false end,
    },
    computed = {},
}
