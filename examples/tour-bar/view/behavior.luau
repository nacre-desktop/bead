-- SPDX-License-Identifier: MIT
-- Demo state: which workspace is focused. The views read it with ui.resolve_for_check, so a click rebuilds them.
return {
    stores = { focused = 2 },
    actions = {
        focus = function(s, n) s.focused = n end,
        noop = function() end,
    },
    computed = {},
}
