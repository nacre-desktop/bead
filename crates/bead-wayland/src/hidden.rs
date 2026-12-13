// SPDX-License-Identifier: MIT
//! Shell-wide hide: destroy every bar and panel layer surface, keep all view state,
//! and recreate them on show. Destroying drops the exclusive zone, input region and
//! keyboard focus together, so windows regain the space. Layer-shell resets a merely
//! unmapped surface to its initial state, so recreating through `add_output` (the
//! start-up and hot-plug path) is the one place that owns anchors, size and margins.
//! Wallpaper surfaces are separate and untouched.
use super::*;
/// App mode never creates the bar-shaped primary surface, whatever the shell control says.
pub(super) fn bar_off(app_mode: bool, control: &dyn ShellControl) -> bool {
    app_mode || !control.bar_enabled()
}
impl App {
    pub(super) fn set_hidden(&mut self, hidden: bool) {
        if self.hidden == hidden {
            return;
        }
        if hidden {
            // B0547: a drag ends as its release would, then the layer pearls go.
            self.hide_pearls();
        }
        self.hidden = hidden;
        if hidden {
            self.release_overlay();
            // B0518: app groups close (and park) rather than survive a hide in their own layers.
            self.hide_groups();
        }
        self.rebuild_surfaces();
        if !hidden {
            // B0547: above the bars and lips: the pearls the hide shelved, those an unplug took
            // meanwhile, then the groups it closed.
            self.show_pearls();
            self.restore_pearls();
            self.show_groups();
        }
    }
    /// A persistent "no bar" state, separate from the hide toggle: bar surfaces are
    /// not created while off, panel surfaces still are.
    pub(super) fn set_bar_off(&mut self, off: bool) {
        if self.bar_off != off {
            self.bar_off = off;
            self.rebuild_surfaces();
        }
    }
    /// Destroy every layer surface and recreate those the current state allows.
    fn rebuild_surfaces(&mut self) {
        // The resident's catcher record goes with its surfaces (a hidden shell has no catcher).
        drop(self.panel.dismiss.take());
        // B0540: the lip tab's parent, the panel surface, goes here; a stale tab blocks the next.
        self.lip_tab_detach();
        self.surfaces.clear();
        // Edge surfaces are recreated after the bars: later surfaces stack above earlier
        // ones in a layer, and a lip must sit above the bar's frame tiles.
        self.edge_surfaces.clear();
        if self.hidden {
            // B0547: the layer a pearl docked at the hide left covers a resident that draws no more.
            if let Some((_, cover)) = &mut self.panel.cover {
                cover.clear();
            }
            self.panel.dock_transition = None; // it shows docked, at rest
            return;
        }
        let keyboard_dismiss = self.panel.target
            && self
                .panel
                .spec
                .as_ref()
                .is_some_and(|spec| spec.keyboard_focus);
        if keyboard_dismiss && let Some(output) = self.panel.output.clone() {
            self.create_dismiss(&output);
        }
        let qh = self.qh.clone();
        let outputs: Vec<_> = self.output.outputs().collect();
        for output in outputs {
            self.add_output(&qh, output);
        }
        self.sync_edges();
    }
}
impl App {
    /// A [`ShellControl`] answer changed: bar presence, a now-forbidden open panel,
    /// or the decoration variant.
    pub(super) fn apply_control(&mut self) {
        let Some(control) = self.options.control.clone() else {
            return;
        };
        self.set_bar_off(bar_off(self.options.app.is_some(), &*control));
        #[cfg(feature = "native-gl")]
        self.set_wallpaper_warm(control.wallpaper_warm());
        if self.panel.target
            && self
                .panel
                .name
                .as_deref()
                .is_some_and(|name| !control.panel_allowed(name))
        {
            self.close_panel();
        }
        self.close_groups(|name| control.panel_allowed(name));
        // The bar's thickness follows the frame settings live.
        let thickness = self.bar_thickness();
        for surface in self.surfaces.iter().filter(|s| !s.companion) {
            if self.options.bar {
                let size = self.bar_size();
                surface.layer.set(layer_role::LayerState {
                    size,
                    exclusive_zone: thickness as i32,
                    ..surface.layer.state()
                });
                surface.layer.commit();
            }
        }
        self.sync_edges();
        self.desk.stale = true; // the lips the catchers leave holes for may have moved
        self.sync_decoration_variant();
    }
    /// Re-rasters the decoration tiles when the control's variant moved (B0362). Inside a palette
    /// tween (about 1 s at most) every variant change waits for its end, so a tween rasters once.
    pub(super) fn sync_decoration_variant(&mut self) {
        let Some(control) = self.options.control.clone() else {
            return;
        };
        let variant = control.decoration_variant();
        if decoration_resync(
            self.palette_tween.is_some(),
            variant,
            self.decoration_variant,
        ) {
            self.decoration_variant = variant;
            if let Err(error) = self.sync_all_decorations_in(true) {
                eprintln!("DECORATION_ERROR {error}");
            }
        }
    }
}
fn decoration_resync(tween: bool, variant: u64, seen: u64) -> bool {
    !tween && variant != seen
}
#[cfg(test)]
mod tests {
    use super::*;
    struct BarOn(bool);
    impl ShellControl for BarOn {
        fn watch(&self, _: Box<dyn Fn() + Send + Sync>) {}
        fn bar_enabled(&self) -> bool {
            self.0
        }
    }
    #[test]
    fn app_mode_keeps_the_bar_off_whatever_the_control_says() {
        assert!(bar_off(true, &BarOn(true)));
        assert!(bar_off(true, &BarOn(false)));
        assert!(!bar_off(false, &BarOn(true)));
        assert!(bar_off(false, &BarOn(false)));
    }
    #[test]
    fn decorations_resync_once_after_the_tween_not_during_it() {
        // 20 steps bump the variant: nothing syncs mid-tween, one sync at the end.
        let syncs = (1..=20)
            .filter(|&v| decoration_resync(v < 20, v, v - 1))
            .count();
        assert_eq!(syncs, 1);
        assert!(!decoration_resync(false, 5, 5), "no change, no sync");
        assert!(decoration_resync(false, 6, 5), "no tween: at once");
    }
}
