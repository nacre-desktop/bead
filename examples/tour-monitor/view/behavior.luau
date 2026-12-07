-- SPDX-License-Identifier: MIT
-- The monitor shows fixed demo readings; the only state is which process row is selected.
-- A real widget would feed these from declared commands (`[commands.NAME]`, see docs/reference/manifest.md).
return {
    stores = { selected = "cargo" },
    actions = { select = function(s, id) s.selected = id end },
    computed = {},
}
