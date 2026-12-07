-- SPDX-License-Identifier: MIT
-- Demo state: which workspace is focused. The views read it with ui.resolve_for_check, so a click rebuilds them.
return {
    stores = { focused = 2 },
    actions = {
        focus = function(s, n) s.focused = n end,
        noop = function() end,
    },
    computed = {
        -- The cursor shows on even seconds of the clock service's "HH:MM:SS" tick (and stays on without it).
        cursor_on = function(s)
            local second = tonumber(string.match(tostring(s["desktop.clock.seconds"]), "(%d+)$"))
            return second == nil or second % 2 == 0
        end,
    },
}
