-- SPDX-License-Identifier: MIT
-- Demo player: three made-up tracks by a made-up artist. Play, skip, like, shuffle and repeat change
-- this state only; a real card would bind the `media` desktop service instead (see docs/reference/services.md).
local TRACKS = {
    { title = "Midnight Arcade", album = "Afterglow (demo)", length = "3:52", position = .38, elapsed = "1:28" },
    { title = "Chrome Horizon", album = "Afterglow (demo)", length = "4:10", position = .12, elapsed = "0:30" },
    { title = "Static Bloom", album = "Night Drive (demo)", length = "3:05", position = .71, elapsed = "2:11" },
}
local function track(s) return TRACKS[s.track] end

return {
    stores = { track = 1, playing = true, liked = true, shuffle = false, loop = true },
    actions = {
        play = function(s) s.playing = not s.playing end,
        next = function(s) s.track = s.track % #TRACKS + 1 end,
        previous = function(s) s.track = (s.track + #TRACKS - 2) % #TRACKS + 1 end,
        like = function(s) s.liked = not s.liked end,
        shuffle = function(s) s.shuffle = not s.shuffle end,
        loop = function(s) s.loop = not s.loop end,
    },
    computed = {
        title = function(s) return track(s).title end,
        album = function(s) return "Demo Artist · " .. track(s).album end,
        length = function(s) return track(s).length end,
        elapsed = function(s) return track(s).elapsed end,
        position = function(s) return track(s).position end,
    },
}
