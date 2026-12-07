-- SPDX-License-Identifier: MIT
-- Demo unlock: the password is `bead`. Nothing is locked or unlocked; the message only changes. The
-- field's store ends in `.secret`, so its text stays out of traces and saved state; it starts with a
-- wrong demo password so the field shows masked dots.
return {
    stores = { ["password.secret"] = "aurora", revealed = false, message = "" },
    actions = {
        reveal = function(s) s.revealed = not s.revealed end,
        noop = function() end,
        submit = function(s)
            if s["password.secret"] == "bead" then
                s.message = "Welcome back (demo: nothing was locked)"
            else
                s.message = "Wrong password. In this demo it is bead"
            end
            s["password.secret"] = ""
        end,
    },
    computed = {
        hint = function(s) return s.message ~= "" and s.message or "Enter your password · demo password: bead" end,
    },
}
