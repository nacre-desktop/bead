// SPDX-License-Identifier: MIT
//! Reusable scrolling transcript: messages with a label, plain or Markdown text, code
//! blocks and copy actions, laid out as absolutely positioned cells and windowed to
//! what is visible. It knows nothing about any assistant or service: callers map their
//! messages to [`Entry`] values and render the cells with `kit.Transcript`.
//! Sizes, spacing and radii come from the shared size scale.
use crate::markdown::{self, Block};
use bead_render::{Primitive, Rect, Scene};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::Arc,
};

const PITCH: f32 = 1.4;
/// A text box never covers more than this many bytes, so a pixmap stays small and a
/// streaming tail re-measures only its last group.
const GROUP: usize = 1500;

/// Spacing, radii and text sizes in logical pixels from `size-scale.json`.
#[derive(Clone, Debug)]
pub struct Scale {
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub xxl: f32,
    pub radius_small: f32,
    pub body: f32,
    pub caption: f32,
    pub title: f32,
}
impl Scale {
    pub fn builtin() -> Self {
        let scale = crate::theme::current();
        let n = |group: &str, name: &str| scale[group][name].as_f64().unwrap_or(0.) as f32;
        let px = |name: &str| n("text", name) * 4. / 3.;
        Self {
            xs: n("spacing", "xs"),
            sm: n("spacing", "sm"),
            md: n("spacing", "md"),
            xxl: n("spacing", "xxl"),
            radius_small: n("radii", "small"),
            body: px("body"),
            caption: px("caption"),
            title: px("title"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Style {
    pub width: f32,
    pub sans: String,
    pub mono: String,
    pub scale: Scale,
    /// Cells farther than this outside the viewport are not materialized.
    pub overscan: f32,
}
impl Style {
    pub fn new(width: f32, sans: &str, mono: &str) -> Self {
        Self {
            width,
            sans: sans.into(),
            mono: mono.into(),
            scale: Scale::builtin(),
            overscan: 300.,
        }
    }
    fn code(&self) -> f32 {
        self.scale.body - self.scale.xs * 0.75
    }
}

/// Chooses font files that cover a scene's text (the host's font policy).
pub type Picker = Arc<dyn Fn(&Scene) -> Vec<PathBuf> + Send + Sync>;

/// B0614: widths and line counts of every meter in the process, keyed by the run and the picked
/// fonts' identity, so a new generation's meter picks its fonts as before but shapes only runs no
/// meter has measured with those fonts (a page switch measured its labels from cold).
static MEASURED: std::sync::Mutex<Option<bead_core::cache::Lru<u64, f32>>> =
    std::sync::Mutex::new(None);
#[cfg(test)]
thread_local! {
    /// Runs this thread shaped; `UNCACHED` measures every run (the reference).
    pub(crate) static SHAPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static UNCACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
fn measured(key: impl Hash, measure: impl FnOnce() -> f32) -> f32 {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hash);
    let key = hash.finish();
    let slot = || MEASURED.lock().unwrap_or_else(|p| p.into_inner());
    #[cfg(test)]
    let cached = !UNCACHED.get();
    #[cfg(not(test))]
    let cached = true;
    if cached && let Some(value) = slot().as_ref().and_then(|c| c.get(&key).copied()) {
        return value;
    }
    #[cfg(test)]
    SHAPED.set(SHAPED.get() + 1);
    let value = measure();
    let _ = slot()
        .get_or_insert_with(|| bead_core::cache::Lru::new("text-widths", 64 * 1024))
        .insert(key, value, 64);
    value
}
/// Wrapped line counts from the renderer's own shaper.
pub struct Meter {
    picker: Option<Picker>,
    fixed: Option<Vec<PathBuf>>,
    scene: RefCell<Option<Scene>>,
    covered: RefCell<BTreeSet<char>>,
    /// The picked font files' paths, lengths, mtimes and inodes: a replaced file measures again.
    fonts: std::cell::Cell<u64>,
}
impl Meter {
    pub fn new(picker: Picker) -> Self {
        Self {
            picker: Some(picker),
            fixed: None,
            scene: Default::default(),
            covered: RefCell::new((' '..='~').collect()),
            fonts: Default::default(),
        }
    }
    /// A fixed font set, for deterministic tests.
    pub fn fixed(fonts: Vec<PathBuf>) -> Self {
        Self {
            picker: None,
            fixed: Some(fonts),
            scene: Default::default(),
            covered: RefCell::new((' '..='~').collect()),
            fonts: Default::default(),
        }
    }
    fn prepare(&self, text: &str, families: [&str; 2]) {
        let mut covered = self.covered.borrow_mut();
        let mut fresh = false;
        for c in text.chars() {
            if !c.is_control() && covered.len() < 4096 && covered.insert(c) {
                fresh = true;
            }
        }
        let built = self.scene.borrow().is_some();
        if built && (self.fixed.is_some() || !fresh) {
            return;
        }
        let mut scene = Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 0,
            asset_data: Default::default(),
            clips: Default::default(),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![],
            width: 1.,
            slide: None,
            primitives: vec![],
            offset: (0., 0.),
            bounds: Rect::new(0., 0., 1., 1.),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        scene.font_files = match (&self.fixed, &self.picker) {
            (Some(fonts), _) => fonts.clone(),
            (None, Some(picker)) => {
                for family in families {
                    scene.primitives.push(Primitive::Text {
                        weight: 400,
                        align: None,
                        rect: Rect::new(0., 0., 100., 20.),
                        text: covered.iter().collect(),
                        family: crate::text_style::family(family),
                        size: 16.,
                        color: [0; 4],
                        shadow: None,
                        features: Vec::new(),
                    });
                }
                picker(&scene)
            }
            _ => vec![],
        };
        let mut fonts = std::collections::hash_map::DefaultHasher::new();
        for path in &scene.font_files {
            path.hash(&mut fonts);
            if let Ok(file) = std::fs::metadata(path) {
                use std::os::unix::fs::MetadataExt;
                (file.len(), file.modified().ok(), file.dev(), file.ino()).hash(&mut fonts);
            }
        }
        self.fonts.set(fonts.finish());
        *self.scene.borrow_mut() = Some(scene);
    }
    /// Drawn lines for `text` at `width`. Measured slightly narrower than painted so a
    /// different output scale can never wrap into an unreserved extra line.
    pub fn lines(&self, text: &str, family: &str, size: f32, width: f32) -> usize {
        self.prepare(text, [family, family]);
        let family = crate::text_style::family(family);
        let size = crate::text_style::size(size, &family);
        let key = (
            0u8,
            self.fonts.get(),
            text,
            &family,
            size.to_bits(),
            width.to_bits(),
        );
        measured(key, || {
            self.scene.borrow().as_ref().map_or(1, |scene| {
                bead_render::text_lines(scene, text, &family, size, width * 0.98).unwrap_or(1)
            }) as f32
        }) as usize
    }
    /// Unwrapped label width, using the same selected fonts and text-size offset as painting.
    pub fn width(
        &self,
        text: &str,
        family: &str,
        size: f32,
        weight: u16,
        features: &[([u8; 4], u16)],
    ) -> f32 {
        self.prepare(text, [family, family]);
        let family = crate::text_style::family(family);
        let size = crate::text_style::size(size, &family);
        let key = (
            1u8,
            self.fonts.get(),
            text,
            &family,
            size.to_bits(),
            weight,
            features,
        );
        measured(key, || {
            self.scene.borrow().as_ref().map_or(0., |scene| {
                bead_render::text_width_styled(scene, text, (&family, weight, features), size)
                    .unwrap_or(0.)
            })
        })
    }
    /// Pixel height of `text`, honouring the host's text-size offset.
    pub fn height(&self, text: &str, family: &str, size: f32, width: f32) -> f32 {
        let drawn = crate::text_style::size(size, &crate::text_style::family(family));
        self.lines(text, family, size, width) as f32 * drawn * PITCH
    }
    pub fn release(&self) {
        *self.scene.borrow_mut() = None;
    }
}

/// One message to show. Colour and fill values are palette role names.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Stable, digit/letter key; also scopes the cell ids.
    pub key: String,
    pub label: String,
    pub fill: String,
    pub text: String,
    pub markdown: bool,
    /// Buttons under the message: (label, action argument).
    pub actions: Vec<(String, String)>,
    /// For Markdown: (button label, action prefix); one button per closed code block,
    /// with argument `{prefix}:{key}:{index}`.
    pub code_action: Option<(String, String)>,
    /// Right-align the message in the row (a user message); false keeps it at the left edge.
    pub align_end: bool,
    /// Widest the message may be, as a fraction of the row (0.88 = 88 %); 0 or at least 1 means the full row.
    pub max_width: f32,
}
impl Entry {
    /// The message's own width and its left offset in a row `full` wide.
    fn span(&self, full: f32) -> (f32, f32) {
        let width = if self.max_width > 0. && self.max_width < 1. {
            (full * self.max_width).floor()
        } else {
            full
        };
        (width, if self.align_end { full - width } else { 0. })
    }
    /// Top of the content: below the label band, or the plain padding when there is no label.
    fn top(&self, s: &Scale) -> f32 {
        if self.label.is_empty() {
            s.md
        } else {
            s.md * 2. + s.xs + 1.
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Fill,
    Text,
    Button,
}
#[derive(Clone, Debug)]
struct Cell {
    id: String,
    kind: Kind,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    text: String,
    size: f32,
    mono: bool,
    color: String,
    fill: String,
    radius: f32,
    action: String,
}
impl Cell {
    fn at(id: String, kind: Kind, x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            id,
            kind,
            x,
            y,
            w,
            h,
            text: String::new(),
            size: 0.,
            mono: false,
            color: "onSurface".into(),
            fill: "surfaceContainer".into(),
            radius: 0.,
            action: String::new(),
        }
    }
}
struct Laid {
    cells: Vec<Cell>,
}

fn groups(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while rest.len() > GROUP {
        let mut cut = GROUP;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let at = rest[..cut]
            .rfind('\n')
            .or_else(|| rest[..cut].rfind(char::is_whitespace))
            .map_or(cut, |i| i + 1);
        out.push(&rest[..at]);
        rest = &rest[at..];
    }
    out.push(rest);
    out
}

struct Flow<'a> {
    meter: &'a Meter,
    style: &'a Style,
    cells: Vec<Cell>,
    id: &'a str,
    y: f32,
}
impl Flow<'_> {
    fn next_id(&self) -> String {
        format!("{}:{}", self.id, self.cells.len())
    }
    /// Stacked text boxes for `text`; returns the height used.
    fn text(&mut self, x: f32, width: f32, text: &str, size: f32, mono: bool, color: &str) -> f32 {
        let family = if mono {
            &self.style.mono
        } else {
            &self.style.sans
        }
        .clone();
        let mut used = 0.;
        for group in groups(text) {
            let group = group.trim_end_matches('\n');
            let h = self.meter.height(group, &family, size, width);
            let mut cell = Cell::at(self.next_id(), Kind::Text, x, self.y + used, width, h);
            cell.text = group.to_owned();
            cell.size = size;
            cell.mono = mono;
            cell.color = color.into();
            self.cells.push(cell);
            used += h;
        }
        used
    }
    fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, fill: &str, radius: f32) {
        let mut cell = Cell::at(self.next_id(), Kind::Fill, x, y, w, h);
        cell.fill = fill.into();
        cell.radius = radius;
        self.cells.push(cell);
    }
}

fn lay(meter: &Meter, style: &Style, entry: &Entry, blocks: &[Block]) -> Laid {
    let (width, shift) = entry.span(style.width);
    let style = &Style {
        width,
        ..style.clone()
    };
    let s = &style.scale;
    let (pad, body, small) = (s.md, s.body, s.caption - s.xs / 3.);
    let inner = style.width - 2. * pad;
    let mut flow = Flow {
        meter,
        style,
        cells: Vec::new(),
        id: &entry.key,
        y: entry.top(s),
    };
    // The bubble comes first so it paints under everything; its height is patched last.
    flow.fill(0., 0., style.width, 0., &entry.fill, s.md + s.xs / 4.);
    if !entry.label.is_empty() {
        let mut label = Cell::at(
            flow.next_id(),
            Kind::Text,
            pad,
            pad * 0.75,
            inner,
            small * 1.4,
        );
        label.text = entry.label.clone();
        label.size = small;
        label.color = "primary".into();
        flow.cells.push(label);
    }
    if !entry.markdown {
        let used = flow.text(pad, inner, &entry.text, body, false, "onSurface");
        flow.y += used;
    } else {
        let mut first = true;
        for block in blocks.iter().cloned() {
            if !first {
                flow.y += s.sm;
            }
            first = false;
            let used = match block {
                Block::Paragraph(text) => flow.text(pad, inner, &text, body, false, "onSurface"),
                Block::Heading(level, text) => {
                    let size = body + [4., 3., 1.][usize::from(level.min(3)) - 1];
                    flow.text(pad, inner, &text, size, false, "onSurface")
                }
                Block::Item {
                    depth,
                    marker,
                    text,
                } => {
                    let indent = pad + f32::from(depth) * (s.md + s.xs);
                    let mut cell = Cell::at(
                        flow.next_id(),
                        Kind::Text,
                        indent,
                        flow.y,
                        s.xxl,
                        body * PITCH,
                    );
                    cell.text = marker;
                    cell.size = body;
                    cell.color = "primary".into();
                    flow.cells.push(cell);
                    flow.text(
                        indent + s.xxl - s.xs,
                        inner - indent + pad - s.xxl + s.xs,
                        &text,
                        body,
                        false,
                        "onSurface",
                    )
                }
                Block::Quote(text) => {
                    let top = flow.y;
                    let used = flow.text(
                        pad + s.md + s.xs,
                        inner - s.md - s.xs + s.xs,
                        &text,
                        body,
                        false,
                        "onSurfaceVariant",
                    );
                    flow.fill(pad, top, s.xs - 1., used, "outline", 1.);
                    used
                }
                Block::Code(text) => {
                    let top = flow.y;
                    let at = flow.cells.len();
                    flow.fill(pad, top, inner, 0., "surfaceContainerHigh", s.radius_small);
                    flow.y += s.sm;
                    let code = style.code();
                    let used = flow.text(
                        pad + s.sm,
                        inner - 2. * s.sm,
                        &text,
                        code,
                        true,
                        "onSurface",
                    );
                    flow.cells[at].h = used + 2. * s.sm;
                    flow.y = top;
                    used + 2. * s.sm
                }
                Block::Rule => {
                    flow.fill(pad, flow.y + s.xs, inner, 1., "outlineVariant", 0.);
                    s.sm + 1.
                }
            };
            flow.y += used;
        }
    }
    let end = flow.y;
    let mut buttons = entry.actions.clone();
    if entry.markdown
        && let Some((label, prefix)) = &entry.code_action
    {
        for index in 0..markdown::code_blocks(&entry.text).len() {
            buttons.push((label.clone(), format!("{prefix}:{}:{index}", entry.key)));
        }
    }
    let button_h = s.xxl + 2.5 * s.xs;
    let mut x = 0.;
    let mut button_y = end + s.xs + 1.;
    if !buttons.is_empty() {
        for (label, action) in buttons {
            let width =
                (meter.width(&label, &style.sans, body, 400, &[]) + s.xxl + s.sm).min(style.width);
            if x > 0. && x + width > style.width {
                x = 0.;
                button_y += button_h + s.xs + 1.;
            }
            let mut cell = Cell::at(flow.next_id(), Kind::Button, x, button_y, width, button_h);
            cell.text = label;
            cell.action = action;
            cell.size = body;
            flow.cells.push(cell);
            x += width + s.xs + 1.;
        }
    }
    let height = button_y + button_h + pad - 1.;
    flow.cells[0].h = height;
    for cell in &mut flow.cells {
        cell.x += shift;
    }
    Laid { cells: flow.cells }
}

fn text_height(meter: &Meter, style: &Style, text: &str, size: f32, mono: bool, width: f32) -> f32 {
    let family = if mono { &style.mono } else { &style.sans };
    groups(text)
        .into_iter()
        .map(|group| meter.height(group.trim_end_matches('\n'), family, size, width))
        .sum()
}

/// Measure row geometry without allocating scene cells. This lets `window` build cells
/// only for rows near the viewport while retaining exact extent and stable scroll offsets.
fn measure(meter: &Meter, style: &Style, entry: &Entry, blocks: &[Block]) -> f32 {
    let style = &Style {
        width: entry.span(style.width).0,
        ..style.clone()
    };
    let s = &style.scale;
    let (pad, body) = (s.md, s.body);
    let inner = style.width - 2. * pad;
    let mut y = entry.top(s);
    if !entry.markdown {
        y += text_height(meter, style, &entry.text, body, false, inner);
    } else {
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 {
                y += s.sm;
            }
            y += match block {
                Block::Paragraph(text) => text_height(meter, style, text, body, false, inner),
                Block::Heading(level, text) => {
                    let size = body + [4., 3., 1.][usize::from((*level).min(3)) - 1];
                    text_height(meter, style, text, size, false, inner)
                }
                Block::Item { depth, text, .. } => {
                    let indent = pad + f32::from(*depth) * (s.md + s.xs);
                    (body * PITCH).max(text_height(
                        meter,
                        style,
                        text,
                        body,
                        false,
                        inner - indent + pad - s.xxl + s.xs,
                    ))
                }
                Block::Quote(text) => text_height(meter, style, text, body, false, inner - s.md),
                Block::Code(text) => {
                    text_height(meter, style, text, style.code(), true, inner - 2. * s.sm)
                        + 2. * s.sm
                }
                Block::Rule => s.sm + 1.,
            };
        }
    }

