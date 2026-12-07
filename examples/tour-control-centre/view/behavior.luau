-- SPDX-License-Identifier: MIT
-- Demo quick settings: every toggle, level and mode below is local state with made-up values.
-- A real control centre would bind the `network_devices`, `bluetooth_devices`, `audio` and `power`
-- desktop services instead (see docs/reference/services.md).
return {
    stores = { workspace = 2, wifi = true, bluetooth = true, focus = false, night = true, brightness = 70, volume = 45,
        mode = "balanced", playing = true },
    actions = {
        workspace = function(s, n) s.workspace = n end,
        toggle = function(s, key) s[key] = not s[key] end,
        set_brightness = function(s, v) s.brightness = v end,
        set_volume = function(s, v) s.volume = v end,
        set_mode = function(s, id) s.mode = id end,
        play = function(s) s.playing = not s.playing end,
        noop = function() end,
    },
    computed = {
        brightness_text = function(s) return tostring(s.brightness) .. "%" end,
        volume_text = function(s) return tostring(s.volume) .. "%" end,
    },
}
