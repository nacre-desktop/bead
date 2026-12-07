-- SPDX-License-Identifier: MIT
-- Demo state: the last app a tile asked for. A real dock would launch it through a declared command.
return {
    stores = { opened = "" },
    actions = { open = function(s, id) s.opened = id end },
    computed = {},
}