    let code_buttons = if entry.markdown {
        blocks
            .iter()
            .filter(|block| matches!(block, Block::Code(_)))
            .count()
    } else {
        0
    };
    let button_count = entry.actions.len()
        + if entry.code_action.is_some() {
            code_buttons
        } else {
            0
        };
    let button_h = s.xxl + 2.5 * s.xs;
    let mut button_y = y + s.xs + 1.;
    let mut x = 0.;
    if button_count > 0 {
        for label in entry.actions.iter().map(|(label, _)| label.as_str()).chain(
            entry
                .code_action
                .iter()
                .flat_map(|(label, _)| std::iter::repeat_n(label.as_str(), code_buttons)),
        ) {
            let width =
                (meter.width(label, &style.sans, body, 400, &[]) + s.xxl + s.sm).min(style.width);
            if x > 0. && x + width > style.width {
                x = 0.;
                button_y += button_h + s.xs + 1.;
            }
            x += width + s.xs + 1.;
        }
    }
    button_y + button_h + pad - 1.
}

struct CachedRow {
    fingerprint: u64,
    height: f32,
    markdown: Vec<Block>,
    cells: Option<Laid>,
}

/// Layout cache and window for one transcript.
pub struct Transcript {
    style: Style,
    meter: Meter,
    rows: HashMap<String, CachedRow>,
    order: Vec<(f32, String)>,
    extent: f32,
}
impl Transcript {
    pub fn new(style: Style, meter: Meter) -> Self {
        Self {
            style,
            meter,
            rows: HashMap::new(),
            order: Vec::new(),
            extent: 0.,
        }
    }
    pub fn style(&self) -> &Style {
        &self.style
    }
    pub fn meter(&self) -> &Meter {
        &self.meter
    }
    /// Measure row extents; unchanged messages reuse their cached markdown and height.
    /// Scene cells are built lazily by `window` for visible rows only.
    pub fn layout(&mut self, entries: &[Entry]) -> f32 {
        let mut seen = BTreeSet::new();
        self.order.clear();
        let mut y = 0.;
        for entry in entries {
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            (
                &entry.text,
                &entry.label,
                &entry.fill,
                entry.markdown,
                &entry.actions,
                &entry.code_action,
                entry.align_end,
                entry.max_width.to_bits(),
                self.style.width.to_bits(),
            )
                .hash(&mut hash);
            let hash = hash.finish();
            let height = match self.rows.get(&entry.key) {
                Some(row) if row.fingerprint == hash => row.height,
                _ => {
                    let markdown = if entry.markdown {
                        markdown::parse(&entry.text)
                    } else {
                        Vec::new()
                    };
                    let height = measure(&self.meter, &self.style, entry, &markdown);
                    self.rows.insert(
                        entry.key.clone(),
                        CachedRow {
                            fingerprint: hash,
                            height,
                            markdown,
                            cells: None,
                        },
                    );
                    height
                }
            };
            seen.insert(entry.key.clone());
            self.order.push((y, entry.key.clone()));
            y += height + self.style.scale.md;
        }
        self.rows.retain(|key, _| seen.contains(key));
        self.extent = if self.order.is_empty() {
            0.
        } else {
            y - self.style.scale.md
        };
        self.extent
    }
    /// Cells overlapping `[scroll - overscan, scroll + height + overscan]`, as model rows.
    /// Off-window scene cells are retired after each projection; measured row heights and
    /// parsed Markdown remain cached for stable extent and fast reversals.
    pub fn window(&mut self, scroll: f32, height: f32, entries: &[Entry]) -> Vec<Value> {
        let (low, high) = (
            scroll - self.style.overscan,
            scroll + height + self.style.overscan,
        );
        let entries: HashMap<&str, &Entry> = entries
            .iter()
            .map(|entry| (entry.key.as_str(), entry))
            .collect();
        let mut out = Vec::new();
        let mut visible = BTreeSet::new();
        let meter = &self.meter;
        let style = &self.style;
        for (top, key) in &self.order {
            let Some(row) = self.rows.get_mut(key) else {
                continue;
            };
            if top + row.height < low || *top > high {
                continue;
            }
            let Some(entry) = entries.get(key.as_str()).copied() else {
                continue;
            };
            visible.insert(key.clone());
            let laid = row
                .cells
                .get_or_insert_with(|| lay(meter, style, entry, &row.markdown));
            for c in &laid.cells {
                out.push(json!({
                    "id": c.id,
                    "k": match c.kind { Kind::Fill => "fill", Kind::Text => "text", Kind::Button => "button" },
                    "x": c.x, "y": c.y + top, "w": c.w, "h": c.h,
                    "t": c.text, "s": c.size,
                    "f": if c.mono { &self.style.mono } else { &self.style.sans },
                    "c": c.color, "b": c.fill, "r": c.radius, "a": c.action,
                }));
            }
        }
        for (key, row) in &mut self.rows {
            if !visible.contains(key) {
                row.cells = None;
            }
        }
        out
    }
    #[cfg(test)]
    pub(crate) fn materialized_rows(&self) -> usize {
        self.rows.values().filter(|row| row.cells.is_some()).count()
    }
    /// Drop caches and fonts (the panel is closed).
    pub fn release(&mut self) {
        self.rows.clear();
        self.order.clear();
        self.extent = 0.;
        self.meter.release();
    }
}
