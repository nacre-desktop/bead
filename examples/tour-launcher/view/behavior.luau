-- SPDX-License-Identifier: MIT
-- Demo catalogue and search: every app, file and command below is made up. The field starts with the demo
-- text "te" so the first look shows a filtered list; typing filters by name;
-- a category chip narrows it; Enter or a click "opens" an item, which only records its name.
local CATALOGUE = {
    { id = "terminal", name = "Terminal", kind = "apps", glyph = "terminal", recent = true },
    { id = "editor", name = "Text Editor", kind = "apps", glyph = "edit_note" },
    { id = "files", name = "Files", kind = "apps", glyph = "folder" },
    { id = "browser", name = "Browser", kind = "apps", glyph = "public" },
    { id = "music", name = "Music", kind = "apps", glyph = "music_note" },
    { id = "notes", name = "Notes", kind = "apps", glyph = "description" },
    { id = "calendar", name = "Calendar", kind = "apps", glyph = "calendar_month" },
    { id = "settings", name = "Settings", kind = "apps", glyph = "settings" },
    { id = "offsite", name = "Team offsite plan.md", kind = "files", glyph = "article", recent = true },
    { id = "thesis", name = "Thesis draft.pdf", kind = "files", glyph = "picture_as_pdf", recent = true },
    { id = "budget", name = "Budget.ods", kind = "files", glyph = "table_chart" },
    { id = "dark", name = "Toggle dark mode", kind = "commands", glyph = "dark_mode", recent = true },
    { id = "shot", name = "Take a screenshot", kind = "commands", glyph = "screenshot_region", recent = true },
    { id = "lock", name = "Lock the screen", kind = "commands", glyph = "lock" },
}
local KIND = { apps = "App", files = "File", commands = "Command" }

-- At most five rows: recent items while the field is empty, else every name containing the text.
local function results(s)
    local query, out = string.lower(s.query), {}
    for _, item in CATALOGUE do
        local match = query == "" and item.recent or (query ~= "" and string.find(string.lower(item.name), query, 1, true) ~= nil)
        if match and (s.category == "all" or s.category == item.kind) and #out < 5 then
            table.insert(out, { id = item.id, name = item.name, glyph = item.glyph, kind = KIND[item.kind], first = #out == 0 })
        end
    end
    return out
end

return {
    stores = { query = "te", category = "all", opened = "" },
    actions = {
        set_category = function(s, id) s.category = id end,
        open = function(s, id) s.opened = id end,
        open_first = function(s)
            local first = results(s)[1]
            if first then s.opened = first.id end
        end,
    },
    computed = {
        results = results,
        heading = function(s) return s.query == "" and "Recent" or "Results" end,
    },
}
