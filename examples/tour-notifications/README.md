# Tour: notification centre

![A warm editorial notification centre: espresso cards with serif names, terracotta small caps and hairline rules, grouped by app, over a canyon at sunset.](../../docs/images/tour/notifications.webp)

A notification centre in a warm editorial style. Closed, it is one toast with a "Show all" link; open, it is a dated page with the notifications grouped by app, a Quiet switch and Clear all.

```sh
bead check examples/tour-notifications
bead run examples/tour-notifications
```

- Hover a notification for its close button (`visible_on_hover`); the column's cards slide to their new places when one goes (`reflow`).
- The layer sits on the right edge, reserves no space and takes input only on its cards.
- The date comes from the `clock` desktop service; the notifications are **demo data** with made-up names.
- Style: espresso, cream and terracotta from `palette.json`; names and headlines in Fraunces, text in Inter (both OFL).
- Art: the photo is "Grand Canyon South Rim at Sunset" by Mgimelfarb, [CC0 on Wikimedia Commons](https://commons.wikimedia.org/wiki/File:Grand_Canyon_South_Rim_at_Sunset.jpg). How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
