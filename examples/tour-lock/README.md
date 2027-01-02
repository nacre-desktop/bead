# Tour: lock screen

![A lock screen: a thin oversized clock and date over a dark room with a forest outside its windows, with a frosted card holding an avatar, a name and a masked password field.](../../docs/images/tour/lock.webp)

A lock screen look in smoked glass: the photo fills the window, a vignette darkens the edges, and a thin oversized clock sits over a frosted card with an avatar, a masked password field and a status line.

```sh
bead check examples/tour-lock
bead run examples/tour-lock
```

- It is a window: make it fullscreen for the full effect. **It locks nothing**: folder apps have no session-lock surface, so this shows the look only.
- The demo password is `bead`; the field starts with a wrong one so it shows masked dots. Its store ends in `.secret`, so its text stays out of traces and saved state (`kit.PasswordField`).
- The clock and the date come from the `clock` desktop service. The user, media line and battery are **demo data**.
- Style: smoked glass over the photo, aurora greens and violets from `palette.json`; the face is Inter (OFL).
- Art: `view/aurora.jpg` is "Aurora in Fairbanks" by Karthik Sridharan, [CC0 on Wikimedia Commons](https://commons.wikimedia.org/wiki/File:Aurora_in_Fairbanks.jpg), cropped to 16:9. The picture above shows the app with another wallpaper in its place, Mirror by [Lifeline](https://www.pixiv.net/en/artworks/80440526), which is not part of Bead. How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
