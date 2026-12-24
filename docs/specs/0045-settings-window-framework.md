# Window framework

`bead-wayland::Options::window` optionally configures an on-demand xdg toplevel through `WindowSpec`. Hosts build it with `WindowSpec::new(app_id, title, size, fallback, factory)` and then assign the optional fields (see [0262](0262-non-exhaustive.md)). The current spec supplies:

- `app_id` and `title` for window identity;
- `command_targets` for the exact commands dispatched to its source;
- initial logical `size` and `min_size`. An axis the compositor leaves to the client takes `size` clamped to xdg-shell's `configure_bounds` (the work area; a zero bound is unknown), and `min_size` wins over both (B0385); an axis the compositor sizes (a tiled column) is taken as is, even below `min_size` (B0399);
- optional `size_for_output` and `on_resize` host callbacks;
- a fallback scene, a `factory` with the shape `&[serde_json::Value] -> Result<Box<dyn SceneSource>, String>`, and a `model` mapper with the shape `&[serde_json::Value] -> BTreeMap<String, bead_core::Value>` that turns arguments into a store patch for an already-open window.

The framework owns window configure/resize, rendering, input routing, and close lifecycle. Keyboard, pointer, scroll, and cursor events use the same `UiEvent` model as panels. Closing retires the window's source, renderer, and buffers; a window is created only when opened. Hosts own route names, settings schemas, persistence, and process policy.

A window's preferred-scale and configure handlers only mark its relayout due; the first mark queues one event-loop idle, which runs after every event of that dispatch and posts one `Relayout` at the latest size and scale, so a scale step that sends both together (sway) lays out and draws in full once instead of first drawing a stale full frame at the old size (B0631: scale-phase main-thread cycles -42 % hello-window, -48 % kit-gallery, -47 % graph-demo).
