// SPDX-License-Identifier: MIT
//! Retained subtree ownership and immutable local rasters, independent of pose/clip.
use crate::{
    CpuRenderer, Damage, PixelFormat, Primitive, Rect, Renderer, Result, Scene, ShmTarget,
    damage::KEYS, stretch_index,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    hash::{BuildHasher, Hash, Hasher},
    path::PathBuf,
    sync::{Arc, OnceLock, Weak},
};
use tiny_skia::{
    FillRule, Mask, Paint, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Stroke, Transform,
};

// Bound each prepared frame at 68 MiB; old and candidate frames may overlap until presentation.
// The 136 MiB per-owner overlap cap leaves the independent process-wide cap unchanged.
pub(crate) const STEADY_RASTER_LIMIT: usize = 68 * bead_core::cache::MIB;
const LIVE_RASTER_LIMIT: usize = 2 * STEADY_RASTER_LIMIT;
/// B0551: GL's usual MAX_TEXTURE_SIZE (16384), less the pixel `dimensions` may round up.
const MAX_TEXTURE_SIDE: f32 = 16383.;
/// B0318: rasters one prepare may hold uncharged after admission refused them (one 4K-class image).
const TRANSIENT_RASTER_LIMIT: usize = 24 * bead_core::cache::MIB;
/// B0628: the raster store's cap at scale 1; a scale's cap grows with its area (2.25 MiB at 1.5).
const STORE_LIMIT: usize = bead_core::cache::MIB;
/// B0628: one scale's stored rasters (pixels and origin) by content key.
type Store = bead_core::cache::Lru<u64, (Arc<Pixmap>, (u32, u32))>;

fn validate_frame_rasters(items: &[Item]) -> Result<()> {
    let bytes = items
        .iter()
        .filter_map(|item| item.raster.as_ref())
        .try_fold(0usize, |total, raster| {
            total.checked_add(raster.pixels.data().len())
        })
        .ok_or("candidate retained rasters overflow")?;
    let mut seen = BTreeSet::new();
    let upload_bytes = items
        .iter()
        .filter_map(|item| item.image.as_ref())
        .filter(|image| seen.insert(Arc::as_ptr(image) as usize))
        .try_fold(0usize, |total, image| {
            let upload = image.upload.lock().map_err(|_| "image upload poisoned")?;
            total
                .checked_add(
                    upload
                        .as_ref()
                        .map_or(0, |upload| upload.pixels.data().len()),
                )
                .ok_or("image upload bytes overflow")
        })?;
    let bytes = bytes
        .checked_add(upload_bytes)
        .ok_or("image frame bytes overflow")?;
    if bytes > STEADY_RASTER_LIMIT {
        let mut kind_bytes = [0usize; 4];
        let mut largest = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let Some(raster) = &item.raster else { continue };
            let kind = match &item.primitive {
                Primitive::Image { .. } => 0,
                Primitive::Text { .. } => 1,
                Primitive::Shadow { .. } => 2,
                _ => 3,
            };
            let size = raster.pixels.data().len();
            kind_bytes[kind] += size;
            largest.push((
                size,
                index,
                raster.pixels.width(),
                raster.pixels.height(),
                kind,
            ));
        }
        largest.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
        let largest = largest
            .iter()
            .take(3)
            .map(|(size, index, width, height, kind)| {
                format!(
                    "{}#{index}={width}x{height}/{size}",
                    ["Image", "Text", "Shadow", "Other"][*kind]
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        return Err(format!(
            "candidate retained rasters exceed steady cache budget: total={bytes}, Image={}, Text={}, Shadow={}, Other={}, largest=[{largest}]",
            kind_bytes[0], kind_bytes[1], kind_bytes[2], kind_bytes[3]
        )
        .into());
    }
    Ok(())
}

/// B0419: each moving scroll plane (interest wider than its clip): its content range and interest.
fn moving_planes(scene: &Scene) -> Vec<(std::ops::Range<usize>, Rect)> {
    let moving = scene.layers.iter().filter_map(|layer| {
        let plane = layer.scroll.filter(|p| p.interest != p.clip)?;
        Some((layer.own.end..layer.subtree_end, plane.interest))
    });
    moving.collect()
}

/// Only immutable image/text rasters wholly outside a persistent clip are omitted.
/// Reveal-window clips are animated poses and must never decide raster lifetime.
/// B0419: the content of a moving plane (the innermost) is held to its interest area instead.
fn raster_hidden_by_own_clip(
    scene: &Scene,
    index: usize,
    primitive: &Primitive,
    planes: &[(std::ops::Range<usize>, Rect)],
) -> bool {
    if !matches!(primitive, Primitive::Image { .. } | Primitive::Text { .. }) {
        return false;
    }
    let plane = planes.iter().rev().find(|p| p.0.contains(&index));
    let Some(clip) = plane.map(|p| &p.1).or(scene.clips.get(&index)) else {
        return false;
    };
    let offset = scene.content_offset(index);
    let bounds = rect(primitive).translated(offset.0, offset.1);
    let clip = clip.translated(offset.0, offset.1);
    let visible = bounds.intersect(clip);
    visible.w <= 0. || visible.h <= 0.
}

/// A caller-supplied prepared pose may be reused only if its image/text raster
/// attachments still match the scene's persistent clipping state.
fn prepared_rasters_match_visibility(scene: &Scene, frame: &Frame) -> bool {
    // Imported frames can intentionally have a different item vector than
    // the source scene. Preserve that existing path; visibility correspondence
    // is only defined for the generated one-item-per-primitive frame.
    let planes = moving_planes(scene);
    frame.items.len() != scene.primitives.len()
        || scene
            .primitives
            .iter()
            .enumerate()
            .all(|(index, primitive)| {
                if matches!(primitive, Primitive::Image { .. } | Primitive::Text { .. }) {
                    let should_have_raster =
                        !raster_hidden_by_own_clip(scene, index, primitive, &planes);
                    let has =
                        frame.items[index].raster.is_some() || frame.items[index].image.is_some();
                    // B0377: a zero-opacity image may come without one (its payload prefetches).
                    has == should_have_raster || (!has && primitive.opacity() <= 0.)
                } else {
                    true
                }
            })
}

#[derive(Clone)]
pub struct Raster {
    pub pixels: Arc<Pixmap>,
    /// Integer pixels trimmed from the original raster's left/top edges.
    pub origin: (u32, u32),
    pub key: u64,
    pub base_key: Option<u64>,
    /// Includes removed texels beyond the current extent; uploads must clip.
    pub changed: Damage,
    /// B0428: drawn at its item's rect size, these texels at each end kept (`stretch_index`).
    pub(crate) stretch: Option<u32>,
    pub(crate) _charge: bead_core::cache::Charge,
}
impl Raster {
    /// The drawn size in pixels: the raster's own, or its item's rect for a stretched one.
    pub(crate) fn extent(&self, rect: Rect, scale: f32) -> (u32, u32) {
        self.stretch
            .map_or((self.pixels.width(), self.pixels.height()), |_| {
                crate::dimensions(rect, scale)
            })
    }
}
/// B0622: the texel at `(x, y)` of a `w` x `h` draw of `pixels`, through per-axis `stretch_index`
/// maps when it is stretched (`Raster::stretch`), as paint gathers it and `nine_copies` copies it.
fn drawn_texels(
    pixels: &Pixmap,
    stretch: Option<u32>,
    (w, h): (u32, u32),
) -> impl Fn(u32, u32) -> [u8; 4] + '_ {
    let map = |n: u32, s: u32| -> Vec<usize> {
        let at = |i| stretch.map_or(i, |cut| stretch_index(i, n, s, cut)) as usize;
        (0..n).map(at).collect()
    };
    let (xs, ys) = (map(w, pixels.width()), map(h, pixels.height()));
    move |x, y| {
        let i = (ys[y as usize] * pixels.width() as usize + xs[x as usize]) * 4;
        std::array::from_fn(|c| pixels.data()[i + c])
    }
}
/// Worker-prepared image pixels are consumed after upload; the immutable recipe
/// survives context recreation without retaining a second decoded copy.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ImagePolicy {
    #[default]
    Dense,
    UploadOnly,
    /// Presentation may create recipes, but only the resource worker decodes.
    DeferredUpload,
}
pub(crate) struct AssetLease {
    bytes: Arc<[u8]>,
    _charge: bead_core::cache::Charge,
}
pub struct ImagePayload {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub native_cover: bool,
    primitive: Primitive,
    encoded: Arc<AssetLease>,
    scale: f32,
    pub(crate) upload: std::sync::Mutex<Option<UploadPixels>>,
    budget: bead_core::cache::Budget,
    scratch_budget: bead_core::cache::Budget,
    _recipe_charge: bead_core::cache::Charge,
    requested: std::sync::atomic::AtomicBool,
    /// Prepared once: `pending` turns true again after the upload takes the pixels (B0377).
    hydrated: std::sync::atomic::AtomicBool,
    failure: std::sync::Mutex<Option<String>>,
    pub(crate) compact: std::sync::Mutex<Option<Arc<ImageLayout>>>,
}
#[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
pub(crate) struct ImageLayout {
    pub regions: Vec<crate::compact::CompactRegion>,
    pub fills: Vec<crate::compact::CompactFill>,
    _charge: bead_core::cache::Charge,
}
pub(crate) struct UploadPixels {
    pub pixels: Pixmap,
    _charge: bead_core::cache::Charge,
}
/// B0462: the most threads one bake uses.
const BAKE_THREADS_MAX: usize = 4;
/// Half the cores, so the calling thread and the compositor keep theirs.
fn bake_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    (cores / 2).clamp(1, BAKE_THREADS_MAX)
}
/// B0462: bakes a stage's new images on scoped threads. A bake that fails there (its scratch or
/// upload reservation lost to a sibling) is retried below, alone, so the first error is today's.
fn prepare_images(payloads: &[Arc<ImagePayload>]) -> Result<()> {
    let threads = payloads.len().min(bake_threads());
    if threads >= 2 {
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while let Some(p) =
                        payloads.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        let _ = p.prepare();
                    }
                });
            }
        });
    }
    // B0545: an image that cannot load is marked failed and draws nothing; only budget pressure
    // fails the bake (the worker frees resources and bakes again).
    payloads.iter().try_for_each(|p| match p.prepare() {
        Err(error) if !refused(&error.to_string()) => {
            p.finish_request(Some(error.to_string()));
            Ok(())
        }
        result => result,
    })
}
/// B0545: a budget refusal is only for now; any other image error is for good.
fn refused(error: &str) -> bool {
    error.contains("cache byte budget exceeded")
}
/// B0545: a reservation over its budget's whole cap can never fit, so it fails for good rather
/// than as a refusal asked again every frame.
fn reserve_image(
    budget: &bead_core::cache::Budget,
    bytes: usize,
) -> Result<bead_core::cache::Charge> {
    budget.reserve(bytes).map_err(|refusal| {
        let (owner, cap) = budget.refusal(bytes);
        if bytes > cap {
            format!("image needs {bytes} bytes, over the whole {owner} cap").into()
        } else {
            refusal.into()
        }
    })
}
/// B0551: what a raster decode holds beside its target: the encoded copy a JPEG decoder keeps, the
/// decode, a wide decode's 8-bit RGBA copy, and the decoder's own buffers (a progressive JPEG's
/// coefficients, WebP's). `resample` adds one row; the native cover's RGBA is its target.
fn decode_scratch(encoded: &[u8]) -> Result<usize> {
    let reader = image::ImageReader::new(std::io::Cursor::new(encoded)).with_guessed_format()?;
    let format = reader.format();
    let decoder = reader.into_decoder()?;
    let color = image::ImageDecoder::color_type(&decoder);
    let (bpp, channels) = (color.bytes_per_pixel(), color.channel_count());
    let copy = 4 * u8::from(bpp != channels);
    let buffers = match format {
        Some(image::ImageFormat::Jpeg) => progressive_jpeg(encoded),
        // Lossy WebP with alpha peaks near 10.5 bytes a pixel, lossless RGB near 7.
        Some(image::ImageFormat::WebP) if channels == 4 => 7,
        Some(image::ImageFormat::WebP) => 3,
        _ => 0,
    };
    let (w, h) = image::ImageDecoder::dimensions(&decoder);
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|pixels| pixels.checked_mul(usize::from(bpp + copy + buffers)))
        .and_then(|bytes| bytes.checked_add(encoded.len()))
        .ok_or_else(|| "image source dimensions overflow".into())
}
/// B0551: the bytes a pixel zune-jpeg keeps for a progressive JPEG's whole scan, 2 a sample (3 at
/// 4:2:0, 6 at 4:4:4), from its frame header; 0 for a baseline JPEG.
fn progressive_jpeg(bytes: &[u8]) -> u8 {
    let mut at = 2;
    loop {
        // 0xFF fill bytes may pad a marker.
        while bytes.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        let Some(&[0xFF, marker, high, low]) = bytes.get(at..at + 4) else {
            return 0;
        };
        let len = usize::from(u16::from_be_bytes([high, low]));
        if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            if !matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE) {
                return 0;
            }
            // Past precision, height, width and count: each component's id, H << 4 | V, table.
            let components = bytes.get(at + 10..at + 2 + len).unwrap_or_default();
            let (mut samples, mut h, mut v) = (0, 1, 1);
            for hv in components.as_chunks::<3>().0.iter().map(|c| c[1]) {
                let (ch, cv) = (u32::from(hv >> 4), u32::from(hv & 15));
                (samples, h, v) = (samples + ch * cv, h.max(ch), v.max(cv));
            }
            return (2 * samples).div_ceil(h * v).min(u32::from(u8::MAX)) as u8;
        }
        at += 2 + len;
    }
}
#[cfg(test)]
static BAKERS: std::sync::Mutex<BTreeMap<u64, std::thread::ThreadId>> =
    std::sync::Mutex::new(BTreeMap::new());
impl ImagePayload {
    /// Call on the resource worker only, never from presentation.
    pub fn prepare(&self) -> Result<()> {
        if self
            .upload
            .lock()
            .map_err(|_| "image upload poisoned")?
            .is_some()
        {
            return Ok(());
        }
        let Primitive::Image {
            rect,
            path,
            fit,
            clip_polygon,
            bake_size,
            radius,
            tint,
            ..
        } = &self.primitive
        else {
            return Err("invalid upload recipe".into());
        };
        let decoded_bytes = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("image upload dimensions overflow")?;
        let source_bytes = if path.extension().is_some_and(|e| e == "svg") {
            decoded_bytes // resvg's canvas
        } else {
            decode_scratch(&self.encoded.bytes)?
        };
        // Resvg's full target and decoder/source intermediates are temporary;
        // retain only the final upload representation against the view ceiling.
        let scratch_bytes = decoded_bytes
            .checked_add(source_bytes)
            .ok_or("image scratch dimensions overflow")?;
        let _scratch = reserve_image(&self.scratch_budget, scratch_bytes)?;
        let mut pixels = if self.native_cover {
            crate::decode_native_image(&self.encoded.bytes)?
        } else {
            crate::load_image(
                path,
                *rect,
                self.scale,
                Some(&self.encoded.bytes),
                *fit,
                *tint,
            )?
        };
        if let Some(points) = clip_polygon {
            crate::apply_polygon_clip(&mut pixels, points)?;
        }
        crate::apply_radius_clip(&mut pixels, *radius * self.scale)?;
        // A bake_size raster is scaled by the draw, which the compact atlas layout cannot express.
        let compact = if path.extension().is_some_and(|e| e == "svg") && bake_size.is_none() {
            crate::compact::CompactRaster::from_pixmap(&pixels)
        } else {
            None
        };
        let layout = if let Some(compact) = compact {
            debug_assert_eq!((compact.width, compact.height), (self.width, self.height));
            let charge = reserve_image(
                &self.budget,
                compact.retained_bytes() - compact.atlas.data().len(),
            )?;
            pixels = compact.atlas;
            Some(Arc::new(ImageLayout {
                regions: compact.regions,
                fills: compact.fills,
                _charge: charge,
            }))
        } else {
            None
        };
        let pixel_charge = reserve_image(&self.budget, pixels.data().len())?;
        bead_core::vprintln!(
            "PROFILE stage=image_bake_scratch reserved_bytes={scratch_bytes} retained_pixel_bytes={} key={}",
            pixels.data().len(),
            self.key
        );
        *self.compact.lock().map_err(|_| "image layout poisoned")? = layout;
        *self.upload.lock().map_err(|_| "image upload poisoned")? = Some(UploadPixels {
            pixels,
            _charge: pixel_charge,
        });
        self.hydrated
            .store(true, std::sync::atomic::Ordering::Release);
        #[cfg(test)]
        BAKERS
            .lock()
            .unwrap()
            .insert(self.key, std::thread::current().id());
        Ok(())
    }
    pub fn mark_requested(&self) -> bool {
        self.requested
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    }
    pub fn finish_request(&self, error: Option<String>) {
        // B0545: a failed image draws nothing, logged once per file (a refusal passes, unlogged).
        if let (Some(error), Primitive::Image { path, .. }) = (&error, &self.primitive)
            && !refused(error)
        {
            crate::skip_file("IMAGE_SKIPPED", path, error);
        }
        if let Ok(mut failure) = self.failure.lock() {
            *failure = error;
        }
        self.requested
            .store(false, std::sync::atomic::Ordering::Release);
    }
    pub fn failure(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|failure| failure.clone())
    }
    /// B0545: a budget refusal is only for now. Once a frame has drawn without the image it is
    /// forgotten, so a later frame asks for the image again; any other failure stays.
    /// True when it forgot one.
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(crate) fn retry_refused(&self) -> bool {
        let Ok(mut failure) = self.failure.lock() else {
            return false;
        };
        let refusal = failure.as_deref().is_some_and(refused);
        if refusal {
            *failure = None;
        }
        refusal
    }
    pub fn pending(&self) -> bool {
        self.upload.lock().map_or(true, |upload| upload.is_none())
    }
    #[cfg(test)]
    pub(crate) fn take_upload(&self) -> Result<UploadPixels> {
        self.upload
            .lock()
            .map_err(|_| "image upload poisoned")?
            .take()
            .ok_or_else(|| "image upload not prepared".into())
    }
}
/// Presentation must ask the source's worker to hydrate these recipes and retry.
pub struct ResourcesPending {
    pub images: Vec<Arc<ImagePayload>>,
}
impl std::fmt::Debug for ResourcesPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResourcesPending")
            .field("count", &self.images.len())
            .finish()
    }
}
impl std::fmt::Display for ResourcesPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} image resources pending", self.images.len())
    }
}
impl std::error::Error for ResourcesPending {}
#[derive(Clone)]
pub struct Item {
    pub id: String,
    pub primitive: Primitive,
    pub clip: Option<Rect>,
    pub raster: Option<Arc<Raster>>,
    pub image: Option<Arc<ImagePayload>>,
}
// Prepared frames are shared through Arc; metadata has one allocation owner.
pub struct Frame {
    pub items: Vec<Item>,
    pub scale: f32,
    pub key: u64,
    pub(crate) native_resource_budget: Option<bead_core::cache::Budget>,
    pub(crate) _assets: Vec<Arc<AssetLease>>,
    pub layer_count: usize,
    pub layers: Vec<LayerPose>,
    /// B0460: the worker's growing-edge templates, adopted by the presenter's cache.
    pub(crate) edges: Vec<(u64, Option<EdgeTemplate>)>,
    pub(crate) _accounting: Option<bead_core::cache::Charge>,
}
impl Frame {
    /// Keep immutable raster work when a scene drops primitives without changing their pixels.
    pub(crate) fn filtered(&self, keep: &[bool]) -> Option<Self> {
        if keep.len() != self.items.len() || !self.scale.is_finite() || self.scale <= 0. {
            return None;
        }
        let kept_indices = keep
            .iter()
            .enumerate()
            .filter_map(|(index, keep)| keep.then_some(index))
            .collect::<Vec<_>>();
        if kept_indices.len() == keep.len() {
            return None;
        }
        let kept_ids = kept_indices
            .iter()
            .map(|index| self.items[*index].id.as_str())
            .collect::<BTreeSet<_>>();
        let changed_layers = self
            .layers
            .iter()
            .map(|pose| {
                let own = pose
                    .layer
                    .own
                    .iter()
                    .filter(|id| kept_ids.contains(id.as_str()))
                    .collect::<Vec<_>>();
                (!own.iter().copied().eq(pose.layer.own.iter())).then_some(own)
            })
            .collect::<Vec<_>>();

        let mut bytes = std::mem::size_of::<Frame>()
            .checked_add(
                kept_indices
                    .len()
                    .checked_mul(std::mem::size_of::<Item>())?,
            )?
            .checked_add(
                self.layers
                    .len()
                    .checked_mul(std::mem::size_of::<LayerPose>())?,
            )?;
        for index in &kept_indices {
            let item = &self.items[*index];
            bytes = bytes
                .checked_add(item.id.capacity())?
                .checked_add(crate::primitive_bytes(&item.primitive))?;
        }
        for (pose, own) in self.layers.iter().zip(&changed_layers) {
            let Some(own) = own else { continue };
            let layer = &pose.layer;
            let own_bytes = own
                .iter()
                .try_fold(0usize, |total, id| total.checked_add(id.capacity()))?;
            let layer_bytes = std::mem::size_of::<RetainedLayer>()
                .checked_add(layer.id.capacity())?
                .checked_add(layer.parent.as_ref().map_or(0, String::capacity))?
                .checked_add(
                    layer
                        .children
                        .capacity()
                        .checked_mul(std::mem::size_of::<String>())?,
                )?
                .checked_add(
                    layer
                        .children
                        .iter()
                        .try_fold(0usize, |total, child| total.checked_add(child.capacity()))?,
                )?
                .checked_add(own.len().checked_mul(std::mem::size_of::<String>())?)?
                .checked_add(own_bytes)?;
            bytes = bytes.checked_add(layer_bytes)?;
        }
        bytes = bytes.checked_add(
            self._assets
                .capacity()
                .checked_mul(std::mem::size_of::<Arc<AssetLease>>())?,
        )?;
        static FILTERED_FRAME_BUDGET: OnceLock<bead_core::cache::Budget> = OnceLock::new();
        let accounting = self
            .native_resource_budget
            .as_ref()
            .unwrap_or_else(|| {
                FILTERED_FRAME_BUDGET.get_or_init(|| {
                    bead_core::cache::Budget::new(
                        "filtered-frame-metadata",
                        8 * bead_core::cache::MIB,
                    )
                })
            })
            .reserve(bytes)
            .ok()?;

        let items: Vec<_> = kept_indices
            .iter()
            .map(|index| self.items[*index].clone())
            .collect();
        let layers: Vec<_> = self
            .layers
            .iter()
            .zip(changed_layers)
            .map(|(pose, own)| {
                let Some(own) = own else {
                    return pose.clone();
                };
                let own = own.into_iter().cloned().collect::<Vec<_>>();
                let mut key = KEYS.build_hasher();
                pose.layer.key.hash(&mut key);
                own.hash(&mut key);
                LayerPose {
                    layer: Arc::new(RetainedLayer {
                        id: pose.layer.id.clone(),
                        parent: pose.layer.parent.clone(),
                        children: pose.layer.children.clone(),
                        key: key.finish(),
                        own,
                        _charge: accounting.clone(),
                    }),
                    bounds: pose.bounds,
                }
            })
            .collect();
        let mut key = KEYS.build_hasher();
        self.key.hash(&mut key);
        kept_indices.hash(&mut key);
        Some(Self {
            native_resource_budget: self.native_resource_budget.clone(),
            _assets: self._assets.clone(),
            layer_count: if self.layers.is_empty() {
                items.len()
            } else {
                self.layer_count
            },
            items,
            scale: self.scale,
            key: key.finish(),
            layers,
            edges: self.edges.clone(),
            _accounting: Some(accounting),
        })
    }
}
/// A retained subtree packet; unchanged row content reuses this allocation.
pub struct RetainedLayer {
    pub id: String,
    pub parent: Option<String>,
    pub own: Vec<String>,
    pub children: Vec<String>,
    pub key: u64,
    _charge: bead_core::cache::Charge,
}
#[derive(Clone)]
pub struct LayerPose {
    pub layer: Arc<RetainedLayer>,
    pub bounds: Rect,
}
struct Entry {
    raster: Arc<Raster>,
    /// One prior image extent can be reused when subpixel carousel motion
    /// alternates between adjacent raster sizes. Other primitive kinds stay single-entry.
    previous: Option<Arc<Raster>>,
    touched: u64,
}
/// A reveal pose: frame key, progress bits, scale bits, opening. B0407: a slid close's last pose is
/// not the reopen's held pose.
type RevealPose = (u64, u32, u32, bool);
#[derive(Default)]
pub struct TreeCache {
    pub frame: Option<Arc<Frame>>,
    pub builds: usize,
    image_policy: ImagePolicy,
    image_payloads: BTreeMap<u64, Weak<ImagePayload>>,
    /// B0377: the images the last frames draw at zero opacity, which never gate them.
    prefetch: Vec<Arc<ImagePayload>>,
    asset_leases: BTreeMap<(usize, usize), Weak<AssetLease>>,
    /// B0384: each image asset's content hash by allocation. An `Arc<[u8]>` is immutable while a
    /// `Weak` to it lives, so the same allocation has the same bytes; it never keeps bytes alive.
    asset_hashes: BTreeMap<PathBuf, (Weak<[u8]>, u64)>,
    upload_budget: Option<bead_core::cache::Budget>,
    resource_budget: Option<bead_core::cache::Budget>,
    bake_scratch_budget: Option<bead_core::cache::Budget>,
    entries: BTreeMap<(String, u32), Entry>,
    raster: CpuRenderer,
    font_files: Vec<std::path::PathBuf>,
    serial: u64,
    nodes: BTreeMap<(String, u32), (Arc<RetainedLayer>, u64)>,
    /// B0574: the key a `nodes` lookup borrows, refilled in place.
    node_key: (String, u32),
    pub node_updates: usize,
    raster_budget: Option<bead_core::cache::Budget>,
    node_budget: Option<bead_core::cache::Budget>,
    frame_budget: Option<bead_core::cache::Budget>,
    /// B0117: pre-rasterised growing edges (None: unusable, draw that piece per frame); the artwork and a shadow.
    edges: Vec<(u64, Option<EdgeTemplate>)>,
    /// B0460: set on a worker's cache, whose frames carry the edge templates of a revealing panel
    /// (B0605: per bake; a body resizing at rest hands off none).
    pub hand_off_edges: bool,
    /// The last frame derived for a reveal pose: an unchanged pose is not rebuilt.
    revealed_pose: Option<(RevealPose, Arc<Frame>)>,
    validated_frame: Weak<Frame>,
    /// B8: the frame hash of the last generated frame before its trailing fill layers.
    fill_tail: Option<FillTail>,
    /// B0628: the rasters recent frames drew, by content key, one LRU per scale capped at
    /// `STORE_LIMIT` by area: a page switch reuses what an earlier page baked.
    stored: BTreeMap<u32, Store>,
}
#[cfg(test)]
thread_local! {
    static FILL_TAIL_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EDGE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// B0622: a test reference keeps a revealing panel's shadow 1:1 at rest and posed, and its
    /// edge band's ghost a whole 1:1 raster (`reveal_one_to_one`).
    static REVEAL_ONE_TO_ONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SLIDE_KEYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ROW_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// B0574: opaque fill pixels stored without the mask; a test reference fills them through it.
    static DIRECT_FILLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static OLD_FILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// B0584: a test reference turns fixes off (1: the edge band crop, 2: a strip's rows copied,
    /// 4: polylines drawn once, 8: exact row runs; B0592 16: a long clip splits only where a
    /// corner box widens it; B0598 32: a stretched raster's first-paint copy; B0602 64: a fill's
    /// hole cut out of its path; B0605 128: rows compared as slices in `pixel_difference`).
    static B0584_OFF: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    /// B0602: the fills painted with their hole cut out of the path.
    static HOLED_FILLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// B0608: the over-budget fills painted without the full mask; a test reference paints every
    /// one through it (`FULL_MASK`).
    static BARE_FILLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FULL_MASK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// B0610: a test reference turns off (1) skipping the clear and first-paint copy under a later
    /// opaque fill; the px skipped.
    static B0610_OFF: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static DEAD_PX: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// B0615: a test reference paints a translucent band of one colour as before; the px stored.
    static B0615_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TINT_PX: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// B0574: the `(id, scale)` keys `slot_key` made.
    static KEY_ALLOCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
struct FillTail {
    /// The frame it describes, by address and content key (a Weak would block `Arc::get_mut`).
    frame: (usize, u64),
    start: usize,
    first_layer: usize,
    bounds: [u32; 4],
    hash: foldhash::quality::FoldHasher<'static>,
}
/// The trailing run of parentless layers that each own one fill and nothing else (scroll
/// feedback thumbs): its first primitive and first layer.
fn fill_tail(scene: &Scene) -> (usize, usize) {
    let (mut start, mut first) = (scene.primitives.len(), scene.layers.len());
    while let Some(layer) = first.checked_sub(1).map(|i| &scene.layers[i]) {
        if layer.parent.is_some()
            || start == 0
            || layer.own != (start - 1..start)
            || layer.subtree_end != start
            || !matches!(scene.primitives[start - 1], Primitive::Rounded { .. })
        {
            break;
        }
        (start, first) = (start - 1, first - 1);
    }
    (start, first)
}
fn rect_bits(r: Rect) -> [u32; 4] {
    [r.x, r.y, r.w, r.h].map(f32::to_bits)
}
fn same_primitive(a: &Primitive, b: &Primitive) -> bool {
    let hash = |p| {
        let mut hash = KEYS.build_hasher();
        hash_primitive(p, false, &mut hash);
        hash.finish()
    };
    hash(a) == hash(b)
}
/// A retained layer's content key and its own item ids.
fn layer_key(
    layer: &crate::SceneLayer,
    items: &[Item],
    keys: &[u64],
    child_ids: &[&str],
) -> Result<u64> {
    let mut key = KEYS.build_hasher();
    for index in layer.own.clone() {
        let item = items.get(index).ok_or("retained node range invalid")?;
        let r = rect(&item.primitive);
        for f in [r.x - layer.bounds.x, r.y - layer.bounds.y, r.w, r.h] {
            f.to_bits().hash(&mut key);
        }
        keys[index].hash(&mut key);
        // Keys leave out the draw-time opacity, which the layer's pixels carry.
        item.primitive.opacity().to_bits().hash(&mut key);
    }
    // B0574: the ids as a `Vec<&str>` hashes them (its length, then each), without the list.
    layer.own.len().hash(&mut key);
    for index in layer.own.clone() {
        items[index].id.hash(&mut key);
    }
    child_ids.hash(&mut key);
    layer.parent.hash(&mut key);
    Ok(key.finish())
}
/// An owned `(id, scale)` cache key. B0574: only an insert makes one; a raster's lookup moves its
/// item's id in and out, a node's refills `TreeCache::node_key`.
fn slot_key(id: &str, scale: f32) -> (String, u32) {
    #[cfg(test)]
    KEY_ALLOCS.set(KEY_ALLOCS.get() + 1);
    (id.to_owned(), scale.to_bits())
}

/// Exact content identity for worker-prepared or frozen CPU panel content.
/// Resource revisions can advance during reveal ticks, so worker reuse compares
/// the prepared pixels and asset bytes directly.
struct SnapshotFingerprint {
    scale_bits: u32,
    resource_revision: u64,
    metadata: u64,
    assets: Vec<(PathBuf, Weak<[u8]>)>,
}

fn cpu_content_scene(scene: &Scene) -> Scene {
    let mut content = scene.clone();
    if let Some(motion) = content.motion.as_ref().filter(|motion| motion.reveal) {
        for (index, original) in &motion.parts {
            if let Some(primitive) = content.primitives.get_mut(*index) {
                *primitive = original.clone();
            }
        }
        if motion.art.is_some() {
            content
                .asset_data
                .retain(|path, _| !path.to_string_lossy().starts_with("@reveal-art-"));
        }
    }
    content.motion = None;
    content
}

impl SnapshotFingerprint {
    fn content_hash(scene: &Scene, scale: f32) -> u64 {
        let mut metadata = KEYS.build_hasher();
        scale.to_bits().hash(&mut metadata);
        scene.width.to_bits().hash(&mut metadata);
        for value in [
            scene.bounds.x,
            scene.bounds.y,
            scene.bounds.w,
            scene.bounds.h,
        ] {
            value.to_bits().hash(&mut metadata);
        }
        scene.font_files.hash(&mut metadata);
        scene.layers.len().hash(&mut metadata);
        for layer in &scene.layers {
            layer.id.hash(&mut metadata);
            layer.parent.hash(&mut metadata);
            layer.own.start.hash(&mut metadata);
            layer.own.end.hash(&mut metadata);
            layer.subtree_end.hash(&mut metadata);
            for value in [
                layer.bounds.x,
                layer.bounds.y,
                layer.bounds.w,
                layer.bounds.h,
            ] {
                value.to_bits().hash(&mut metadata);
            }
        }
        scene.clips.len().hash(&mut metadata);
        for (index, clip) in &scene.clips {
            index.hash(&mut metadata);
            for value in [clip.x, clip.y, clip.w, clip.h] {
                value.to_bits().hash(&mut metadata);
            }
        }
        scene.primitives.len().hash(&mut metadata);
        let reveal_parts = scene.motion.as_ref().filter(|motion| motion.reveal);
        for (index, primitive) in scene.primitives.iter().enumerate() {
            let primitive = reveal_parts
                .and_then(|motion| motion.parts.iter().rev().find(|(part, _)| *part == index))
                .map_or(primitive, |(_, original)| original);
            hash_primitive(primitive, false, &mut metadata);
        }
        metadata.finish()
    }

    fn new(scene: &Scene, scale: f32) -> Result<Self> {
        if !scale.is_finite() || scale <= 0. {
            return Err("invalid layer scale".into());
        }
        let metadata = Self::content_hash(scene, scale);
        let reveal_art = scene
            .motion
            .as_ref()
            .is_some_and(|motion| motion.reveal && motion.art.is_some());
        let assets = scene
            .asset_data
            .iter()
            .filter(|(path, _)| !reveal_art || !path.to_string_lossy().starts_with("@reveal-art-"))
            .map(|(path, bytes)| (path.clone(), Arc::downgrade(bytes)))
            .collect();
        Ok(Self {
            scale_bits: scale.to_bits(),
            resource_revision: scene.resource_revision,
            metadata,
            assets,
        })
    }

    fn matches_content(&self, scene: &Scene, scale: f32) -> Result<bool> {
        if self.scale_bits != scale.to_bits() {
            return Ok(false);
        }
        let reveal_art = scene
            .motion
            .as_ref()
            .is_some_and(|motion| motion.reveal && motion.art.is_some());
        let assets = scene
            .asset_data
            .iter()
            .filter(|(path, _)| !reveal_art || !path.to_string_lossy().starts_with("@reveal-art-"));
        Ok(self.metadata == Self::content_hash(scene, scale)
            && self.assets.len() == assets.clone().count()
            && self
                .assets
                .iter()
                .zip(assets)
                .all(|((old_path, old_bytes), (path, bytes))| {
                    old_path == path
                        && (std::ptr::eq(old_bytes.as_ptr(), Arc::as_ptr(bytes))
                            || old_bytes
                                .upgrade()
                                .is_some_and(|old| old.as_ref() == bytes.as_ref()))
                }))
    }

    fn matches_snapshot(&self, scene: &Scene, scale: f32) -> Result<bool> {
        // A flattened closed snapshot cannot substitute for a moving reveal
        // edge; keep the original frame path for those scenes. Snapshot reuse
        // also preserves resource-revision invalidation for unresolved assets.
        if scene.motion.as_ref().is_some_and(|motion| motion.reveal)
            || self.resource_revision != scene.resource_revision
        {
            return Ok(false);
        }
        self.matches_content(scene, scale)
    }
}
/// The artwork's growing edge, rasterised once per size and scale and slid along the growth axis every frame.
#[derive(Clone)]
pub(crate) struct EdgeTemplate {
    pixels: Arc<Pixmap>,
    /// Leading edge in the artwork raster's pixel grid, and the first band row/column of the template.
    lead: f32,
    start: i64,
    key: u64,
    charge: bead_core::cache::Charge,
}
#[derive(Clone, Copy)]
enum EdgeKind<'a> {
    Art(&'a crate::RevealArt),
    Shadow {
        radius: f32,
        blur: f32,
        spread: f32,
        dy: f32,
        alpha: f32,
    },
}
struct EdgeSpec<'a> {
    kind: EdgeKind<'a>,
    edge: bead_core::Edge,
    /// The body whose reveal drives the piece (the shadow's rectangle less its margin).
    body: Rect,
    /// The piece's open-state rectangle and its drawn raster extent along the growth axis.
    f: Rect,
    vertical: bool,
    far: bool,
    origin: f32,
    extent: u32,
    /// The piece's leading edge for a revealed body.
    lead_of: Box<dyn Fn(Rect) -> f32 + 'a>,
    length: f32,
}
/// Logical extent of the template on the body side (covers the corner radius) and outside the edge (rim).
const EDGE_INSIDE: f32 = 44.;
const EDGE_OUTSIDE: f32 = 8.;
/// Revealed length below which the top join and the growing edge interact: drawn the slow way.
const EDGE_MIN_REVEALED: f32 = EDGE_INSIDE + 40.;
/// B0622's reference (`REVEAL_ONE_TO_ONE`): before it, a revealing panel's own shadow (B0458:
/// `reveal_parts` before the first pose) was 1:1 unless a morph moved it (B0499b).
#[cfg(test)]
fn reveal_one_to_one(scene: &Scene, index: usize) -> bool {
    let motion = scene.motion.as_ref().filter(|_| REVEAL_ONE_TO_ONE.get());
    let Some(m) = motion.filter(|m| m.reveal) else {
        return false;
    };
    let parts = if m.parts.is_empty() {
        scene.reveal_parts()
    } else {
        m.parts.clone()
    };
    let morph = m.origin.is_some() && m.progress < 1.;
    !morph && parts.iter().any(|(part, _)| *part == index)
}
pub fn rect(primitive: &Primitive) -> Rect {
    match primitive {
        Primitive::Arc { rect, .. }
        | Primitive::Polyline { rect, .. }
        | Primitive::Rounded { rect, .. }
        | Primitive::Text { rect, .. }
        | Primitive::Image { rect, .. }
        | Primitive::Shadow { rect, .. }
        | Primitive::Graph { rect, .. } => *rect,
    }
}
fn local(primitive: &Primitive) -> Primitive {
    let mut p = primitive.clone();
    match &mut p {
        Primitive::Arc { rect, .. }
        | Primitive::Polyline { rect, .. }
        | Primitive::Rounded { rect, .. }
        | Primitive::Text { rect, .. }
        | Primitive::Image { rect, .. }
        | Primitive::Shadow { rect, .. }
        | Primitive::Graph { rect, .. } => {
            rect.x = 0.;
            rect.y = 0.;
        }
    }
    p
}
/// Hash every field bit-exactly without allocating; `at_origin` ignores the position and is the raster
/// signature, which leaves out the draw-time `opacity` so one raster serves every opacity.
pub(crate) fn hash_primitive(primitive: &Primitive, at_origin: bool, hash: &mut impl Hasher) {
    let rect = |r: &Rect, hash: &mut _| {
        let (x, y) = if at_origin { (0., 0.) } else { (r.x, r.y) };
        for value in [x, y, r.w, r.h] {
            f32::to_bits(value).hash(hash);
        }
    };
    std::mem::discriminant(primitive).hash(hash);
    match primitive {
        Primitive::Arc {
            rect: r,
            start_angle,
            sweep_angle,
            stroke_width,
            color,
            round_caps,
        } => {
            rect(r, hash);
            (
                start_angle.to_bits(),
                sweep_angle.to_bits(),
                stroke_width.to_bits(),
                color,
                round_caps,
            )
                .hash(hash);
        }
        Primitive::Polyline {
            rect: r,
            points,
            closed,
            stroke_width,
            color,
            round_caps,
            fill,
        } => {
            rect(r, hash);
            for point in points {
                (point[0].to_bits(), point[1].to_bits()).hash(hash);
            }
            (closed, stroke_width.to_bits(), color, round_caps, fill).hash(hash);
        }
        Primitive::Rounded {
            rect: r,
            radius,
            fill,
            border,
            radial,
        } => {
            rect(r, hash);
            (radius.to_bits(), fill).hash(hash);
            border
                .map(|(color, width)| (color, width.to_bits()))
                .hash(hash);
            // Absent layers hash nothing, so a plain box keeps its signature.
            for layer in radial.iter().flat_map(|layers| layers.iter()) {
                for value in [layer.cx, layer.cy, layer.rx, layer.ry] {
                    value.to_bits().hash(hash);
                }
                for (offset, color) in &layer.stops {
                    (offset.to_bits(), color).hash(hash);
                }
            }
        }
        Primitive::Text {
            weight,
            align,
            rect: r,
            text,
            family,
            size,
            color,
            shadow,
            features,
        } => {
            rect(r, hash);
            let shadow = shadow.map(|shadow| {
                (
                    shadow.color,
                    shadow.blur.to_bits(),
                    shadow.offset_y.to_bits(),
                )
            });
            (
                weight,
                align,
                text,
                family,
                size.to_bits(),
                color,
                shadow,
                features,
            )
                .hash(hash);
        }
        Primitive::Image {
            blur,
            fit,
            clip_polygon,
            bake_size,
            radius,
            tint,
            opacity,
            rect: r,
            path,
        } => {
            rect(r, hash);
            (blur.to_bits(), radius.to_bits(), fit, path, tint).hash(hash);
            bake_size
                .map(|(w, h)| (w.to_bits(), h.to_bits()))
                .hash(hash);
            if !at_origin {
                opacity.to_bits().hash(hash);
            }
            clip_polygon.is_some().hash(hash);
            for coordinate in clip_polygon.iter().flatten().flatten() {
                coordinate.to_bits().hash(hash);
            }
        }
        Primitive::Shadow {
            rect: r,
            radius,
            blur,
            alpha,
            ..
        } => {
            rect(r, hash);
            (radius.to_bits(), blur.to_bits(), alpha.to_bits()).hash(hash);
        }
        Primitive::Graph {
            rect: r,
            geometry,
            camera,
            style,
            hover,
            selected,
            focus,
        } => {
            rect(r, hash);
            crate::graph::hash_graph(geometry, camera, style, *hover, *selected, *focus, hash);
        }
    }
}
// Per thread, so parallel tests do not count each other's hashing.
#[cfg(test)]
thread_local! {
    static ASSET_HASH_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
fn signature(
    scene: &Scene,
    primitive: &Primitive,
    scale: f32,
    assets: &mut BTreeMap<std::path::PathBuf, u64>,
) -> u64 {
    let mut hash = KEYS.build_hasher();
    scale.to_bits().hash(&mut hash);
    hash_primitive(primitive, true, &mut hash);
    if matches!(primitive, Primitive::Text { .. }) {
        scene.font_files.hash(&mut hash);
    }
    if let Primitive::Image { path, .. } = primitive {
        if !scene.asset_data.contains_key(path) {
            scene.resource_revision.hash(&mut hash);
        }
        // Icons repeat across tiles; hash each asset's bytes once per prepare.
        if !assets.contains_key(path) {
            #[cfg(test)]
            ASSET_HASH_COUNT.set(ASSET_HASH_COUNT.get() + 1);
            assets.insert(path.clone(), KEYS.hash_one(scene.asset_data.get(path)));
        }
        assets[path].hash(&mut hash);
    }
    hash.finish()
}
/// The bounds of the texels that differ. B0605: rows are compared as byte slices, and a row that
/// differs is scanned texel by texel only where it can widen the bounds found so far.
fn pixel_difference(before: &Pixmap, after: &Pixmap) -> Damage {
    #[cfg(test)]
    if B0584_OFF.get() & 128 != 0 {
        return pixel_difference_texels(before, after);
    }
    let width = before.width().max(after.width()) as usize;
    let height = before.height().max(after.height());
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    fn row(image: &Pixmap, y: u32) -> &[u8] {
        let mut rows = image.data().chunks_exact(image.width() as usize * 4);
        rows.nth(y as usize).unwrap_or(&[])
    }
    for y in 0..height {
        // Missing texels are transparent. Include removed tails as well as new
        // ink; the CPU repair clears and repaints the union of both extents.
        let (a, b) = (row(before, y), row(after, y));
        let n = a.len().min(b.len());
        let tail = if a.len() > n { &a[n..] } else { &b[n..] };
        // No texel in `lo..hi` differs.
        let same = |lo: usize, hi: usize| {
            let (i, j) = ((lo * 4).min(n), (hi * 4).min(n));
            let (s, e) = ((lo * 4).max(n) - n, (hi * 4).max(n) - n);
            let ink = &tail[s.min(tail.len())..e.min(tail.len())];
            a[i..j] == b[i..j] && ink.iter().all(|&c| c == 0)
        };
        if same(0, width) {
            continue;
        }
        (top, bottom) = (top.min(y), y + 1);
        if !same(0, left) {
            left = (0..left).find(|&x| !same(x, x + 1)).unwrap_or(left);
        }
        if !same(right, width) {
            let last = (right..width).rev().find(|&x| !same(x, x + 1));
            right = last.map_or(right, |x| x + 1);
        }
    }
    Damage {
        x: left.min(right) as u32,
        y: top.min(bottom),
        w: right.saturating_sub(left) as u32,
        h: bottom.saturating_sub(top),
    }
}
/// B0605: the per-texel scan `pixel_difference` ran before (`B0584_OFF` 128).
#[cfg(test)]
fn pixel_difference_texels(before: &Pixmap, after: &Pixmap) -> Damage {
    let width = before.width().max(after.width());
    let height = before.height().max(after.height());
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    let mut changed = |x: u32, y: u32| {
        left = left.min(x);
        top = top.min(y);
        right = right.max(x + 1);
        bottom = bottom.max(y + 1);
    };
    if before.width() == after.width() && before.height() == after.height() {
        for (index, (old, new)) in before
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.data().as_chunks::<4>().0.iter())
            .enumerate()
        {
            if old != new {
                changed(index as u32 % width, index as u32 / width);
            }
        }
    } else {
        // Missing texels are transparent. Include removed tails as well as new
        // ink; the CPU repair clears and repaints the union of both extents.
        let sample = |image: &Pixmap, x: u32, y: u32| {
            if x < image.width() && y < image.height() {
                let i = (y * image.width() + x) as usize * 4;
                let pixel = &image.data()[i..i + 4];
                [pixel[0], pixel[1], pixel[2], pixel[3]]
            } else {
                [0; 4]
            }
        };
        for y in 0..height {
            for x in 0..width {
                if sample(before, x, y) != sample(after, x, y) {
                    changed(x, y);
                }
            }
        }
    }
    Damage {
        x: left.min(right),
        y: top.min(bottom),
        w: right.saturating_sub(left),
        h: bottom.saturating_sub(top),
    }
}
fn trim_text(pixels: Pixmap) -> Result<(Pixmap, (u32, u32))> {
    let (mut left, mut top, mut right, mut bottom) = (pixels.width(), pixels.height(), 0, 0);
    for (index, pixel) in pixels.pixels().iter().enumerate() {
        if pixel.alpha() != 0 {
            let x = index as u32 % pixels.width();
            let y = index as u32 / pixels.width();
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    if right == 0 {
        return Ok((Pixmap::new(1, 1).ok_or("empty text raster")?, (0, 0)));
    }
    if left == 0 && top == 0 && right == pixels.width() && bottom == pixels.height() {
        return Ok((pixels, (0, 0)));
    }
    let bounds = tiny_skia::IntRect::from_xywh(left as i32, top as i32, right - left, bottom - top)
        .ok_or("text ink bounds")?;
    Ok((
        pixels.clone_rect(bounds).ok_or("trimmed text raster")?,
        (left, top),
    ))
}
impl TreeCache {
    fn asset_lease(&mut self, bytes: Arc<[u8]>) -> Result<Arc<AssetLease>> {
        let key = (Arc::as_ptr(&bytes) as *const u8 as usize, bytes.len());
        if let Some(lease) = self.asset_leases.get(&key).and_then(Weak::upgrade) {
            return Ok(lease);
        }
        let charge = self
            .resource_budget
            .as_ref()
            .ok_or("native asset budget missing")?
            .reserve(bytes.len() + std::mem::size_of::<AssetLease>())?;
        let lease = Arc::new(AssetLease {
            bytes,
            _charge: charge,
        });
        self.asset_leases.insert(key, Arc::downgrade(&lease));
        Ok(lease)
    }

    /// Retained prepared and raster-scratch charges, including shared frames.
    /// The host source's conservative bound must additionally cover uncharged
    /// tree/map metadata and opaque shared font-system allocations.
    pub fn retained_bytes(&self) -> usize {
        [
            &self.upload_budget,
            &self.resource_budget,
            &self.bake_scratch_budget,
            &self.raster_budget,
            &self.node_budget,
            &self.frame_budget,
        ]
        .into_iter()
        .flatten()
        .map(bead_core::cache::Budget::used)
        .sum::<usize>()
            + self.raster.charged_bytes()
            + self.stored.values().map(|s| s.bytes()).sum::<usize>()
    }
    pub fn set_image_policy(&mut self, policy: ImagePolicy) {
        self.image_policy = policy;
    }
    /// B0377: the next zero-opacity image of the frame to hydrate on the resource worker.
    pub fn next_prefetch(&self) -> Option<Arc<ImagePayload>> {
        self.prefetch
            .iter()
            .find(|payload| {
                !payload.hydrated.load(std::sync::atomic::Ordering::Acquire)
                    && payload.failure().is_none()
            })
            .cloned()
    }
    pub fn with_image_policy(mut self, policy: ImagePolicy) -> Self {
        self.image_policy = policy;
        self
    }
    /// Retire raster/glyph storage for scales no longer used by this view.
    /// Presented frames retain their own resources until the caller drops them.
    pub fn retain_scales(&mut self, scales: &[f32]) {
        let current = |bits: u32| scales.iter().any(|scale| scale.to_bits() == bits);
        let stale_frame = self
            .frame
            .as_ref()
            .is_some_and(|frame| !current(frame.scale.to_bits()));
        let discarded = stale_frame || self.entries.keys().any(|(_, bits)| !current(*bits));
        self.entries.retain(|(_, bits), _| current(*bits));
        self.nodes.retain(|(_, bits), _| current(*bits));
        self.stored.retain(|bits, _| current(*bits));
        self.prefetch
            .retain(|payload| current(payload.scale.to_bits()));
        if stale_frame {
            self.frame = None;
            self.edges.clear();
            self.revealed_pose = None;
        }
        if discarded {
            let fonts = self.raster.fonts.take();
            self.raster = CpuRenderer::default();
            self.raster.fonts = fonts;
        }
    }
    /// Bake counter: entries touched by a later bake have a greater serial.
    pub fn serial(&self) -> u64 {
        self.serial
    }
    /// Release the entries no bake since `serial` has used (a look that was replaced).
    pub fn drop_unused_since(&mut self, serial: u64) {
        self.entries.retain(|_, entry| entry.touched > serial);
        for entry in self.entries.values_mut() {
            entry.previous = None;
        }
        self.nodes.retain(|_, (_, touched)| *touched > serial);
        // Finished rasters own their pixels. The baker's fonts, decoded textures
        // and glyph scratch must not keep a replaced view resident.
        self.raster = CpuRenderer::default();
        self.stored.clear();
    }
    /// Keep finished active rasters, release scratch and offscreen cache entries.
    pub fn trim_idle(&mut self) {
        self.raster = CpuRenderer::default();
        // B0628: an idle or quiet view keeps no raster store (spec 0271); its one clear there.
        self.stored.clear();
        self.entries.retain(|_, entry| entry.touched == self.serial);
        for entry in self.entries.values_mut() {
            entry.previous = None;
        }
        self.nodes.retain(|_, (_, touched)| *touched == self.serial);
        // B0467: keep the templates the kept frame carries (they share its pixels), so a warm reopen's bake reuses them.
        let kept = self.frame.as_ref().map(|frame| &frame.edges);
        self.edges
            .retain(|(key, _)| kept.is_some_and(|edges| edges.iter().any(|(k, _)| k == key)));
    }
    /// Retire all pixel-bearing owners after a frozen snapshot has been built.
    /// Release frames and pixel-bearing cache entries while keeping budgets and image policy.
    pub fn release_pixel_storage(&mut self) {
        self.frame = None;
        self.prefetch.clear();
        self.entries.clear();
        self.nodes.clear();
        self.raster = CpuRenderer::default();
        self.font_files.clear();
        self.stored.clear();
        self.edges.clear();
        self.revealed_pose = None;
    }
    fn evict_previous_variant(&mut self) -> bool {
        let victim = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.previous.is_some())
            .min_by_key(|(_, entry)| entry.touched)
            .map(|(key, _)| key.clone());
        let Some(victim) = victim else {
            return false;
        };
        self.entries.get_mut(&victim).unwrap().previous = None;
        true
    }
    /// B0628: touch the stored rasters this frame draws, then store those it admitted (`kept`),
    /// the oldest touch out past the scale's cap. One over the cap is never stored, so it cannot
    /// flush the rest.
    fn keep_rasters(
        &mut self,
        items: &[Item],
        kept: Vec<(u64, Arc<Pixmap>, (u32, u32))>,
        scale: f32,
    ) {
        let cap = (STORE_LIMIT as f32 * scale * scale) as usize;
        let new = || bead_core::cache::Lru::new("retained-raster-store", cap);
        let store = self.stored.entry(scale.to_bits()).or_insert_with(new);
        // A touch: what no recent frame drew goes first.
        for raster in items.iter().filter_map(|item| item.raster.as_ref()) {
            store.get(&raster.key);
        }
        for (key, pixels, origin) in kept {
            let bytes = pixels.data().len();
            if bytes <= cap && !store.contains_key(&key) {
                // A refusal at the process limit has emptied this store; the frame is unchanged.
                let _ = store.insert(key, (pixels, origin), bytes);
            }
        }
    }
    /// B0117: the geometry of a growing piece (the joined-frame artwork or the panel's shadow) for the edge
    /// template, or None when it is not worth or not possible to slide a template (small reveals).
    fn edge_spec<'a>(
        scene: &'a Scene,
        item: &Item,
        kind: EdgeKind<'a>,
        scale: f32,
    ) -> Option<EdgeSpec<'a>> {
        // One growth axis only: a morph from an origin (B0499b) takes the general path.
        let motion = scene.motion.as_ref().filter(|m| m.origin.is_none())?;
        let base = item.raster.as_ref()?;
        let (ix, iy) = motion.edge.inward();
        let (vertical, far) = (iy != 0., ix > 0. || iy > 0.);
        let f = rect(&item.primitive);
        // The shadow's raster is its body grown by `m`, moved down by `dy`.
        let (m, dy) = match kind {
            EdgeKind::Art(_) => (0., 0.),
            EdgeKind::Shadow {
                blur, spread, dy, ..
            } => (blur * 3. + spread, dy),
        };
        let margin = match (vertical, far) {
            (true, true) => m + dy,
            (true, false) => m - dy,
            _ => m,
        };
        let body = match kind {
            EdgeKind::Art(art) => art.body,
            EdgeKind::Shadow { .. } => Rect::new(f.x + m, f.y + m - dy, f.w - 2. * m, f.h - 2. * m),
        };
        // B0622: a stretched (at-rest template) raster is read as drawn.
        let (w, h) = base.extent(f, scale);
        let (origin, extent) = if vertical { (f.y, h) } else { (f.x, w) };
        let lead_of = move |r: Rect| {
            let at = match (vertical, far) {
                (true, true) => r.y + r.h,
                (true, false) => r.y,
                (false, true) => r.x + r.w,
                (false, false) => r.x,
            };
            at + if far { margin } else { -margin }
        };
        Some(EdgeSpec {
            kind,
            edge: motion.edge,
            body,
            f,
            vertical,
            far,
            origin,
            extent,
            lead_of: Box::new(lead_of),
            length: if vertical { body.h } else { body.w },
        })
    }
    /// B0117: the reveal artwork (or shadow) of a growing panel without rasterising anything per frame. The
    /// open-state raster (already prepared) shows up to the growing edge; the edge itself is a band rasterised
    /// once and slid by whole pixels. Returns the clipped raster item and the band item, or None to draw the
    /// piece the slow way (small reveals, templates that do not match the open-state raster).
    fn edge_items(
        &mut self,
        scene: &Scene,
        item: &Item,
        kind: EdgeKind<'_>,
        scale: f32,
    ) -> Result<Option<(Item, Item)>> {
        let Some(motion) = scene.motion.as_ref() else {
            return Ok(None);
        };
        let Some(spec) = Self::edge_spec(scene, item, kind, scale) else {
            return Ok(None);
        };
        let body = spec.body;
        let full = (spec.lead_of)(body);
        let now = (spec.lead_of)(Scene::revealed(body, motion.edge, motion.progress));
        let revealed = spec.length - (now - full).abs();
        if revealed < EDGE_MIN_REVEALED
            || spec.length < 2. * EDGE_MIN_REVEALED
            || motion.progress >= 1.
        {
            return Ok(None);
        }
        self.ensure_edge(scene, item, kind, scale);
        let key = Self::edge_key(&spec, item, scale);
        let Some(template) = self
            .edges
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, t)| t.as_ref())
        else {
            return Ok(None);
        };
        let (vertical, far, f, origin) = (spec.vertical, spec.far, spec.f, spec.origin);
        let shift = ((now - origin) * scale - template.lead).round() as i64;
        let band = if vertical {
            template.pixels.height()
        } else {
            template.pixels.width()
        } as i64;
        let start = template.start + shift;
        // The band's empty margin may overhang the raster at rest or just after leaving it: trim it.
        let (lo, hi) = ((-start).max(0), band.min(spec.extent as i64 - start));
        if hi - lo < 4 {
            return Ok(None);
        }
        let trimmed = lo > 0 || hi < band;
        let (start, band) = (start + lo, hi - lo);
        let pixels = if trimmed {
            let cut = if vertical {
                tiny_skia::IntRect::from_xywh(0, lo as i32, template.pixels.width(), band as u32)
            } else {
                tiny_skia::IntRect::from_xywh(lo as i32, 0, band as u32, template.pixels.height())
            };
            Arc::new(
                cut.and_then(|cut| template.pixels.clone_rect(cut))
                    .ok_or("edge band trim")?,
            )
        } else {
            template.pixels.clone()
        };
        const M: f32 = 4096.;
        let (cut_start, cut_end) = (start as f32 / scale, (start + band) as f32 / scale);
        let clip = match (vertical, far) {
            (true, true) => Rect::new(f.x - M, f.y - M, f.w + 2. * M, origin + cut_start - f.y + M),
            (true, false) => Rect::new(
                f.x - M,
                origin + cut_end,
                f.w + 2. * M,
                f.y + f.h - origin - cut_end + M,
            ),
            (false, true) => {
                Rect::new(f.x - M, f.y - M, origin + cut_start - f.x + M, f.h + 2. * M)
            }
            (false, false) => Rect::new(
                origin + cut_end,
                f.y - M,
                f.x + f.w - origin - cut_end + M,
                f.h + 2. * M,
            ),
        };
        // B0430: both keep the piece's own clip, as at rest and on the slow path: an art clipped out of the
        // frame strips' rows leaves those to the strips on every frame, so their rim gets one coat.
        let own = item.clip;
        let mut clipped = item.clone();
        clipped.clip = Some(own.map_or(clip, |own| own.intersect(clip)));
        let (w, h) = (pixels.width(), pixels.height());
        let piece = Item {
            image: None,
            id: format!("{}/edge", item.id),
            primitive: item.primitive.clone(),
            clip: own,
            raster: Some(Arc::new(Raster {
                pixels,
                origin: if vertical {
                    (0, start as u32)
                } else {
                    (start as u32, 0)
                },
                key: KEYS.hash_one((template.key, start, band)),
                base_key: None,
                changed: Damage::full(w, h),
                stretch: None,
                _charge: template.charge.clone(),
            })),
        };
        Ok(Some((clipped, piece)))
    }
    fn edge_key(spec: &EdgeSpec<'_>, item: &Item, scale: f32) -> u64 {
        let mut hash = KEYS.build_hasher();
        let base = item.raster.as_ref().map_or(0, |r| r.key);
        (
            base,
            scale.to_bits(),
            spec.edge as u8,
            matches!(spec.kind, EdgeKind::Shadow { .. }),
        )
            .hash(&mut hash);
        for v in [
            spec.body.x,
            spec.body.y,
            spec.body.w,
            spec.body.h,
            spec.f.x,
            spec.f.y,
            spec.f.w,
            spec.f.h,
        ] {
            v.to_bits().hash(&mut hash);
        }
        hash.finish()
    }
    /// Build the growing-edge templates of a reveal's parts unless cached (a worker's hand-off).
    fn ensure_edges(
        &mut self,
        scene: &Scene,
        items: &[Item],
        parts: &[(usize, Primitive)],
        scale: f32,
    ) {
        let art = scene.motion.as_ref().and_then(|m| m.art.as_ref());
        for (index, _) in parts {
            let Some(item) = items.get(*index) else {
                continue;
            };
            match (&item.primitive, art) {
                (_, Some(art)) if art.index == *index => {
                    self.ensure_edge(scene, item, EdgeKind::Art(art), scale);
                }
                (
                    Primitive::Shadow {
                        radius,
                        blur,
                        spread,
                        dy,
                        alpha,
                        ..
                    },
                    _,
                ) => self.ensure_edge(
                    scene,
                    item,
                    EdgeKind::Shadow {
                        radius: *radius,
                        blur: *blur,
                        spread: *spread,
                        dy: *dy,
                        alpha: *alpha,
                    },
                    scale,
                ),
                _ => {}
            }
        }
    }
    /// Build the edge template for this piece now unless it is already cached (a worker's bake calls
    /// it, so the first reveal frame does not pay for it).
    fn ensure_edge(&mut self, scene: &Scene, item: &Item, kind: EdgeKind<'_>, scale: f32) {
        // B0605: `edge_items` never reads a template this short (the key fixes the length).
        let spec = Self::edge_spec(scene, item, kind, scale);
        let Some(spec) = spec.filter(|spec| spec.length >= 2. * EDGE_MIN_REVEALED) else {
            return;
        };
        let key = Self::edge_key(&spec, item, scale);
        if self.edges.iter().all(|(k, _)| *k != key) {
            let built = self.build_edge(&spec, item, scale, key).ok().flatten();
            self.edges.retain(|(k, _)| *k != key);
            if self.edges.len() >= 2 {
                self.edges.remove(0);
            }
            self.edges.push((key, built));
        }
    }
    /// Rasterise the growing edge once, at a ghost progress where it is clear of the origin join, and check that
    /// it is a faithful copy of the open-state raster's own edge (else None: the slow path stays correct).
    fn build_edge(
        &mut self,
        spec: &EdgeSpec<'_>,
        item: &Item,
        scale: f32,
        key: u64,
    ) -> Result<Option<EdgeTemplate>> {
        let _profile = bead_core::profile::Span::new("reveal_edge_build");
        #[cfg(test)]
        EDGE_BUILDS.set(EDGE_BUILDS.get() + 1);
        let Some(base) = item.raster.as_ref() else {
            return Ok(None);
        };
        let EdgeSpec {
            kind,
            edge,
            body,
            f,
            vertical,
            far,
            origin,
            extent,
            ref lead_of,
            length,
        } = *spec;
        let inside = EDGE_INSIDE
            + match kind {
                EdgeKind::Art(_) => 0.,
                EdgeKind::Shadow { blur, spread, .. } => blur * 3. + spread,
            };
        let ghost_progress = ((EDGE_MIN_REVEALED + 24.) / length).clamp(0.5, 0.9);
        let ghost_body = Scene::revealed(body, edge, ghost_progress);
        let ghost = lead_of(ghost_body);
        // The artwork may reach past its body (a joined fillet): the band covers all of it.
        let outside = match kind {
            EdgeKind::Art(_) if far => {
                EDGE_OUTSIDE.max(origin + extent as f32 / scale - lead_of(body))
            }
            EdgeKind::Art(_) => EDGE_OUTSIDE.max(lead_of(body) - origin),
            EdgeKind::Shadow { .. } => EDGE_OUTSIDE,
        };
        let (low, high) = if far {
            (ghost - inside, ghost + outside)
        } else {
            (ghost - outside, ghost + inside)
        };
        let first = (((low - origin) * scale).floor() as i64).max(0);
        let last = (((high - origin) * scale).ceil() as i64).min(extent as i64);
        if last - first < 4 {
            return Ok(None);
        }
        let drawn = base.extent(f, scale);
        let (w, h) = if vertical {
            (drawn.0, (last - first) as u32)
        } else {
            ((last - first) as u32, drawn.1)
        };
        let pixels = match kind {
            EdgeKind::Art(art) => {
                let (a, b) = (first as f32 / scale, last as f32 / scale);
                let crop = if vertical {
                    Rect::new(f.x, origin + a, f.w, b - a)
                } else {
                    Rect::new(origin + a, f.y, b - a, f.h)
                };
                let (_, bytes) = (art.draw)(ghost_body, Some(crop));
                crate::svg_pixmap(&bytes, w, h)?
            }
            EdgeKind::Shadow {
                radius,
                blur,
                spread,
                dy,
                alpha,
            } => {
                let m = blur * 3. + spread;
                let grown = Rect::new(
                    ghost_body.x - m,
                    ghost_body.y - m + dy,
                    ghost_body.w + 2. * m,
                    ghost_body.h + 2. * m,
                );
                // B0622: the ghost is read from its template as `shadow_raster` would copy it.
                let stretch = crate::shadow_stretch(grown, radius, blur, scale);
                #[cfg(test)]
                let stretch = stretch.filter(|_| !REVEAL_ONE_TO_ONE.get());
                let whole = match stretch {
                    Some((size, _)) => crate::shadow_template(size, radius, blur, alpha, scale)?,
                    None => Arc::new(crate::shadow_pixmap(grown, radius, blur, alpha, scale)?),
                };
                // The ghost raster starts at its own origin; the band is cut at the item's pixel rows/columns.
                let offset = if vertical {
                    ((grown.y - origin) * scale).round() as i64
                } else {
                    ((grown.x - origin) * scale).round() as i64
                };
                let mut band = Pixmap::new(w, h).ok_or("edge band allocation")?;
                let size = crate::dimensions(grown, scale);
                let (sw, sh) = (i64::from(size.0), i64::from(size.1));
                let texel = drawn_texels(&whole, stretch.map(|s| s.1), size);
                for y in 0..h as i64 {
                    for x in 0..w as i64 {
                        let (sx, sy) = if vertical {
                            (x, y + first - offset)
                        } else {
                            (x + first - offset, y)
                        };
                        if sx >= 0 && sx < sw && sy >= 0 && sy < sh {
                            let o = (y * i64::from(w) + x) as usize * 4;
                            band.data_mut()[o..o + 4].copy_from_slice(&texel(sx as u32, sy as u32));
                        }
                    }
                }
                Arc::new(band)
            }
        };
        let at = |p: &Pixmap, x: u32, y: u32| {
            let i = (y * p.width() + x) as usize * 4;
            [
                p.data()[i],
                p.data()[i + 1],
                p.data()[i + 2],
                p.data()[i + 3],
            ]
        };
        let close = |a: [u8; 4], b: [u8; 4], tolerance: i32| {
            a.iter()
                .zip(b)
                .all(|(a, b)| (i32::from(*a) - i32::from(b)).abs() <= tolerance)
        };
        // The band must start in plain interior (rows beside the body side are identical) ...
        let (inner, next) = if far {
            (0, 1)
        } else {
            (last - first - 1, last - first - 2)
        };
        let uniform = if vertical {
            (0..w).all(|x| close(at(&pixels, x, inner as u32), at(&pixels, x, next as u32), 2))
        } else {
            (0..h).all(|y| close(at(&pixels, inner as u32, y), at(&pixels, next as u32, y), 2))
        };
        // ... and equal (colour gradient aside) to the open-state raster around its own edge.
        let shift = (((lead_of(body) - ghost) * scale).round() as i64).max(-first);
        // The edge may sit half a pixel off the raster's own (whole-pixel shifts), so each template channel
        // must lie between the raster's neighbouring pixels along the growth axis (plus a gradient margin).
        let within = |template: [u8; 4], around: [[u8; 4]; 3]| {
            (0..4).all(|c| {
                let low = around.iter().map(|p| i32::from(p[c])).min().unwrap_or(0) - 28;
                let high = around.iter().map(|p| i32::from(p[c])).max().unwrap_or(0) + 28;
                (low..=high).contains(&i32::from(template[c]))
            })
        };
        // Band lines the open-state raster lacks (before its first or past its last line) must be empty:
        // `edge_items` trims them, so a panel at rest or just starting to move still slides the band.
        let (lines, across) = if vertical { (h, w) } else { (w, h) };
        let texel = drawn_texels(&base.pixels, base.stretch, drawn);
        let matches = (0..lines).all(|i| {
            let line = i64::from(i) + first + shift;
            (0..across).step_by(3).all(|k| {
                let (x, y) = if vertical { (k, i) } else { (i, k) };
                if line < 0 || line >= extent as i64 {
                    return at(&pixels, x, y)[3] == 0;
                }
                if line == 0 || line + 1 >= extent as i64 {
                    return true;
                }
                let line = line as u32;
                let around = if vertical {
                    [-1, 0, 1].map(|d| texel(k, (line as i32 + d) as u32))
                } else {
                    [-1, 0, 1].map(|d| texel((line as i32 + d) as u32, k))
                };
                within(at(&pixels, x, y), around)
            })
        });
        if !uniform || !matches {
            bead_core::vprintln!(
                "REVEAL_EDGE unusable uniform={uniform} matches={matches} band={first}..{last} shift={shift} extent={extent} ghost={ghost}"
            );
            return Ok(None);
        }
        let charge = self
            .raster_budget
            .get_or_insert_with(|| {
                bead_core::cache::Budget::new("retained-cpu-rasters", LIVE_RASTER_LIMIT)
            })
            .reserve(pixels.data().len() + 192)?;
        Ok(Some(EdgeTemplate {
            pixels,
            lead: (ghost - origin) * scale,
            start: first,
            key,
            charge,
        }))
    }
    /// B0067: a worker-prepared frame of a panel that is still growing out of its edge. The prepared items keep their
    /// open-state clips and shapes, so the presenter derives the frame for this progress: the body fill and its
    /// shadow take the reshaped primitives of `Scene::reveal` (the shadow gets a raster of its new size), everything
    /// else is clipped to the reveal window. None when the scene is not revealing or does not match the frame.
    fn revealed_frame(
        &mut self,
        scene: &Scene,
        frame: &Arc<Frame>,
        scale: f32,
    ) -> Result<Option<Frame>> {
        let Some(motion) = scene
            .motion
            .as_ref()
            .filter(|m| m.reveal && m.progress < 1.)
        else {
            return Ok(None);
        };
        let Some(_window) = scene.reveal_window() else {
            return Ok(None);
        };
        if frame.items.len() != scene.primitives.len() {
            return Ok(None);
        }
        let mut items = frame.items.clone();
        let mut edge_pieces = Vec::new();
        for (index, item) in items.iter_mut().enumerate() {
            if motion.parts.iter().any(|(i, _)| *i == index) {
                if motion.origin.is_some() {
                    item.clip = scene.clip_at(index); // B0499b: the joined edge's clip morphs too
                }
                let kind = match (&item.primitive, motion.art.as_ref()) {
                    (_, Some(art)) if art.index == index => Some(EdgeKind::Art(art)),
                    (
                        Primitive::Shadow {
                            radius,
                            blur,
                            spread,
                            dy,
                            alpha,
                            ..
                        },
                        _,
                    ) => Some(EdgeKind::Shadow {
                        radius: *radius,
                        blur: *blur,
                        spread: *spread,
                        dy: *dy,
                        alpha: *alpha,
                    }),
                    _ => None,
                };
                if let Some(kind) = kind
                    && let Some((clipped, piece)) = self.edge_items(scene, item, kind, scale)?
                {
                    *item = clipped;
                    edge_pieces.push((index + 1, piece));
                    continue;
                }
                let shaped = scene.primitives[index].clone();
                if matches!(shaped, Primitive::Shadow { .. } | Primitive::Image { .. }) {
                    let content = Scene {
                        opacity: 1.,
                        motion: None,
                        resource_revision: scene.resource_revision,
                        asset_data: if matches!(&shaped, Primitive::Image { .. }) {
                            scene.asset_data.clone()
                        } else {
                            Default::default()
                        },
                        clips: Default::default(),
                        layers: Vec::new(),
                        prepared: Default::default(),
                        font_files: Vec::new(),
                        width: scene.width,
                        slide: None,
                        primitives: vec![local(&shaped)],
                        offset: (0., 0.),
                        bounds: scene.bounds,
                        input_islands: None,
                        key_repeat: None,
                        palette_at_rest: false,
                    };
                    let raster_profile = bead_core::profile::Span::new("reveal_art_raster");
                    let sliced = match (&shaped, motion.art.as_ref()) {
                        (Primitive::Image { rect, .. }, Some(art))
                            if art.index == index && motion.origin.is_none() =>
                        {
                            let open = Scene::revealed(art.body, motion.edge, motion.progress);
                            if open.w.min(open.h) < 1. {
                                // The closing tail: under a pixel of panel shows nothing (a blank pixel).
                                Pixmap::new(1, 1)
                            } else {
                                sliced_art(art, motion.edge, motion.progress, *rect, scale)
                            }
                        }
                        _ => None,
                    };
                    // B0622: a CPU shadow pose is its template stretched, as at rest (B0428).
                    let stretched = match shaped {
                        Primitive::Shadow {
                            rect,
                            radius,
                            blur,
                            alpha,
                            ..
                        } if self.image_policy == ImagePolicy::Dense => {
                            crate::shadow_stretch(rect, radius, blur, scale)
                                .map(|(size, cut)| (size, cut, [radius, blur, alpha]))
                        }
                        _ => None,
                    };
                    #[cfg(test)]
                    let stretched = stretched.filter(|_| !REVEAL_ONE_TO_ONE.get());
                    let (pixels, key) = if let Some((size, _, [radius, blur, alpha])) = stretched {
                        let shape = [radius, blur, alpha].map(f32::to_bits);
                        let key = KEYS.hash_one((size, shape, scale.to_bits()));
                        (
                            crate::shadow_template(size, radius, blur, alpha, scale)?,
                            key,
                        )
                    } else if let Some(pixels) = sliced {
                        let pose = (motion.progress.to_bits(), scale.to_bits());
                        let key = KEYS.hash_one((pose, pixels.width(), pixels.height()));
                        (Arc::new(pixels), key)
                    } else {
                        self.raster.prepare(&content, scale)?;
                        let texture = crate::key(&content.primitives[0], scale);
                        let key = KEYS.hash_one(&texture);
                        let pixels = self
                            .raster
                            .textures
                            .remove(&texture)
                            .ok_or("missing prepared reveal raster")?;
                        (Arc::new(pixels), key)
                    };
                    drop(raster_profile);
                    let bytes = pixels.data().len() + 192;
                    let charge = self
                        .raster_budget
                        .get_or_insert_with(|| {
                            bead_core::cache::Budget::new("retained-cpu-rasters", LIVE_RASTER_LIMIT)
                        })
                        .reserve(bytes)?;
                    let raster = Some(Arc::new(Raster {
                        changed: Damage::full(pixels.width(), pixels.height()),
                        pixels,
                        origin: (0, 0),
                        key,
                        base_key: None,
                        stretch: stretched.map(|(_, cut, _)| cut),
                        _charge: charge,
                    }));
                    if matches!(shaped, Primitive::Shadow { .. }) && item.raster.is_some() {
                        // B0310: the open-state raster stays in the frame, clipped out, so a texture presenter
                        // uploads it in the held first pose and not when the growing edge first slides it.
                        let mut pose = item.clone();
                        pose.id = format!("{}/pose", item.id);
                        (pose.raster, pose.primitive) = (raster, shaped);
                        item.clip = Some(Rect::new(0., 0., 0., 0.));
                        edge_pieces.push((index + 1, pose));
                        continue;
                    }
                    item.image = None;
                    item.raster = raster;
                }
                item.primitive = shaped;
            } else {
                let (dx, dy) = scene.content_offset(index);
                item.primitive = scene.primitives[index].translated(dx, dy);
                item.clip = scene.clip_at(index);
            }
        }
        for (at, piece) in edge_pieces.into_iter().rev() {
            items.insert(at, piece);
        }
        let mut key = KEYS.build_hasher();
        frame.key.hash(&mut key);
        motion.progress.to_bits().hash(&mut key);
        Ok(Some(Frame {
            native_resource_budget: frame.native_resource_budget.clone(),
            _assets: frame._assets.clone(),
            items,
            scale: frame.scale,
            key: key.finish(),
            layer_count: frame.layer_count,
            layers: frame.layers.clone(),
            edges: Vec::new(),
            _accounting: None,
        }))
    }
    /// Account, validate and install a generated frame; release entries it does not use.
    fn finish_frame(
        &mut self,
        scene: &Scene,
        scale: f32,
        items: Vec<Item>,
        layers: Vec<LayerPose>,
        assets: Vec<Arc<AssetLease>>,
        key: u64,
    ) -> Result<Arc<Frame>> {
        let bytes = items
            .iter()
            .map(|i| {
                i.id.capacity() + crate::primitive_bytes(&i.primitive) + std::mem::size_of::<Item>()
                    // Conservatively cover a frame-owned raster delta wrapper,
                    // including frames that share the cache's original wrapper.
                    + i.raster.as_ref().map_or(0, |_| std::mem::size_of::<Raster>())
            })
            .sum::<usize>()
            + layers.capacity() * std::mem::size_of::<LayerPose>()
            + assets.capacity() * std::mem::size_of::<Arc<AssetLease>>();
        validate_frame_rasters(&items)?;
        // Validate the complete candidate while the previous frame remains
        // available. Old entries may be needed for the current paint and are
        // retired only after every fallible prepare step succeeds.
        loop {
            let retained_bytes = self
                .entries
                .values()
                .map(|entry| {
                    entry.raster.pixels.data().len()
                        + entry
                            .previous
                            .as_ref()
                            .map_or(0, |previous| previous.pixels.data().len())
                })
                .sum::<usize>();
            if self.entries.len() <= 1024 && retained_bytes <= STEADY_RASTER_LIMIT {
                break;
            }
            if self.evict_previous_variant() {
                continue;
            }
            let victim = self
                .entries
                .iter()
                .filter(|(_, e)| e.touched != self.serial)
                .min_by_key(|(_, e)| e.touched)
                .map(|(key, _)| key.clone());
            let Some(victim) = victim else {
                return Err("active retained rasters exceed cache budget".into());
            };
            self.entries.remove(&victim);
        }
        let accounting = Some(
            self.frame_budget
                .get_or_insert_with(|| {
                    bead_core::cache::Budget::new(
                        "prepared-frame-metadata",
                        8 * bead_core::cache::MIB,
                    )
                })
                .reserve(bytes)?,
        );
        let mut edges = Vec::new();
        if let Some(motion) = scene
            .motion
            .as_ref()
            .filter(|m| self.hand_off_edges && m.reveal && m.progress >= 1.)
        {
            let parts = if motion.parts.is_empty() {
                scene.reveal_parts()
            } else {
                motion.parts.clone()
            };
            self.ensure_edges(scene, &items, &parts, scale);
            edges = self.edges.clone();
        }
        let frame = Arc::new(Frame {
            native_resource_budget: self.resource_budget.clone(),
            _assets: assets,
            edges,
            _accounting: accounting,
            items,
            scale,
            key,
            layer_count: if scene.layers.is_empty() {
                scene.primitives.len()
            } else {
                scene.layers.len()
            },
            layers,
        });
        self.frame = Some(frame.clone());
        // A scroll source already materializes its visible rows and a small
        // neighbour window. Keeping every previously visited row here defeats
        // that bound: raster and node identities survive until the much larger
        // byte/entry LRU limits are reached. Keep the current frame's entries,
        // including its one exact prior image extent, and release stale rows.
        let scale_bits = scale.to_bits();
        self.entries
            .retain(|(_, bits), entry| *bits != scale_bits || entry.touched == self.serial);
        self.nodes
            .retain(|(_, bits), (_, touched)| *bits != scale_bits || *touched == self.serial);
        Ok(frame)
    }
    /// B8: a scene that repeats the last generated frame before its trailing fill layers
    /// (scroll feedback thumbs) reuses that frame's items and layer poses and builds only
    /// those layers. Every reused item is compared with the scene (posed, clipped) first.
    fn prepare_fill_tail(&mut self, scene: &Scene, scale: f32) -> Result<bool> {
        let (start, first) = fill_tail(scene);
        let (Some(tail), Some(previous)) = (self.fill_tail.as_ref(), self.frame.clone()) else {
            return Ok(false);
        };
        let tail_layers = &scene.layers[first..];
        if tail.start != start
            || tail.first_layer != first
            || tail.bounds != rect_bits(scene.bounds)
            || (start == scene.primitives.len() && previous.items.len() == start)
            || tail.frame != (Arc::as_ptr(&previous) as usize, previous.key)
            || previous.scale != scale
            || self.image_policy != ImagePolicy::Dense
            || self.font_files != scene.font_files
            || tail_layers.iter().zip(first..).any(|(layer, at)| {
                scene.layers.iter().enumerate().any(|(other_at, other)| {
                    (other_at != at && other.id == layer.id)
                        || other.parent.as_ref() == Some(&layer.id)
                })
            })
        {
            return Ok(false);
        }
        let mut owned = vec![false; start];
        for (layer, pose) in scene.layers[..first].iter().zip(&previous.layers) {
            if pose.layer.id != layer.id
                || pose.layer.parent.as_deref() != layer.parent.as_deref()
                || pose.bounds != layer.bounds
                || pose.layer.own.len() != layer.own.len()
                || layer.own.end > start
            {
                return Ok(false);
            }
            for (id, index) in pose.layer.own.iter().zip(layer.own.clone()) {
                if previous.items[index].id != *id {
                    return Ok(false);
                }
                owned[index] = true;
            }
        }
        let mut asset_keys = self.seeded_asset_hashes(scene);
        let planes = moving_planes(scene);
        for (index, primitive) in scene.primitives[..start].iter().enumerate() {
            let item = &previous.items[index];
            // An unowned primitive's id is `primitive-{index}/{kind}/0`.
            let unowned_id = || {
                item.id
                    .strip_prefix("primitive-")
                    .and_then(|rest| rest.split_once('/'))
                    .and_then(|(n, _)| n.parse::<usize>().ok())
                    == Some(index)
            };
            if item.clip != scene.clip_at(index)
                || !same_primitive(&item.primitive, primitive)
                || (!owned[index] && !unowned_id())
                || (matches!(primitive, Primitive::Image { .. })
                    && item.raster.as_ref().is_some_and(|raster| {
                        // B0545: a failed image's blank is keyed `!signature`.
                        let key = signature(scene, primitive, scale, &mut asset_keys);
                        raster.key != key && raster.key != !key
                    }))
                // B0419: a plane that starts or stops moving needs other rasters.
                || (matches!(primitive, Primitive::Image { .. } | Primitive::Text { .. })
                    && item.raster.is_none()
                        != raster_hidden_by_own_clip(scene, index, primitive, &planes))
            {
                return Ok(false);
            }
        }
        let mut hash = tail.hash.clone();
        // Reused entries and nodes stay current, exactly as a full prepare would touch them.
        self.serial += 1;
        let scale_bits = scale.to_bits();
        for ((_, bits), entry) in &mut self.entries {
            if *bits == scale_bits {
                entry.touched = self.serial;
            }
        }
        for ((_, bits), (_, touched)) in &mut self.nodes {
            if *bits == scale_bits {
                *touched = self.serial;
            }
        }
        let mut items = Vec::with_capacity(scene.primitives.len());
        items.extend_from_slice(&previous.items[..start]);
        let mut keys = vec![0; scene.primitives.len()];
        for (layer, index) in tail_layers.iter().zip(start..) {
            let primitive = &scene.primitives[index];
            let id = format!("{}/fill/0", layer.id);
            keys[index] = signature(scene, primitive, scale, &mut asset_keys);
            id.hash(&mut hash);
            keys[index].hash(&mut hash);
            hash_primitive(primitive, false, &mut hash);
            let clip = scene.clip_at(index);
            if let Some(clip) = clip {
                for value in [clip.x, clip.y, clip.w, clip.h] {
                    value.to_bits().hash(&mut hash);
                }
            }
            let (dx, dy) = scene.content_offset(index);
            items.push(Item {
                image: None,
                id,
                primitive: primitive.translated(dx, dy),
                clip,
                raster: None,
            });
        }
        let mut layers = Vec::with_capacity(scene.layers.len());
        layers.extend_from_slice(&previous.layers[..first]);
        for layer in tail_layers {
            let key = layer_key(layer, &items, &keys, &[])?;
            layers.push(LayerPose {
                layer: self.retained_node(layer, &items, Vec::new(), key, scale)?,
                bounds: layer.bounds,
            });
        }
        let frame = self.finish_frame(scene, scale, items, layers, Vec::new(), hash.finish())?;
        if let Some(tail) = self.fill_tail.as_mut() {
            tail.frame = (Arc::as_ptr(&frame) as usize, frame.key);
        }
        self.remember_asset_hashes(scene, &asset_keys);
        #[cfg(test)]
        FILL_TAIL_HITS.set(FILL_TAIL_HITS.get() + 1);
        Ok(true)
    }
    /// The remembered hashes of the assets whose allocation is unchanged, so `signature` skips them.
    fn seeded_asset_hashes(&self, scene: &Scene) -> BTreeMap<PathBuf, u64> {
        scene
            .asset_data
            .iter()
            .filter_map(|(path, bytes)| {
                let (weak, hash) = self.asset_hashes.get(path)?;
                (weak.strong_count() > 0 && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(bytes)))
                    .then(|| (path.clone(), *hash))
            })
            .collect()
    }
    /// Remember this prepare's asset hashes; this also drops dead and unused entries.
    fn remember_asset_hashes(&mut self, scene: &Scene, hashes: &BTreeMap<PathBuf, u64>) {
        self.asset_hashes = hashes
            .iter()
            .filter_map(|(path, hash)| {
                Some((
                    path.clone(),
                    (Arc::downgrade(scene.asset_data.get(path)?), *hash),
                ))
            })
            .collect();
    }
    /// The retained node for `layer` with content `key`, reused while the key holds.
    fn retained_node(
        &mut self,
        layer: &crate::SceneLayer,
        items: &[Item],
        child_ids: Vec<&str>,
        key: u64,
        scale: f32,
    ) -> Result<Arc<RetainedLayer>> {
        self.node_key.0.clear();
        self.node_key.0.push_str(&layer.id);
        self.node_key.1 = scale.to_bits();
        let held = self.nodes.get(&self.node_key);
        if held.is_none_or(|(old, _)| old.key != key) {
            let own: Vec<String> = layer.own.clone().map(|i| items[i].id.clone()).collect();
            let child_ids: Vec<String> = child_ids.into_iter().map(str::to_owned).collect();
            let bytes = 192
                + 2 * layer.id.len()
                + layer.parent.as_deref().map_or(0, str::len)
                + (own.capacity() + child_ids.capacity()) * std::mem::size_of::<String>()
                + own
                    .iter()
                    .chain(&child_ids)
                    .map(String::capacity)
                    .sum::<usize>();
            let budget = self.node_budget.get_or_insert_with(|| {
                bead_core::cache::Budget::new("retained-node-metadata", 8 * bead_core::cache::MIB)
            });
            let charge = loop {
                match budget.reserve(bytes) {
                    Ok(c) => break c,
                    Err(e) => {
                        let victim = self
                            .nodes
                            .iter()
                            .filter(|(_, (_, age))| *age != self.serial)
                            .min_by_key(|(_, (_, age))| *age)
                            .map(|(k, _)| k.clone());
                        if let Some(k) = victim {
                            self.nodes.remove(&k);
                        } else {
                            return Err(e.into());
                        }
                    }
                }
            };
            self.nodes.insert(
                slot_key(&layer.id, scale),
                (
                    Arc::new(RetainedLayer {
                        _charge: charge,
                        id: layer.id.to_string(),
                        parent: layer.parent.as_deref().map(str::to_owned),
                        own,
                        children: child_ids,
                        key,
                    }),
                    self.serial,
                ),
            );
            self.node_updates += 1;
        }
        let node = self.nodes.get_mut(&self.node_key);
        let (retained, touched) = node.ok_or("retained node missing")?;
        *touched = self.serial;
        Ok(retained.clone())
    }
    pub fn prepare(&mut self, scene: &Scene, scale: f32) -> Result<()> {
        if self.image_policy != ImagePolicy::Dense && self.resource_budget.is_none() {
            let budget = bead_core::cache::Budget::new(
                "retained-view-resources",
                40 * bead_core::cache::MIB,
            );
            self.raster_budget = Some(budget.clone());
            self.upload_budget = Some(budget.clone());
            self.node_budget = Some(budget.clone());
            self.frame_budget = Some(budget.clone());
            self.resource_budget = Some(budget);
            self.bake_scratch_budget = Some(bead_core::cache::Budget::new(
                "image-bake-scratch",
                // B0551: a 50 MP JPEG's Fill (about 178 MB).
                192 * bead_core::cache::MIB,
            ));
        }
        if let Some(frame) = scene
            .prepared
            .get(&scale.to_bits())
            .filter(|frame| prepared_rasters_match_visibility(scene, frame))
            .filter(|frame| {
                // B0428: GL draws rasters 1:1, so it re-prepares a frame with stretched ones.
                frame.items.iter().all(|item| match self.image_policy {
                    ImagePolicy::Dense => item.image.is_none(),
                    _ => item.raster.iter().all(|raster| raster.stretch.is_none()),
                })
            })
        {
            // B0605: adopt the worker's templates as one set (appending kept one per resize bake).
            // A frame without them builds its own in its first reveal pose (`edge_items`).
            if scene.motion.as_ref().is_some_and(|m| m.reveal) && !frame.edges.is_empty() {
                self.edges.clone_from(&frame.edges);
            }
            let pose = scene
                .motion
                .as_ref()
                .filter(|m| m.reveal && m.progress < 1.)
                .map(|m| (frame.key, m.progress.to_bits(), scale.to_bits(), m.open));
            let candidate = if let (Some(pose), Some((last, revealed))) =
                (pose, &self.revealed_pose)
                && *last == pose
            {
                // This exact pose was validated before it entered the cache.
                revealed.clone()
            } else {
                let candidate = match self.revealed_frame(scene, frame, scale)? {
                    Some(revealed) => Arc::new(revealed),
                    None => frame.clone(),
                };
                if !self
                    .validated_frame
                    .upgrade()
                    .is_some_and(|validated| Arc::ptr_eq(&validated, &candidate))
                {
                    // Image upload sizes can change while hydrating, so cache only immutable frames.
                    validate_frame_rasters(&candidate.items)?;
                    if candidate.items.iter().all(|item| item.image.is_none()) {
                        self.validated_frame = Arc::downgrade(&candidate);
                    }
                }
                candidate
            };
            // Validate before retiring the last good fallback. Worker-prepared
            // frames own their rasters and nodes after this hand-off.
            if !self.entries.is_empty() || !self.nodes.is_empty() {
                self.entries.clear();
                self.nodes.clear();
                self.raster = CpuRenderer::default();
                self.font_files.clear();
                self.stored.clear();
            }
            self.frame = Some(candidate);
            self.revealed_pose = pose.zip(self.frame.clone());
            self.fill_tail = None;
            return Ok(());
        }
        if !scale.is_finite() || scale <= 0. {
            return Err("invalid layer scale".into());
        }
        if self.prepare_fill_tail(scene, scale)? {
            return Ok(());
        }
        self.asset_leases
            .retain(|_, lease| lease.strong_count() > 0);
        let assets = if self.resource_budget.is_some() {
            scene
                .asset_data
                .values()
                .cloned()
                .map(|bytes| self.asset_lease(bytes))
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        self.image_payloads
            .retain(|_, payload| payload.strong_count() > 0);
        self.serial += 1;
        if self.font_files != scene.font_files {
            self.raster = CpuRenderer::default();
            self.font_files = scene.font_files.clone();
            // B0628: a text key holds the font paths only.
            self.stored.clear();
        }
        let mut owners = vec![std::borrow::Cow::Borrowed(""); scene.primitives.len()];
        for layer in &scene.layers {
            for index in layer.own.clone() {
                let owner = owners
                    .get_mut(index)
                    .ok_or("invalid layer primitive range")?;
                if !owner.is_empty() {
                    return Err("overlapping layer ownership".into());
                }
                *owner = std::borrow::Cow::Borrowed(layer.id.as_str());
            }
        }
        for (index, owner) in owners.iter_mut().enumerate() {
            if owner.is_empty() {
                *owner = std::borrow::Cow::Owned(format!("primitive-{index}"));
            }
        }
        let mut ordinals = BTreeMap::<(&str, &'static str), usize>::new();
        let mut items = Vec::with_capacity(scene.primitives.len());
        let mut keys = Vec::with_capacity(scene.primitives.len());
        let mut asset_keys = self.seeded_asset_hashes(scene);
        let mut frame_hash = KEYS.build_hasher();
        let mut raster_scene = None;
        let mut fresh_rasters: BTreeMap<u64, (Arc<Pixmap>, (u32, u32))> = BTreeMap::new();
        let mut kept = Vec::new();
        // Bounds are four finite f32 values. Hash their bits directly instead of
        // allocating and JSON-serializing a temporary vector for every frame.
        for value in [
            scene.bounds.x,
            scene.bounds.y,
            scene.bounds.w,
            scene.bounds.h,
        ] {
            value.to_bits().hash(&mut frame_hash);
        }
        let (tail_start, tail_layer) = fill_tail(scene);
        let mut tail_hash = None;
        // B0318: rasters kept for this frame only, because admission refused them.
        let mut transient = (0usize, Vec::new());
        let mut prefetch = Vec::new();
        let mut bake = Vec::new();
        let planes = moving_planes(scene);
        for (index, primitive) in scene.primitives.iter().enumerate() {
            if index == tail_start {
                tail_hash = Some(frame_hash.clone());
            }
            let kind = match primitive {
                Primitive::Arc { .. } => "arc",
                Primitive::Polyline { .. } => "polyline",
                Primitive::Rounded { .. } => "fill",
                Primitive::Text { .. } => "text",
                Primitive::Image { .. } => "image",
                Primitive::Shadow { .. } => "shadow",
                Primitive::Graph { .. } => "graph",
            };
            let owner = owners[index].as_ref();
            let ordinal = ordinals.entry((owner, kind)).or_default();
            let mut id = format!("{owner}/{kind}/{ordinal}");
            *ordinal += 1;
            let key = signature(scene, primitive, scale, &mut asset_keys);
            keys.push(key);
            id.hash(&mut frame_hash);
            key.hash(&mut frame_hash);
            hash_primitive(primitive, false, &mut frame_hash);
            let clip = scene.clip_at(index);
            if let Some(clip) = clip {
                for value in [clip.x, clip.y, clip.w, clip.h] {
                    value.to_bits().hash(&mut frame_hash);
                }
            }
            let raster_hidden = raster_hidden_by_own_clip(scene, index, primitive, &planes);
            // Reshaped reveal artwork uses the existing exact growing-edge path.
            let reshaped_reveal = scene.motion.as_ref().is_some_and(|motion| {
                motion.reveal && motion.parts.iter().any(|(part, _)| *part == index)
            });
            // B0328: bake at bake_size, so the key and payload (B0428: or raster) ignore the rect.
            let baked = match primitive {
                Primitive::Image {
                    bake_size: Some((w, h)),
                    blur,
                    fit,
                    radius,
                    clip_polygon,
                    ..
                } if *blur == 0.
                    && !raster_hidden
                    && !reshaped_reveal
                    // B0428b: a CPU raster stretches only a plain fill; corners, clips and crops stay per rect.
                    && (self.image_policy != ImagePolicy::Dense
                        || (*radius == 0.
                            && clip_polygon.is_none()
                            && matches!(fit, crate::ImageFit::Fill))) =>
                {
                    let mut baked = primitive.clone();
                    if let Primitive::Image { rect, .. } = &mut baked {
                        (rect.w, rect.h) = (*w, *h);
                    }
                    Some(baked)
                }
                _ => None,
            };
            let source = baked.as_ref().unwrap_or(primitive);
            let source_key = if baked.is_some() {
                signature(scene, source, scale, &mut asset_keys)
            } else {
                key
            };
            let image = if self.image_policy != ImagePolicy::Dense
                && !raster_hidden
                && !reshaped_reveal
            {
                if let Primitive::Image {
                    path,
                    blur,
                    fit,
                    clip_polygon,
                    radius,
                    tint,
                    ..
                } = primitive
                    && *blur == 0.
                {
                    let key = source_key;
                    if let Some(payload) = self.image_payloads.get(&key).and_then(Weak::upgrade) {
                        Some(payload)
                    } else if let Some(encoded) =
                        scene.asset_data.get(path).cloned().or_else(|| {
                            // B0545: a missing file or an unfilled icon slot gets no payload; its
                            // raster (below) draws nothing.
                            crate::read_asset(path).map(Arc::from).ok()
                        })
                    {
                        let svg = path.extension().is_some_and(|e| e == "svg");
                        // The native decode skips `load_image`, so a tinted image never takes it.
                        let native_cover = *fit == crate::ImageFit::Cover
                            && clip_polygon.is_none()
                            && *radius == 0.
                            && tint.is_none()
                            && !svg;
                        // B0551: a raster payload's sides stay within GL's usual MAX_TEXTURE_SIZE;
                        // the draw stretches it to its rect (an SVG's compact layout draws 1:1).
                        let (r, side) =
                            (rect(source), if svg { f32::MAX } else { MAX_TEXTURE_SIDE });
                        let scale = scale.min(side / r.w.max(r.h));
                        let target = crate::dimensions(r, scale);
                        // B0545: a header that does not decode is no native cover; its bake fails
                        // and it draws nothing.
                        let native = native_cover
                            .then(|| {
                                image::ImageReader::new(std::io::Cursor::new(encoded.as_ref()))
                                    .with_guessed_format()
                                    .ok()?
                                    .into_dimensions()
                                    .ok()
                            })
                            .flatten()
                            .filter(|(w, h)| {
                                u64::from(*w) * u64::from(*h)
                                    <= u64::from(target.0) * u64::from(target.1)
                                    && (*w).max(*h) as f32 <= MAX_TEXTURE_SIDE
                            });
                        let native_cover = native.is_some();
                        let (width, height) = native.unwrap_or(target);
                        let encoded = self.asset_lease(encoded)?;
                        let budget = self
                            .upload_budget
                            .get_or_insert_with(|| {
                                bead_core::cache::Budget::new(
                                    "image-upload-pixels",
                                    LIVE_RASTER_LIMIT,
                                )
                            })
                            .clone();
                        let recipe_charge = budget.reserve(
                            std::mem::size_of::<ImagePayload>() + crate::primitive_bytes(primitive),
                        )?;
                        let payload = Arc::new(ImagePayload {
                            key: {
                                let mut hash = KEYS.build_hasher();
                                key.hash(&mut hash);
                                "upload-image".hash(&mut hash);
                                hash.finish()
                            },
                            width,
                            height,
                            native_cover,
                            primitive: local(source),
                            encoded,
                            scale,
                            requested: Default::default(),
                            hydrated: Default::default(),
                            failure: Default::default(),
                            compact: Default::default(),
                            upload: Default::default(),
                            budget,
                            scratch_budget: self
                                .bake_scratch_budget
                                .as_ref()
                                .ok_or("image bake scratch budget missing")?
                                .clone(),
                            _recipe_charge: recipe_charge,
                        });
                        self.image_payloads.insert(key, Arc::downgrade(&payload));
                        Some(payload)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            // B0377: an image drawn at zero opacity and not hydrated yet (a pearl a far pick brings
            // in) neither bakes in nor gates its frame: it waits in `prefetch`, which the resource
            // worker hydrates behind the frame, so it is ready before it shows. A hydrated one
            // keeps its item, and so its texture.
            let (image, prefetched) = match image {
                Some(payload)
                    if primitive.opacity() <= 0.
                        && !payload.hydrated.load(std::sync::atomic::Ordering::Acquire) =>
                {
                    prefetch.push(payload);
                    (None, true)
                }
                Some(payload) => {
                    if self.image_policy == ImagePolicy::UploadOnly
                        && !payload.hydrated.load(std::sync::atomic::Ordering::Acquire)
                        && payload.failure().is_none()
                        && !bake.iter().any(|p| Arc::ptr_eq(p, &payload))
                    {
                        bake.push(payload.clone());
                    }
                    (Some(payload), false)
                }
                None => (None, false),
            };
            // B0331: a box with radial layers is a raster item like text and shadows.
            let gradient = matches!(
                primitive,
                Primitive::Rounded {
                    radial: Some(_),
                    ..
                }
            );
            // B0428: a CPU shadow is its template (`crate::shadow_stretch`) that paint stretches
            // like a bake_size image; a pinned (B0156) one is 1:1. B0622: a revealing panel's is
            // its template too, and its growing edge reads the drawn texels (`drawn_texels`).
            let template = match primitive {
                Primitive::Shadow {
                    rect: r,
                    radius,
                    blur,
                    alpha,
                    ..
                } if self.image_policy == ImagePolicy::Dense => {
                    let own = crate::shadow_key(*r, *radius, *blur, *alpha, scale);
                    let pinned = crate::PINNED_SHADOWS
                        .lock()
                        .is_ok_and(|pinned| pinned.iter().any(|(key, _)| *key == own));
                    crate::shadow_stretch(*r, *radius, *blur, scale)
                        .filter(|_| !pinned)
                        .map(|(size, cut)| (size, cut, [*radius, *blur, *alpha]))
                }
                _ => None,
            };
            #[cfg(test)]
            let template = template.filter(|_| !reveal_one_to_one(scene, index));
            let (key, stretch) = if let Some((size, cut, shape)) = template {
                let resized = KEYS.hash_one((size, shape.map(f32::to_bits), scale.to_bits()));
                (resized, Some(cut))
            } else if self.image_policy == ImagePolicy::Dense && baked.is_some() {
                (source_key, Some(0))
            } else {
                (key, None)
            };
            let raster = if (kind == "fill" && !gradient)
                || kind == "arc"
                || kind == "polyline"
                || kind == "graph"
                || raster_hidden
                || prefetched
                || image.is_some()
            {
                None
            } else {
                let slot = (std::mem::take(&mut id), scale.to_bits());
                if matches!(kind, "image" | "text")
                    && let Some(entry) = self.entries.get_mut(&slot)
                    && entry.raster.key != key
                    && entry
                        .previous
                        .as_ref()
                        .is_some_and(|raster| raster.key == key)
                {
                    let previous = entry.previous.take().unwrap();
                    let current = std::mem::replace(&mut entry.raster, previous);
                    entry.previous = Some(current);
                }
                if self
                    .entries
                    .get(&slot)
                    .is_none_or(|entry| entry.raster.key != key)
                {
                    let previous_frame_item = self
                        .frame
                        .as_ref()
                        .filter(|frame| frame.scale == scale)
                        .and_then(|frame| frame.items.get(index))
                        .filter(|item| {
                            let before = rect(&item.primitive);
                            let after = rect(primitive);
                            before.x == after.x && before.y == after.y
                        })
                        .map(|item| (item.id.clone(), item.raster.clone()));
                    let previous_frame_slot = previous_frame_item
                        .as_ref()
                        .map(|(id, _)| (id.clone(), scale.to_bits()));
                    let previous_frame_raster = previous_frame_item
                        .as_ref()
                        .and_then(|(_, raster)| raster.clone());
                    let previous_raster = previous_frame_raster
                        .clone()
                        .or_else(|| self.entries.get(&slot).map(|entry| entry.raster.clone()));
                    let cached_variant = matches!(kind, "image" | "text")
                        .then(|| {
                            previous_frame_slot
                                .as_ref()
                                .and_then(|previous_slot| self.entries.get(previous_slot))
                                .and_then(|entry| {
                                    if entry.raster.key == key {
                                        Some(entry.raster.clone())
                                    } else {
                                        entry
                                            .previous
                                            .as_ref()
                                            .filter(|raster| raster.key == key)
                                            .cloned()
                                    }
                                })
                                .or_else(|| {
                                    previous_frame_item
                                        .as_ref()
                                        .filter(|(previous_id, _)| *previous_id == slot.0)
                                        .and_then(|(_, raster)| raster.as_ref())
                                        .filter(|raster| raster.key == key)
                                        .cloned()
                                })
                        })
                        .flatten();
                    let started = std::time::Instant::now();
                    let existing = fresh_rasters.get(&key).cloned().or_else(|| {
                        // B0628: a raster an earlier page drew (after the slot's own variant).
                        let store = self.stored.get(&scale.to_bits())?;
                        let hit = store.get(&key).filter(|_| cached_variant.is_none());
                        hit.cloned()
                    });
                    let reused = existing.is_some() || cached_variant.is_some();
                    let (pixels, origin) = if let Some(raster) = existing {
                        raster
                    } else if let Some(raster) = cached_variant {
                        (raster.pixels.clone(), raster.origin)
                    } else if let Some((size, _, [radius, blur, alpha])) = template {
                        (
                            crate::shadow_template(size, radius, blur, alpha, scale)?,
                            (0, 0),
                        )
                    } else {
                        // A cache miss bakes one primitive, not the rest of its
                        // scene. Reuse its immutable context across missing rasters.
                        let content = raster_scene.get_or_insert_with(|| Scene {
                            opacity: 1.,
                            motion: scene.motion.clone(),
                            resource_revision: scene.resource_revision,
                            asset_data: scene.asset_data.clone(),
                            clips: Default::default(),
                            layers: Vec::new(),
                            prepared: Default::default(),
                            font_files: scene.font_files.clone(),
                            width: scene.width,
                            slide: scene.slide,
                            primitives: Vec::with_capacity(1),
                            offset: (0., 0.),
                            bounds: scene.bounds,
                            input_islands: None,
                            key_repeat: None,
                            palette_at_rest: false,
                        });
                        content.primitives.clear();
                        content.primitives.push(local(source));
                        self.raster.prepare(content, scale)?;
                        let pixels = self
                            .raster
                            .textures
                            .remove(&crate::key(&content.primitives[0], scale))
                            .ok_or("missing prepared raster")?;
                        let (pixels, origin) = if kind == "text" {
                            trim_text(pixels)?
                        } else {
                            (pixels, (0, 0))
                        };
                        let raster = (Arc::new(pixels), origin);
                        fresh_rasters.insert(key, raster.clone());
                        raster
                    };
                    fresh_rasters
                        .entry(key)
                        .or_insert_with(|| (pixels.clone(), origin));
                    // Prefer the last ordered paint slot: a replacement row can
                    // have a new state ID while most of its raster is unchanged.
                    // The presenter uses this delta only when its exact previous
                    // raster key, geometry, clip and opacity match.
                    let base_key = previous_raster.as_deref().map(|old| old.key);
                    let changed = previous_raster.as_deref().map_or_else(
                        || Damage::full(pixels.width(), pixels.height()),
                        |old| pixel_difference(&old.pixels, &pixels),
                    );
                    // Retain the same conservative per-entry byte cap even when
                    // identical nodes in this prepare share immutable pixels.
                    let bytes = pixels.data().len() + slot.0.capacity() + 192;
                    let budget = self.raster_budget.get_or_insert_with(|| {
                        bead_core::cache::Budget::new("retained-cpu-rasters", LIVE_RASTER_LIMIT)
                    });
                    let (mut skipped, mut refused) = (false, false);
                    let charge = loop {
                        match budget.reserve(bytes) {
                            Ok(c) => break c,
                            Err(_) => {
                                let previous_variant = self
                                    .entries
                                    .iter()
                                    .filter(|(_, entry)| entry.previous.is_some())
                                    .min_by_key(|(_, entry)| entry.touched)
                                    .map(|(key, _)| key.clone());
                                if let Some(previous_variant) = previous_variant {
                                    self.entries.get_mut(&previous_variant).unwrap().previous =
                                        None;
                                    continue;
                                }
                                let victim = self
                                    .entries
                                    .iter()
                                    .filter(|(_, e)| e.touched != self.serial)
                                    .min_by_key(|(_, e)| e.touched)
                                    .map(|(k, _)| k.clone());
                                if let Some(victim) = victim {
                                    self.entries.remove(&victim);
                                } else {
                                    // B0318: nothing left to evict. Keep the raster for this frame
                                    // without admission, up to a small bound; else skip it.
                                    refused = true;
                                    let (owner, cap) = budget.refusal(bytes);
                                    skipped = transient.0 + bytes > TRANSIENT_RASTER_LIMIT;
                                    let action = if skipped { "skipped" } else { "uncached" };
                                    bead_core::cache::report_degrade(owner, bytes, cap, action);
                                    if !skipped {
                                        transient.0 += bytes;
                                        transient.1.push(slot.clone());
                                    }
                                    break bead_core::cache::Charge::untracked(if skipped {
                                        0
                                    } else {
                                        bytes
                                    });
                                }
                            }
                        }
                    };
                    let (pixels, origin, changed) = if skipped {
                        let blank = Pixmap::new(1, 1).ok_or("skipped raster placeholder")?;
                        (Arc::new(blank), (0, 0), Damage::full(1, 1))
                    } else {
                        (pixels, origin, changed)
                    };
                    // B0545: a file or icon slot that failed to load keeps its blank under another
                    // key, so a later prepare tries it again (`load_image`'s caller paces that).
                    let failed = match primitive {
                        Primitive::Image { path, .. } => {
                            !scene.asset_data.contains_key(path) && crate::image_failed(path)
                        }
                        _ => false,
                    };
                    // B0628: neither a refused raster nor a failed image's blank (a switch back
                    // tries it again) is stored.
                    if !refused && !failed {
                        kept.push((key, pixels.clone(), origin));
                    }
                    let raster = Arc::new(Raster {
                        _charge: charge,
                        pixels,
                        origin,
                        key: if failed { !key } else { key },
                        base_key,
                        changed,
                        stretch: stretch.filter(|_| !skipped),
                    });
                    let previous = if matches!(kind, "image" | "text") {
                        self.entries
                            .remove(&slot)
                            .map(|entry| entry.raster)
                            .or(previous_frame_raster)
                    } else {
                        self.entries.remove(&slot);
                        None
                    };
                    self.entries.insert(
                        slot_key(&slot.0, scale),
                        Entry {
                            raster,
                            previous,
                            touched: self.serial,
                        },
                    );
                    if !reused {
                        self.builds += 1;
                        bead_core::vprintln!(
                            "PROFILE stage=layer_bake id={} total_ms={:.3} builds={}",
                            slot.0,
                            started.elapsed().as_secs_f64() * 1000.,
                            self.builds
                        );
                    }
                }
                let entry = self.entries.get_mut(&slot).ok_or("layer cache missing")?;
                entry.touched = self.serial;
                let raster = entry.raster.clone();
                id = slot.0;
                let previous = self
                    .frame
                    .as_ref()
                    .filter(|frame| frame.scale == scale)
                    .and_then(|frame| frame.items.get(index))
                    .filter(|item| {
                        let before = rect(&item.primitive);
                        let after = rect(primitive);
                        before.x == after.x && before.y == after.y
                    })
                    .and_then(|item| item.raster.as_ref());
                Some(
                    if let Some(previous) = previous
                        && previous.key != raster.key
                        && raster.base_key != Some(previous.key)
                    {
                        // The pixels can be cached while their comparison base is
                        // from an older frame. Refresh only frame-owned metadata.
                        let mut delta = (*raster).clone();
                        delta.base_key = Some(previous.key);
                        delta.changed = pixel_difference(&previous.pixels, &raster.pixels);
                        Arc::new(delta)
                    } else {
                        raster
                    },
                )
            };
            items.push(Item {
                image,
                id,
                primitive: {
                    let (dx, dy) = scene.content_offset(index);
                    primitive.translated(dx, dy)
                },
                clip,
                raster,
            });
        }
        let tail_hash = tail_hash.unwrap_or_else(|| frame_hash.clone());
        let mut children = BTreeMap::<&str, Vec<&str>>::new();
        for layer in &scene.layers {
            if let Some(parent) = &layer.parent {
                children
                    .entry(parent.as_str())
                    .or_default()
                    .push(layer.id.as_str());
            }
        }
        let mut layers = Vec::with_capacity(scene.layers.len());
        for layer in &scene.layers {
            let child_ids = children.remove(layer.id.as_str()).unwrap_or_default();
            let key = layer_key(layer, &items, &keys, &child_ids)?;
            layers.push(LayerPose {
                layer: self.retained_node(layer, &items, child_ids, key, scale)?,
                bounds: layer.bounds,
            });
        }
        while self.nodes.len() > 4096 {
            let victim = self
                .nodes
                .iter()
                .filter(|(_, (_, touched))| *touched != self.serial)
                .min_by_key(|(_, (_, touched))| *touched)
                .map(|(key, _)| key.clone());
            let Some(victim) = victim else {
                return Err("active layer tree exceeds node budget".into());
            };
            self.nodes.remove(&victim);
        }
        for slot in &transient.1 {
            self.entries.remove(slot);
        }
        self.keep_rasters(&items, kept, scale);
        prepare_images(&bake)?;
        self.remember_asset_hashes(scene, &asset_keys);
        let frame = self.finish_frame(scene, scale, items, layers, assets, frame_hash.finish())?;
        self.prefetch.retain(|payload| payload.scale != scale);
        self.prefetch.extend(prefetch);
        self.fill_tail = Some(FillTail {
            frame: (Arc::as_ptr(&frame) as usize, frame.key),
            start: tail_start,
            first_layer: tail_layer,
            bounds: rect_bits(scene.bounds),
            hash: tail_hash,
        });
        Ok(())
    }
}
fn intersection(a: Damage, b: Damage) -> Damage {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    Damage {
        x,
        y,
        w: (a.x + a.w).min(b.x + b.w).saturating_sub(x),
        h: (a.y + a.h).min(b.y + b.h).saturating_sub(y),
    }
}
fn fill_covers(primitive: &Primitive, offset: (f32, f32), scale: f32, clip: Damage) -> bool {
    let Primitive::Rounded {
        rect: r,
        radius,
        border,
        ..
    } = primitive
    else {
        return false;
    };
    let left = (r.x + offset.0) * scale;
    let top = (r.y + offset.1) * scale;
    let right = left + r.w * scale;
    let bottom = top + r.h * scale;
    let inset = border.as_ref().map_or(0., |(_, w)| *w * scale * 0.5) + 2.;
    let radius = radius.max(0.).min(r.w.min(r.h) * 0.5) * scale;
    let (x, y, x1, y1) = (
        clip.x as f32,
        clip.y as f32,
        (clip.x + clip.w) as f32,
        (clip.y + clip.h) as f32,
    );
    // B0445: each clip corner lies inside the fill's rounded corner (a rectangle inside the
    // shape needs no more), not merely clear of the corner squares.
    let arc = |dx: f32, dy: f32| dx.max(0.).hypot(dy.max(0.)) <= (radius - inset).max(0.);
    x >= left + inset
        && x1 <= right - inset
        && y >= top + inset
        && y1 <= bottom - inset
        && arc(left + radius - x, top + radius - y)
        && arc(x1 - (right - radius), top + radius - y)
        && arc(left + radius - x, y1 - (bottom - radius))
        && arc(x1 - (right - radius), y1 - (bottom - radius))
}
/// B0574: the larger band of `clip` (the target starts at `o` in it) that tiny-skia's 4x
/// supersampled scan covers 255 filling `crate::rounded(r, k)` by `t`: between the corners'
/// columns (a corner cubic stays in its corner box) or between their rows (only the straight
/// sides are edges there), rounded inward; a span starts at round(x) of x truncated to 1/64.
fn fill_interior(r: Rect, k: f32, t: Transform, clip: Damage, o: (u32, u32)) -> Damage {
    let k = k.min(r.w * 0.5).min(r.h * 0.5).max(0.);
    let cut = |lo: f32, hi: f32, (s, d): (f32, f32), from: u32, len: u32| {
        let (a, b) = (from as f32, (from + len) as f32);
        let start = (lo * s + d).ceil().max(a).min(b);
        let end = (hi * s + d).floor().max(start).min(b);
        (start as u32, (end - start) as u32)
    };
    let band = |(x0, x1): (f32, f32), (y0, y1): (f32, f32)| {
        let (x, w) = cut(x0, x1, (t.sx, t.tx), clip.x - o.0, clip.w);
        let (y, h) = cut(y0, y1, (t.sy, t.ty), clip.y - o.1, clip.h);
        Damage { x, y, w, h }
    };
    let (x1, y1) = (r.x + r.w, r.y + r.h);
    let narrow = band((r.x + k, x1 - k), (r.y, y1));
    let wide = band((r.x, x1), (r.y + k, y1 - k));
    std::cmp::max_by_key(narrow, wide, |d| u64::from(d.w) * u64::from(d.h))
}
/// B0574: a fill through `mask` (255 over its clip) that stores an opaque colour's `inner`
/// directly. Under a mask tiny-skia drops its memset, so each pixel there ran mask_u8, load_dst,
/// source_over and store for the same bytes (lowp, coverage and mask 255: div255(s * 255) = s,
/// then s + div255(d * 0) = s). B0602: tiny-skia still walked every 16-px chunk of it under a
/// zero mask, so the path, mapped as tiny-skia maps it, gets `inner` as a reversed contour at
/// whole px: no span crosses it, and outside it each sub-scanline keeps its winding and its span
/// ends (cut at whole px), so each pixel its coverage. Should a span reach in, the store below
/// overwrites it. Else (and for the test reference) the mask is 0 there for the paint (a zero
/// lane stores d, an all-zero chunk returns early), then 255 again.
fn fill_holed(
    target: &mut PixmapMut<'_>,
    mask: &mut Mask,
    path: &tiny_skia::Path,
    paint: &Paint,
    transform: Transform,
    inner: Damage,
    fill: [u8; 4],
) {
    let h = if fill[3] == 255 { inner.h } else { 0 };
    #[cfg(test)]
    let h = if OLD_FILL.get() { 0 } else { h };
    let (w, len) = (target.width() as usize, inner.w as usize);
    let rows = inner.y as usize..(inner.y + h) as usize;
    let cut = h > 0 && len > 0;
    #[cfg(test)]
    let cut = cut && B0584_OFF.get() & 64 == 0;
    let holed = cut.then(|| {
        let (x0, y0) = (inner.x as f32, inner.y as f32);
        let (x1, y1) = ((inner.x + inner.w) as f32, (inner.y + h) as f32);
        let mut b = PathBuilder::new();
        b.push_path(&path.clone().transform(transform)?);
        b.move_to(x0, y0);
        b.line_to(x0, y1);
        b.line_to(x1, y1);
        b.line_to(x1, y0);
        b.close();
        b.finish()
    });
    let holed = holed.flatten();
    let masked = if holed.is_some() { 0..0 } else { rows.clone() };
    for y in masked.clone() {
        let s = y * w + inner.x as usize;
        mask.data_mut()[s..s + len].fill(0);
    }
    match &holed {
        Some(holed) => {
            let identity = Transform::identity();
            target.fill_path(holed, paint, FillRule::Winding, identity, Some(&*mask));
            #[cfg(test)]
            HOLED_FILLS.set(HOLED_FILLS.get() + 1);
        }
        None => target.fill_path(path, paint, FillRule::Winding, transform, Some(&*mask)),
    }
    for y in masked {
        let s = y * w + inner.x as usize;
        mask.data_mut()[s..s + len].fill(255);
    }
    for y in rows {
        let s = y * w + inner.x as usize;
        let pixels = &mut target.data_mut()[s * 4..(s + len) * 4];
        pixels.as_chunks_mut::<4>().0.fill(fill);
        #[cfg(test)]
        DIRECT_FILLS.set(DIRECT_FILLS.get() + len);
    }
}
/// A scroll plane: its item range, its clip (the viewport) and the shift (baked - live).
pub(crate) type Shift = (std::ops::Range<usize>, Rect, (f32, f32));
/// The sum of the shifts of every plane containing item `index` (nested planes compose).
pub(crate) fn shift_for(index: usize, shifts: &[Shift]) -> (f32, f32) {
    shifts
        .iter()
        .filter(|(range, ..)| range.contains(&index))
        .fold((0., 0.), |sum, (.., s)| (sum.0 + s.0, sum.1 + s.1))
}
/// The shift and scissor for item `index` (`None`: culled). The innermost plane's clip stays put;
/// an inner clip moves with the shift.
pub(crate) fn placement(
    index: usize,
    own: Option<Rect>,
    bounds: Rect,
    shifts: &[Shift],
) -> Option<((f32, f32), Option<Rect>)> {
    let Some((_, plane, _)) = shifts
        .iter()
        .filter(|(range, ..)| range.contains(&index))
        .min_by_key(|(range, ..)| range.len())
    else {
        return Some(((0., 0.), own));
    };
    let shift = shift_for(index, shifts);
    let moved = bounds.translated(shift.0, shift.1);
    let sees =
        |a: Rect, b: Rect| a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;
    if !sees(moved, *plane) {
        return None;
    }
    // shortcut: an inner clip already cut by the viewport at bake time is shifted as cut, so content entering through it can be trimmed until the next sync; carry uncut inner clips (design `inner`) if that shows.
    let clip = match own {
        Some(c) if c != *plane => c.translated(shift.0, shift.1).intersect(*plane),
        _ => *plane,
    };
    Some((shift, Some(clip)))
}
/// B0419 U3b: the one shifted plane's content signature (content coordinates, so a re-bake that
/// main's shift compensates keeps it), its presented scroll position in device px and its
/// overlays' columns. Unless one solid opaque fill covering the clip is the last item under it,
/// Err names what is (B0441), or is "" for any other reason.
fn plane_copy_plan(
    scene: &Scene,
    items: &[Item],
    shifts: &[Shift],
    clip: Damage,
    (width, height, scale, format): (u32, u32, f32, PixelFormat),
) -> std::result::Result<(u64, f32, Vec<Damage>), &'static str> {
    let [(range, plane, shift)] = shifts else {
        return Err("");
    };
    // The plane's own layer: a wrapper layer can span the same range (B0445).
    let layer = scene
        .layers
        .iter()
        .find(|l| l.scroll.is_some() && (l.own.end..l.subtree_end) == *range);
    let p = layer.and_then(|l| l.scroll).ok_or("")?;
    let content = items.get(range.clone()).ok_or("")?;
    let at = scene.offset;
    let px = |r: Rect| intersection(clip, r.translated(at.0, at.1).pixels(scale, width, height));
    let reaches = |item: &Item, pad: f32| {
        let r = rect(&item.primitive);
        let r = Rect::new(r.x - pad, r.y - pad, r.w + 2. * pad, r.h + 2. * pad);
        px(r).w > 0 && px(r).h > 0
    };
    // B0447: an item its own clip cuts away from the plane's clip paints nothing there.
    let seen = |item: &Item| item.clip.is_none_or(|c| px(c).w > 0 && px(c).h > 0);
    let item = items[..range.start]
        .iter()
        .rfind(|item| reaches(item, 0.) && seen(item))
        .ok_or("none")?;
    let under = &item.primitive;
    let whole = item.clip.is_none_or(|c| px(c) == clip);
    let flat = flat_colour(item, clip, at, scale).filter(|_| whole);
    let kind = match under {
        _ if flat.is_some() => "",
        Primitive::Rounded { radial, .. } if radial.is_some() => "rounded_radial",
        Primitive::Rounded { fill, .. } if fill[3] < 255 => "rounded_alpha",
        Primitive::Rounded { .. } => "rounded_partial",
        Primitive::Image { .. } => "image",
        Primitive::Text { .. } => "text",
        Primitive::Shadow { .. } => "shadow",
        _ => "other",
    };
    if !kind.is_empty() || shift.0 != 0. {
        return Err(kind);
    }
    let mut hash = KEYS.build_hasher();
    let bits = [at.0, at.1, scale].map(f32::to_bits);
    (clip, format == PixelFormat::Bgra, bits).hash(&mut hash);
    (flat, item.raster.as_ref().map(|r| r.key)).hash(&mut hash);
    hash_primitive(under, false, &mut hash);
    for item in content {
        hash_primitive(&item.primitive, true, &mut hash);
        let (r, inner) = (rect(&item.primitive), item.clip.filter(|c| c != plane));
        let inner = inner.map(|c| [c.x, c.y + p.offset, c.w, c.h].map(f32::to_bits));
        ([r.x, r.y + p.offset].map(f32::to_bits), inner).hash(&mut hash);
    }
    // An overlay repaints its column over the clip's height: neither old nor new place ghosts.
    let column = |item: &Item| {
        let r = rect(&item.primitive);
        Damage {
            y: clip.y,
            h: clip.h,
            ..px(Rect::new(r.x - 4., r.y, r.w + 8., r.h))
        }
    };
    let overlays = items[range.end..]
        .iter()
        .filter(|item| reaches(item, 4.))
        .map(column)
        .collect();
    Ok((hash.finish(), (p.offset - shift.1) * scale, overlays))
}
fn opaque_start(
    items: &[Item],
    offset: (f32, f32),
    scale: f32,
    damage: Damage,
    width: u32,
    height: u32,
    shifts: &[Shift],
) -> Option<usize> {
    items.iter().enumerate().rposition(|(index, item)| {
        let Some((shift, clip)) = placement(index, item.clip, rect(&item.primitive), shifts) else {
            return false;
        };
        let moved = (offset.0 + shift.0, offset.1 + shift.1);
        item.raster.is_none()
            && matches!(&item.primitive,Primitive::Rounded{fill,..}if fill[3]==255)
            && fill_covers(&item.primitive, moved, scale, damage)
            && clip.is_none_or(|r| {
                intersection(
                    damage,
                    r.translated(offset.0, offset.1)
                        .pixels(scale, width, height),
                ) == damage
            })
    })
}
/// B0610: the largest rect of `damage` that an opaque fill in `items` (no raster, not culled)
/// stores whatever lies there: the larger of the two bands `fill_covers` admits (`fill_interior`
/// of the fill inset as `fill_covers` insets it), cut to that fill's paint clip and kept only if
/// `fill_covers` holds for it (a guard against f32 error), and that fill's index. Empty if none.
fn dead_rect(
    items: &[Item],
    offset: (f32, f32),
    scale: f32,
    damage: Damage,
    (width, height): (u32, u32),
    shifts: &[Shift],
) -> (Damage, usize) {
    let area = |d: &Damage| u64::from(d.w) * u64::from(d.h);
    let covered = |(index, item): (usize, &Item)| {
        let Primitive::Rounded {
            rect: r,
            radius,
            fill,
            border,
            ..
        } = &item.primitive
        else {
            return None;
        };
        if item.raster.is_some() || fill[3] < 255 {
            return None;
        }
        let (shift, own) = placement(index, item.clip, *r, shifts)?;
        let moved = (offset.0 + shift.0, offset.1 + shift.1);
        let clip = own.map_or(damage, |c| {
            let c = c.translated(offset.0, offset.1);
            intersection(damage, c.pixels(scale, width, height))
        });
        let i = border.as_ref().map_or(0., |(_, w)| *w * 0.5) + 2. / scale;
        let inner = Rect::new(r.x + i, r.y + i, r.w - 2. * i, r.h - 2. * i);
        let k = radius.max(0.).min(r.w.min(r.h) * 0.5) - i;
        let t =
            Transform::from_scale(scale, scale).post_translate(moved.0 * scale, moved.1 * scale);
        let d = fill_interior(inner, k, t, clip, (0, 0));
        (area(&d) > 0 && fill_covers(&item.primitive, moved, scale, d)).then_some((d, index))
    };
    let dead = items.iter().enumerate().filter_map(covered);
    let none = (Damage::full(0, 0), 0);
    dead.max_by_key(|(d, _)| area(d)).unwrap_or(none)
}
/// Paint into a borrowed SHM sub-strip: damage height limits raster traversal too.
/// Temporary pixels are repair-sized, including the curve guard, never canvas-sized
/// merely to clip output. The owner releases them after a quiet interval.
#[derive(Default)]
struct RepairScratch {
    pixels: Option<Pixmap>,
    mask: Option<Mask>,
    budget: Option<bead_core::cache::Budget>,
    charge: Option<bead_core::cache::Charge>,
    used: Option<std::time::Instant>,
    timer: bool,
    /// Lowers `CAP` for tests; zero keeps `CAP`.
    limit: usize,
    /// B0548: a test reference pads every side as before, and the pixels obtained.
    #[cfg(test)]
    old_guard: bool,
    #[cfg(test)]
    obtained: u64,
    /// B0559: the `paint_items` calls that made a strip mask.
    #[cfg(test)]
    strip_masks: u32,
    /// B0584: a slide call's polyline rasters by item and bounds, drawn once for its pieces.
    polylines: Option<Vec<(usize, Damage, Pixmap, bead_core::cache::Charge)>>,
}
impl RepairScratch {
    const CAP: usize = 16 * bead_core::cache::MIB;
    const IDLE: std::time::Duration = std::time::Duration::from_millis(500);
    fn charge_mask(&mut self, bytes: usize) -> Result<bead_core::cache::Charge> {
        Ok(self
            .budget
            .get_or_insert_with(|| bead_core::cache::Budget::new("cpu-repair-scratch", Self::CAP))
            .reserve(bytes)?)
    }
    fn obtain(&mut self, w: u32, h: u32) -> Result<(&mut Pixmap, &mut Mask)> {
        let size = tiny_skia::IntSize::from_wh(w, h).ok_or("empty repair scratch")?;
        let len = (w as usize)
            .checked_mul(h as usize)
            .ok_or("repair scratch overflow")?;
        let rgba = len.checked_mul(4).ok_or("repair scratch overflow")?;
        let mut pixels = self.pixels.take().map_or_else(Vec::new, Pixmap::take);
        let mut mask = self.mask.take().map_or_else(Vec::new, Mask::take);
        let total = rgba
            .max(pixels.capacity())
            .checked_add(len.max(mask.capacity()))
            .ok_or("repair scratch overflow")?;
        let cap = if self.limit == 0 {
            Self::CAP
        } else {
            self.limit
        };
        if total > cap {
            // B0318: every caller paints directly into the strip instead.
            bead_core::cache::report_degrade("cpu-repair-scratch", total, cap, "direct");
            return Err(format!(
                "repair scratch exceeds budget: owner=cpu-repair-scratch need={total} cap={cap}"
            )
            .into());
        }
        if self.charge.as_ref().is_none_or(|c| c.bytes() != total) {
            self.charge = None;
            self.charge = Some(
                self.budget
                    .get_or_insert_with(|| {
                        bead_core::cache::Budget::new("cpu-repair-scratch", Self::CAP)
                    })
                    .reserve(total)?,
            );
        }
        if pixels.capacity() < rgba {
            pixels.reserve_exact(rgba - pixels.len());
        }
        pixels.resize(rgba, 0);
        if mask.capacity() < len {
            mask.reserve_exact(len - mask.len());
        }
        mask.resize(len, 0);
        mask.fill(0);
        self.pixels = Pixmap::from_vec(pixels, size);
        self.mask = Mask::from_vec(mask, size);
        self.used = Some(std::time::Instant::now());
        #[cfg(test)]
        {
            self.obtained += u64::from(w) * u64::from(h);
        }
        Ok((
            self.pixels.as_mut().ok_or("repair scratch pixels")?,
            self.mask.as_mut().ok_or("repair scratch mask")?,
        ))
    }
    fn release(&mut self) {
        self.pixels = None;
        self.mask = None;
        self.charge = None;
        self.budget = None;
        self.used = None;
        self.timer = false;
    }
    fn trim_idle(&mut self, now: std::time::Instant) -> Option<std::time::Duration> {
        let remaining = Self::IDLE.saturating_sub(now.saturating_duration_since(self.used?));
        if remaining.is_zero() {
            self.release();
            None
        } else {
            Some(remaining)
        }
    }
}

/// B0117: the artwork of a small reveal without rasterising its whole length across the growth axis. Both ends
/// (corners, joins) are drawn, the middle stays uniform along that length and is one drawn line stretched
/// across. None when the artwork is too short for that or its middle is not uniform (the caller draws the
/// whole crop).
fn sliced_art(
    art: &crate::RevealArt,
    edge: bead_core::Edge,
    progress: f32,
    crop: Rect,
    scale: f32,
) -> Option<Pixmap> {
    const END: f32 = 96.;
    const MID: f32 = 16.;
    // Vertical growth leaves the width as the long side; horizontal growth the height.
    let across = edge.inward().1 != 0.;
    let (w, h) = (
        (crop.w * scale).ceil() as u32,
        (crop.h * scale).ceil() as u32,
    );
    let (end, mid) = (
        (END * scale).round() as u32,
        ((MID * scale).round() as u32).max(2),
    );
    let long = if across { w } else { h };
    if long < 2 * end + mid + 8 || w == 0 || h == 0 {
        return None;
    }
    let revealed = Scene::revealed(art.body, edge, progress);
    let slice = |at: u32, size: u32| {
        let rect = if across {
            Rect::new(
                crop.x + at as f32 / scale,
                crop.y,
                size as f32 / scale,
                crop.h,
            )
        } else {
            Rect::new(
                crop.x,
                crop.y + at as f32 / scale,
                crop.w,
                size as f32 / scale,
            )
        };
        let (_, bytes) = (art.draw)(revealed, Some(rect));
        let (sw, sh) = if across { (size, h) } else { (w, size) };
        crate::svg_pixmap(&bytes, sw, sh).ok()
    };
    let (first, last, middle) = (slice(0, end)?, slice(long - end, end)?, slice(end, mid)?);
    let pixel = |p: &Pixmap, x: u32, y: u32| {
        let i = (y * p.width() + x) as usize * 4;
        [
            p.data()[i],
            p.data()[i + 1],
            p.data()[i + 2],
            p.data()[i + 3],
        ]
    };
    let close = |a: [u8; 4], b: [u8; 4]| {
        a.iter()
            .zip(b)
            .all(|(a, b)| (i32::from(*a) - i32::from(b)).abs() <= 4)
    };
    let uniform = if across {
        (0..h).all(|y| close(pixel(&middle, 0, y), pixel(&middle, mid - 1, y)))
    } else {
        (0..w).all(|x| close(pixel(&middle, x, 0), pixel(&middle, x, mid - 1)))
    };
    if !uniform {
        bead_core::vprintln!("REVEAL_SLICE middle not uniform width={w} height={h}");
        return None;
    }
    let mut out = Pixmap::new(w, h)?;
    let stride = w as usize * 4;
    if across {
        let e = end as usize * 4;
        for y in 0..h as usize {
            let row = &mut out.data_mut()[y * stride..(y + 1) * stride];
            row[..e].copy_from_slice(&first.data()[y * e..(y + 1) * e]);
            row[stride - e..].copy_from_slice(&last.data()[y * e..(y + 1) * e]);
            let fill = pixel(&middle, mid / 2, y as u32);
            for chunk in row[e..stride - e].as_chunks_mut::<4>().0 {
                *chunk = fill;
            }
        }
    } else {
        let data = out.data_mut();
        data[..end as usize * stride].copy_from_slice(first.data());
        data[(h - end) as usize * stride..].copy_from_slice(last.data());
        let line = &middle.data()[(mid / 2) as usize * stride..(mid / 2 + 1) as usize * stride];
        for y in end as usize..(h - end) as usize {
            data[y * stride..(y + 1) * stride].copy_from_slice(line);
        }
    }
    Some(out)
}
/// B0576: an unstretched raster's rows as runs `(end, kind)`: 0 clear (skipped), 1 opaque (copied),
/// 2 mixed (`blend_row` scans it), so a raster blended unchanged frame after frame (the slide
/// layer) scans a row once, across the columns its first blend names (mixed outside them). A run
/// under `RUN_MIN` px is mixed: at most `2 * width / RUN_MIN + 3` runs (1/8 of the row's bytes).
/// B0584: a row is split exactly first (3: partial, blended without a scan) if that stays in bound.
#[derive(Default)]
struct RowRuns(Vec<Vec<(u32, u8)>>);
const RUN_MIN: usize = 32;
impl RowRuns {
    /// Row `y` (its texels `line`), built over `lo..hi` if it is not yet.
    fn row(&mut self, y: usize, line: &[[u8; 4]], (lo, hi): (usize, usize)) -> &[(u32, u8)] {
        self.0.resize_with(self.0.len().max(y + 1), Vec::new);
        let runs = &mut self.0[y];
        if runs.is_empty() {
            #[cfg(test)]
            ROW_SCANS.set(ROW_SCANS.get() + 1);
            for min in [1, RUN_MIN] {
                #[cfg(test)]
                let min = min.max(RUN_MIN * usize::from(B0584_OFF.get() & 8 != 0));
                runs.clear();
                let mut push = |end: usize, kind: u8| match runs.last_mut() {
                    Some((last, k)) if *k == kind && kind >= 2 => *last = end as u32,
                    _ => runs.push((end as u32, kind)),
                };
                let mut i = lo;
                push(i, 2);
                while i < hi {
                    let run = |alpha| alpha_run(&line[i..hi], alpha);
                    let (n, kind) = match (run(255), run(0)) {
                        (n, _) if n >= min => (n, 1),
                        (_, n) if n >= min => (n, 0),
                        (0, 0) if min == 1 => (1, 3),
                        (opaque, clear) => (opaque.max(clear).max(1), 2),
                    };
                    i += n;
                    push(i, kind);
                }
                push(line.len(), 2);
                if runs.len() <= 2 * line.len() / RUN_MIN + 3 {
                    break;
                }
            }
            runs.shrink_to_fit();
        }
        runs
    }
}
/// Premultiplied source-over of a raster into a damage strip (identical results to tiny-skia's
/// pipeline). B0202: rows are walked as runs; opaque runs are copied with `memcpy`, transparent
/// runs skipped, and only partially covered pixels are blended, in exact integer arithmetic.
#[allow(clippy::too_many_arguments)] // B0428: the drawn size a stretched raster fills.
fn blend_over(
    strip: &mut [u8],
    width: u32,
    strip_y: u32,
    clip: Damage,
    raster: &Raster,
    (dx, dy): (i64, i64),
    opacity: f32,
    (drawn_w, drawn_h): (u32, u32),
    mut runs: Option<(&mut RowRuns, (usize, usize))>,
) {
    let (source_width, source_height) = (raster.pixels.width(), raster.pixels.height());
    let source = raster.pixels.data();
    let (texels, w) = (source.as_chunks::<4>().0, source_width as usize);
    let alpha = (opacity.clamp(0., 1.) * 255.).round() as u32;
    // Premultiplied, so every channel scales with the alpha.
    let dim = |c: &u8| ((u32::from(*c) * alpha + 127) / 255) as u8;
    let mut scaled = Vec::new();
    // B0428: a stretched raster gathers each drawn row through its index maps.
    let columns = raster.stretch.map(|cut| {
        (clip.x..clip.x + clip.w)
            .map(|x| stretch_index((i64::from(x) - dx) as u32, drawn_w, source_width, cut) as usize)
            .collect::<Vec<_>>()
    });
    let mut gathered = Vec::new();
    let (n, at) = (clip.w as usize, (i64::from(clip.x) - dx) as usize);
    for row in clip.y..clip.y + clip.h {
        let y = (i64::from(row) - dy) as usize;
        let to = ((row - strip_y) as usize * width as usize + clip.x as usize) * 4;
        let source = if let (Some(columns), Some(cut)) = (&columns, raster.stretch) {
            let y = stretch_index(y as u32, drawn_h, source_height, cut) as usize;
            let line = &texels[y * w..];
            gathered.clear();
            gathered.extend(columns.iter().flat_map(|&x| line[x]));
            &gathered[..]
        } else {
            let from = (y * w + at) * 4;
            &source[from..from + n * 4]
        };
        // B0576: a tabled row's runs from texel `sx`; else one mixed run, all scanned.
        let (sx, row_runs) = match (&mut runs, &columns) {
            (Some((runs, span)), None) => (at, runs.row(y, &texels[y * w..][..w], *span)),
            _ => (0, &[(u32::MAX, 2)][..]),
        };
        let first = row_runs.partition_point(|r| r.0 as usize <= sx);
        let mut start = first.checked_sub(1).map_or(0, |i| row_runs[i].0 as usize);
        for &(end, kind) in &row_runs[first..] {
            let (a, b) = (start.max(sx) - sx, (end as usize).min(sx + n) - sx);
            let (s, t) = (&source[a * 4..b * 4], &mut strip[to + a * 4..to + b * 4]);
            match (kind, alpha) {
                (0, _) => {}
                (1, 255) => t.copy_from_slice(s),
                (3, 255) => blend_px(s.as_chunks::<4>().0, t.as_chunks_mut::<4>().0),
                (_, 255) => blend_row(s, t),
                _ => {
                    scaled.clear();
                    scaled.extend(s.iter().map(dim));
                    blend_row(&scaled, t);
                }
            }
            start = end as usize;
            if start >= sx + n {
                break;
            }
        }
    }
}
/// Length of the leading run of pixels whose alpha is `alpha`, checked eight pixels at a time.
fn alpha_run(pixels: &[[u8; 4]], alpha: u8) -> usize {
    let mut n = 0;
    for chunk in pixels.as_chunks::<8>().0 {
        if !chunk.iter().fold(true, |all, p| all & (p[3] == alpha)) {
            break;
        }
        n += 8;
    }
    n + pixels[n..].iter().take_while(|p| p[3] == alpha).count()
}
fn blend_row(source: &[u8], target: &mut [u8]) {
    let (source, target) = (source.as_chunks::<4>().0, target.as_chunks_mut::<4>().0);
    let mut i = 0;
    while i < source.len() {
        let opaque = alpha_run(&source[i..], 255);
        if opaque > 0 {
            target[i..i + opaque].copy_from_slice(&source[i..i + opaque]);
            i += opaque;
            continue;
        }
        let clear = alpha_run(&source[i..], 0);
        if clear > 0 {
            i += clear;
            continue;
        }
        let partial = source[i..]
            .iter()
            .take_while(|p| p[3] != 0 && p[3] != 255)
            .count();
        blend_px(&source[i..i + partial], &mut target[i..i + partial]);
        i += partial;
    }
}
/// tiny-skia's float `s + d * (1 - a/255)` rounded: d * (255 - a) / 255 is never exactly k + 1/2,
/// so the rounded rational below matches the float result bit for bit.
fn blend_px(source: &[[u8; 4]], target: &mut [[u8; 4]]) {
    for (s, d) in source.iter().zip(target) {
        let inverse = 255 - u32::from(s[3]);
        for c in 0..4 {
            let blended = u32::from(s[c]) + (2 * u32::from(d[c]) * inverse + 255) / 510;
            d[c] = blended.min(255) as u8;
        }
    }
}
pub fn paint(
    frame: &Frame,
    offset: (f32, f32),
    target: ShmTarget<'_>,
    damage: Damage,
) -> Result<()> {
    paint_with_scratch(frame, offset, target, damage, &mut RepairScratch::default())
}
fn paint_with_scratch(
    frame: &Frame,
    offset: (f32, f32),
    target: ShmTarget<'_>,
    damage: Damage,
    repair_scratch: &mut RepairScratch,
) -> Result<()> {
    paint_items(&frame.items, offset, target, damage, repair_scratch, &[])
}
/// A polyline's fill (closed paths only) then its round-joined stroke, onto `target`.
fn draw_polyline(
    target: &mut PixmapMut<'_>,
    (path, closed, fill, stroke_width, color): (
        &tiny_skia::Path,
        bool,
        Option<[u8; 4]>,
        f32,
        [u8; 4],
    ),
    round_caps: bool,
    transform: Transform,
    mask: Option<&Mask>,
) {
    if let Some(fill) = fill.filter(|_| closed) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(fill[0], fill[1], fill[2], fill[3]);
        target.fill_path(path, &paint, FillRule::Winding, transform, mask);
    }
    if stroke_width > 0. && color[3] != 0 {
        let mut paint = Paint::default();
        paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
        let stroke = Stroke {
            width: stroke_width,
            line_cap: if round_caps {
                tiny_skia::LineCap::Round
            } else {
                tiny_skia::LineCap::Butt
            },
            line_join: tiny_skia::LineJoin::Round,
            ..Stroke::default()
        };
        target.stroke_path(path, &paint, &stroke, transform, mask);
    }
}
/// B0419: items in a scroll plane's range paint moved by `shifts`, cut by the plane clip (U2a's
/// `placement`); their rasters are reused as baked.
fn paint_items(
    items: &[Item],
    offset: (f32, f32),
    target: ShmTarget<'_>,
    damage: Damage,
    repair_scratch: &mut RepairScratch,
    shifts: &[Shift],
) -> Result<()> {
    paint_items_on(items, offset, target, damage, repair_scratch, shifts, false)
}
/// B0569: `zeroed`: the damage is all zero already (a new layer), so it is not cleared again.
fn paint_items_on(
    items: &[Item],
    offset: (f32, f32),
    target: ShmTarget<'_>,
    damage: Damage,
    repair_scratch: &mut RepairScratch,
    shifts: &[Shift],
    zeroed: bool,
) -> Result<()> {
    if items.iter().any(|item| item.image.is_some()) {
        return Err("CPU paint requires worker-materialized dense images".into());
    }
    let ShmTarget {
        bytes,
        width,
        height,
        scale,
        format,
    } = target;
    let damage = intersection(damage, Damage::full(width, height));
    if damage.w == 0 || damage.h == 0 {
        return Ok(());
    }
    let damage_mask_bytes = (width as usize)
        .checked_mul(damage.h as usize)
        .ok_or("repair mask overflow")?;
    if damage_mask_bytes > RepairScratch::CAP {
        return Err("repair mask exceeds budget".into());
    }
    let start = opaque_start(items, offset, scale, damage, width, height, shifts);
    // B0610: an opaque fill later in this call stores `dead` whatever lies there, so it is neither
    // cleared nor copied into: what paints there first is overwritten (each paint is per px, and
    // B0584's row copy compares rows beside it), and that fill sets `painted`, so no first-paint
    // copy follows it.
    let (dead, dead_fill) = match start {
        None => dead_rect(items, offset, scale, damage, (width, height), shifts),
        Some(_) => (Damage::full(0, 0), 0),
    };
    #[cfg(test)]
    let dead = if B0610_OFF.get() & 1 == 0 {
        dead
    } else {
        Damage::full(0, 0)
    };
    // The px of a row from `x0` to `x1` inside `dead`, counted from `x0`.
    let hole = |row: u32, x0: u32, x1: u32| {
        if !(dead.y..dead.y + dead.h).contains(&row) {
            return 0..0;
        }
        let at = |x: u32| (x.clamp(x0, x1) - x0) as usize;
        at(dead.x)..at(dead.x + dead.w)
    };
    if !zeroed && start.is_none() {
        let clear_profile = bead_core::profile::Span::new("paint_clear");
        for y in damage.y..damage.y + damage.h {
            let i = (y * width + damage.x) as usize * 4;
            let skip = hole(y, damage.x, damage.x + damage.w);
            bytes[i..i + skip.start * 4].fill(0);
            bytes[i + skip.end * 4..i + damage.w as usize * 4].fill(0);
        }
        #[cfg(test)]
        DEAD_PX.set(DEAD_PX.get() + (dead.w * dead.h) as usize);
        drop(clear_profile);
    }
    let begin = damage.y as usize * width as usize * 4;
    let end = (damage.y + damage.h) as usize * width as usize * 4;
    let mut mask = None;
    let mut mask_clip = None;
    let mut painted = false;
    for (index, item) in items.iter().enumerate().skip(start.unwrap_or(0)) {
        let _item_profile = bead_core::profile::Span::new(match item.primitive {
            Primitive::Arc { .. } => "paint_arc",
            Primitive::Polyline { .. } => "paint_polyline",
            Primitive::Rounded { .. } => "paint_rounded",
            Primitive::Text { .. } => "paint_text",
            Primitive::Image { .. } => "paint_image",
            Primitive::Shadow { .. } => "paint_shadow",
            Primitive::Graph { .. } => "paint_graph",
        });
        let Some((shift, own_clip)) = placement(index, item.clip, rect(&item.primitive), shifts)
        else {
            continue;
        };
        // The clip is placed in the scene; everything else below paints at the moved offset.
        let own_clip = own_clip.map(|r| r.translated(offset.0, offset.1));
        let offset = (offset.0 + shift.0, offset.1 + shift.1);
        if item.raster.is_none()
            && matches!(&item.primitive,Primitive::Rounded{fill,border,..} if fill[3]==0 && border.as_ref().is_none_or(|(color,_)|color[3]==0))
        {
            continue;
        }
        if matches!(&item.primitive, Primitive::Arc { color, .. } if color[3] == 0) {
            continue;
        }
        if matches!(&item.primitive, Primitive::Polyline { color, fill, .. } if color[3] == 0 && fill.is_none_or(|c| c[3] == 0))
        {
            continue;
        }

        let mut clip = own_clip.map_or(damage, |r| {
            intersection(damage, r.pixels(scale, width, height))
        });
        if clip.w == 0 || clip.h == 0 {
            continue;
        }
        if let Primitive::Rounded { rect, border, .. } = &item.primitive {
            let outset = border.as_ref().map_or(0., |(_, w)| *w * 0.5) + 2. / scale;
            let bounds = Rect::new(
                rect.x - outset,
                rect.y - outset,
                rect.w + 2. * outset,
                rect.h + 2. * outset,
            )
            .translated(offset.0, offset.1)
            .pixels(scale, width, height);
            let overlap = intersection(clip, bounds);
            if overlap.w == 0 || overlap.h == 0 {
                continue;
            }
            clip = overlap;
        }
        // B0559: a polyline too paints only inside its rect (its points are inset by half its
        // stroke) and antialiasing, so one off this clip is skipped (the mask is zero there).
        if let Primitive::Arc {
            rect, stroke_width, ..
        }
        | Primitive::Polyline {
            rect, stroke_width, ..
        } = &item.primitive
        {
            let outset = stroke_width * 0.5 + 2. / scale;
            let bounds = Rect::new(
                rect.x - outset,
                rect.y - outset,
                rect.w + 2. * outset,
                rect.h + 2. * outset,
            )
            .translated(offset.0, offset.1)
            .pixels(scale, width, height);
            let overlap = intersection(clip, bounds);
            if overlap.w == 0 || overlap.h == 0 {
                continue;
            }
            clip = overlap;
        }
        if let Some(raster) = &item.raster {
            let r = rect(&item.primitive);
            let x = ((r.x + offset.0) * scale).round() as i64 + i64::from(raster.origin.0);
            let y = ((r.y + offset.1) * scale).round() as i64 + i64::from(raster.origin.1);
            let (w, h) = raster.extent(r, scale);
            let left = i64::from(clip.x).max(x);
            let top = i64::from(clip.y).max(y);
            let right = i64::from(clip.x + clip.w).min(x + i64::from(w));
            let bottom = i64::from(clip.y + clip.h).min(y + i64::from(h));
            if right <= left || bottom <= top {
                continue;
            }
            // Raster texels outside their ink bounds are transparent. Exclude
            // them before mask setup, including rasters outside this repair.
            clip = Damage {
                x: left as u32,
                y: top as u32,
                w: (right - left) as u32,
                h: (bottom - top) as u32,
            };
        }
        // Interior coverage excludes every antialiased corner and stroke.
        // Only fully opaque interior pixels can bypass the masked blend pipeline.
        if item.raster.is_none()
            && let Primitive::Rounded { fill, .. } = &item.primitive
            && fill[3] == 255
            && fill_covers(&item.primitive, offset, scale, clip)
        {
            let mut strip = PixmapMut::from_bytes(&mut bytes[begin..end], width, damage.h)
                .ok_or("invalid SHM strip")?;
            for row in clip.y..clip.y + clip.h {
                let start = ((row - damage.y) * width + clip.x) as usize * 4;
                for pixel in strip.data_mut()[start..start + clip.w as usize * 4]
                    .as_chunks_mut::<4>()
                    .0
                {
                    pixel.copy_from_slice(fill);
                }
            }
            painted = true;
            continue;
        }
        let copy = item
            .raster
            .as_ref()
            .filter(|_| !painted && item.primitive.opacity() >= 1.);
        #[cfg(test)]
        let copy = copy.filter(|r| r.stretch.is_none() || B0584_OFF.get() & 32 == 0);
        if let Some(raster) = copy {
            // Damage was cleared above. Source-over onto zero is an exact copy,
            // including partial alpha; avoid blending a full shadow-sized image.
            // B0598: a stretched raster copies the texels `blend_over` gathers. B0610: none
            // into `dead`, which was not cleared either.
            let mut strip = PixmapMut::from_bytes(&mut bytes[begin..end], width, damage.h)
                .ok_or("invalid SHM strip")?;
            let r = rect(&item.primitive);
            let (w, h) = raster.extent(r, scale);
            let dx = ((r.x + offset.0) * scale).round() as i32 + raster.origin.0 as i32;
            let dy = ((r.y + offset.1) * scale).round() as i32 + raster.origin.1 as i32;
            let x = clip.x.max(dx.max(0) as u32);
            let y = clip.y.max(dy.max(0) as u32);
            let right = (clip.x + clip.w).min((i64::from(dx) + i64::from(w)).max(0) as u32);
            let bottom = (clip.y + clip.h).min((i64::from(dy) + i64::from(h)).max(0) as u32);
            if right > x && bottom > y {
                let (sw, sx) = (raster.pixels.width(), (i64::from(x) - i64::from(dx)) as u32);
                let texels = raster.pixels.data().as_chunks::<4>().0;
                let at = |i, n, s, cut| stretch_index(i, n, s, cut) as usize;
                let columns = raster.stretch.map(|cut| {
                    let span = sx..sx + right - x;
                    span.map(|i| at(i, w, sw, cut)).collect::<Vec<_>>()
                });
                for row in y..bottom {
                    let sy = (i64::from(row) - i64::from(dy)) as u32;
                    let dst = ((row - damage.y) * width + x) as usize * 4;
                    let target = &mut strip.data_mut()[dst..dst + (right - x) as usize * 4];
                    let target = target.as_chunks_mut::<4>().0;
                    let line = raster
                        .stretch
                        .map(|cut| &texels[at(sy, h, raster.pixels.height(), cut) * sw as usize..]);
                    let skip = hole(row, x, right);
                    #[cfg(test)]
                    DEAD_PX.set(DEAD_PX.get() + skip.len());
                    for span in [0..skip.start, skip.end..target.len()] {
                        let src = sy as usize * sw as usize + sx as usize + span.start;
                        let target = &mut target[span.clone()];
                        if let (Some(columns), Some(line)) = (&columns, line) {
                            let columns = &columns[span];
                            target
                                .iter_mut()
                                .zip(columns)
                                .for_each(|(t, &i)| *t = line[i]);
                        } else {
                            target.copy_from_slice(&texels[src..][..target.len()]);
                        }
                    }
                }
                painted = true;
            }
            continue;
        }
        // Rasters are blended into their clip rectangle directly; only drawn primitives use the mask.
        // B0559: and of those only arcs and a fill painted on the whole canvas (a fill's repair has
        // its own scratch mask, a graph its clip, B0584: a polyline blends its raster over its
        // clip): the mask is made for the first one.
        let mask_needed = match item.primitive {
            _ if item.raster.is_some() => false,
            Primitive::Rounded { .. } => damage == Damage::full(width, height),
            Primitive::Graph { .. } | Primitive::Polyline { .. } => false,
            _ => true,
        };
        if mask_needed && mask_clip != Some(clip) {
            let mask = match &mut mask {
                Some(mask) => mask,
                none => none.insert(Mask::new(width, damage.h).ok_or("damage mask")?),
            };
            if let Some(previous) = mask_clip {
                for y in previous.y..previous.y + previous.h {
                    let i = ((y - damage.y) * width + previous.x) as usize;
                    mask.data_mut()[i..i + previous.w as usize].fill(0);
                }
            }
            for y in clip.y..clip.y + clip.h {
                let i = ((y - damage.y) * width + clip.x) as usize;
                mask.data_mut()[i..i + clip.w as usize].fill(255);
            }
            mask_clip = Some(clip);
        }
        let r = rect(&item.primitive);
        if let Some(raster) = &item.raster {
            painted = true;
            // `clip` is already inside the raster and the damage: a plain source-over of that rectangle.
            blend_over(
                &mut bytes[begin..end],
                width,
                damage.y,
                clip,
                raster,
                (
                    ((r.x + offset.0) * scale).round() as i64 + i64::from(raster.origin.0),
                    ((r.y + offset.1) * scale).round() as i64 + i64::from(raster.origin.1),
                ),
                item.primitive.opacity(),
                raster.extent(r, scale),
                None,
            );
        } else if let Primitive::Arc {
            start_angle,
            sweep_angle,
            stroke_width,
            color,
            round_caps,
            ..
        } = &item.primitive
            && let Some(points) = crate::arc_points(r, *stroke_width, *start_angle, *sweep_angle)
        {
            let mut path = PathBuilder::new();
            path.move_to(points[0].0, points[0].1);
            for &(x, y) in &points[1..] {
                path.line_to(x, y);
            }
            if sweep_angle.abs() == 360. {
                path.close();
            }
            if let Some(path) = path.finish() {
                let mut paint = Paint::default();
                paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
                let stroke = Stroke {
                    width: *stroke_width,
                    line_cap: if *round_caps {
                        tiny_skia::LineCap::Round
                    } else {
                        tiny_skia::LineCap::Butt
                    },
                    ..Stroke::default()
                };
                // Arc tessellation and antialiasing can depend on target origin
                // and dimensions. Rasterize into a deterministic, padded scratch
                // bound for every paint, then composite only the clipped damage.
                // The scratch is transient and rebuilt for each progress value.
                let paint_bounds = r
                    .translated(offset.0, offset.1)
                    .pixels(scale, width, height);
                let padding = 2;
                let x = paint_bounds.x.saturating_sub(padding);
                let y = paint_bounds.y.saturating_sub(padding);
                let right = (paint_bounds.x + paint_bounds.w)
                    .saturating_add(padding)
                    .min(width);
                let bottom = (paint_bounds.y + paint_bounds.h)
                    .saturating_add(padding)
                    .min(height);
                let (w, h) = (right - x, bottom - y);
                let mut strip = PixmapMut::from_bytes(&mut bytes[begin..end], width, damage.h)
                    .ok_or("invalid arc SHM strip")?;
                if let Ok((scratch, _)) = repair_scratch.obtain(w, h) {
                    scratch.data_mut().fill(0);
                    let transform = Transform::from_scale(scale, scale)
                        .post_translate(offset.0 * scale - x as f32, offset.1 * scale - y as f32);
                    scratch.stroke_path(&path, &paint, &stroke, transform, None);
                    strip.draw_pixmap(
                        x as i32,
                        y as i32 - damage.y as i32,
                        scratch.as_ref(),
                        &PixmapPaint::default(),
                        Transform::identity(),
                        mask.as_ref(),
                    );
                } else {
                    // B0318: over the scratch cap, stroke straight into the masked strip.
                    let transform = Transform::from_scale(scale, scale)
                        .post_translate(offset.0 * scale, offset.1 * scale - damage.y as f32);
                    strip.stroke_path(&path, &paint, &stroke, transform, mask.as_ref());
                }
                painted = true;
            }
        } else if let Primitive::Graph {
            geometry,
            camera,
            style,
            hover,
            selected,
            focus,
            ..
        } = &item.primitive
        {
            // Painted straight into the strip: no scratch, no retained raster.
            crate::graph::paint(
                crate::graph::Strip {
                    bytes: &mut bytes[begin..end],
                    width,
                    strip_y: damage.y,
                    clip,
                    scale,
                    offset,
                },
                r,
                geometry,
                *camera,
                style,
                *hover,
                *selected,
                *focus,
            );
            painted = true;
        } else if let Primitive::Polyline {
            points,
            closed,
            stroke_width,
            color,
            round_caps,
            fill,
            ..
        } = &item.primitive
            && let Some(points) = crate::polyline_points(r, *stroke_width, points)
        {
            let mut path = PathBuilder::new();
            path.move_to(points[0].0, points[0].1);
            for &(x, y) in &points[1..] {
                path.line_to(x, y);
            }
            if *closed {
                path.close();
            }
            if let Some(path) = path.finish() {
                // As with arcs, paint the complete vector into a deterministic
                // scratch bound before clipping a partial repair strip.
                let bounds = r
                    .translated(offset.0, offset.1)
                    .pixels(scale, width, height);
                let x = bounds.x.saturating_sub(2);
                let y = bounds.y.saturating_sub(2);
                let right = (bounds.x + bounds.w).saturating_add(2).min(width);
                let bottom = (bounds.y + bounds.h).saturating_add(2).min(height);
                let mut strip = PixmapMut::from_bytes(&mut bytes[begin..end], width, damage.h)
                    .ok_or("invalid polyline SHM strip")?;
                let vector = (
                    &path,
                    *closed,
                    fill.filter(|c| c[3] != 0),
                    *stroke_width,
                    *color,
                );
                let at = Damage {
                    x,
                    y,
                    w: right - x,
                    h: bottom - y,
                };
                let transform = Transform::from_scale(scale, scale)
                    .post_translate(offset.0 * scale - x as f32, offset.1 * scale - y as f32);
                let draw = |p: &mut Pixmap| {
                    draw_polyline(&mut p.as_mut(), vector, *round_caps, transform, None);
                };
                // The clip in the strip, for paints that go through tiny-skia's mask.
                let clip_mask = || {
                    let mut over = Mask::new(width, damage.h)?;
                    for row in clip.y..clip.y + clip.h {
                        let i = ((row - damage.y) * width + clip.x) as usize;
                        over.data_mut()[i..i + clip.w as usize].fill(255);
                    }
                    Some(over)
                };
                // B0584: a slide call draws each polyline once for all its pieces (its offset and
                // scale fixed), and it blends over its clip as tiny-skia did through the mask.
                let key = (index, at);
                let hit = match &repair_scratch.polylines {
                    Some(cache) => cache.iter().position(|e| (e.0, e.1) == key).ok_or(true),
                    None => Err(false),
                };
                let hit = match hit {
                    Err(true) => {
                        let len = at.w as usize * at.h as usize * 4;
                        let charge = repair_scratch.charge_mask(len);
                        let pixmap = Pixmap::new(at.w, at.h);
                        match (charge, pixmap, &mut repair_scratch.polylines) {
                            (Ok(charge), Some(mut drawn), Some(cache)) => {
                                draw(&mut drawn);
                                cache.push((index, at, drawn, charge));
                                Some(cache.len() - 1)
                            }
                            _ => None,
                        }
                    }
                    hit => hit.ok(),
                };
                let drawn = match hit {
                    Some(i) => repair_scratch.polylines.as_ref().map(|c| &c[i].2),
                    None => match repair_scratch.obtain(at.w, at.h) {
                        Ok((scratch, _)) => {
                            scratch.data_mut().fill(0);
                            draw(scratch);
                            Some(&*scratch)
                        }
                        Err(_) => None,
                    },
                };
                #[cfg(test)]
                if let Some(drawn) = drawn.filter(|_| B0584_OFF.get() & 4 != 0) {
                    // The path before: the whole raster through the strip mask.
                    let (x, y) = (x as i32, y as i32 - damage.y as i32);
                    let (paint, identity) = (PixmapPaint::default(), Transform::identity());
                    let over = clip_mask().ok_or("polyline mask")?;
                    strip.draw_pixmap(x, y, drawn.as_ref(), &paint, identity, Some(&over));
                    painted = true;
                    continue;
                }
                if let Some(drawn) = drawn {
                    let cut = intersection(clip, at);
                    for row in cut.y..cut.y + cut.h {
                        let s = (((row - y) * at.w + cut.x - x) * 4) as usize;
                        let t = (((row - damage.y) * width + cut.x) * 4) as usize;
                        let n = cut.w as usize * 4;
                        blend_row(&drawn.data()[s..s + n], &mut strip.data_mut()[t..t + n]);
                    }
                } else {
                    // B0318: over the scratch cap, paint straight into the strip through the clip.
                    let transform = Transform::from_scale(scale, scale)
                        .post_translate(offset.0 * scale, offset.1 * scale - damage.y as f32);
                    let over = clip_mask().ok_or("polyline mask")?;
                    draw_polyline(&mut strip, vector, *round_caps, transform, Some(&over));
                }
                painted = true;
            }
        } else if let Primitive::Rounded {
            radius,
            fill,
            border,
            ..
        } = &item.primitive
            && let Some(path) = crate::rounded(r, *radius)
        {
            painted = true;
            let transform = Transform::from_scale(scale, scale)
                .post_translate(offset.0 * scale, offset.1 * scale);
            if damage == Damage::full(width, height) {
                let mut full =
                    PixmapMut::from_bytes(bytes, width, height).ok_or("rounded canvas")?;
                let mut color = Paint::default();
                color.set_color_rgba8(fill[0], fill[1], fill[2], fill[3]);
                let inner = fill_interior(r, *radius, transform, clip, (0, 0));
                let m = mask.as_mut().ok_or("rounded mask")?;
                fill_holed(&mut full, m, &path, &color, transform, inner, *fill);
                if let Some((rgba, line)) = border {
                    color.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
                    full.stroke_path(
                        &path,
                        &color,
                        &Stroke {
                            width: *line,
                            ..Stroke::default()
                        },
                        transform,
                        mask.as_ref(),
                    );
                }
            } else {
                // Match `crate::rounded`: the effective corner radius cannot exceed
                // either half-dimension, even when a theme uses a pill radius like 9999.
                let radius = radius.min(r.w * 0.5).min(r.h * 0.5).max(0.);
                // B0548: tiny-skia rasterises a curve the scratch's edge cuts otherwise than a
                // whole one, but cuts an axis-aligned line exactly. So the scratch takes in each
                // corner's box (its arc and the item's pad, as `bounds` above) that reaches the
                // clip, and no more; a long clip splits at the corners' rows (columns), its
                // straight part unpadded.
                let o = border.as_ref().map_or(0., |(_, w)| *w * 0.5) + 2. / scale;
                let b = Rect::new(r.x - o, r.y - o, r.w + 2. * o, r.h + 2. * o)
                    .translated(offset.0, offset.1);
                let (x0, y0) = (b.x * scale, b.y * scale);
                let (x1, y1) = ((b.x + b.w) * scale, (b.y + b.h) * scale);
                let k = (radius + 2. * o) * scale;
                let (xs, ys) = ([(x0, x0 + k), (x1 - k, x1)], [(y0, y0 + k), (y1 - k, y1)]);
                let guard = |c: Damage| {
                    let e = [c.x, c.y, c.x + c.w, c.y + c.h].map(|v| v as f32);
                    let mut s = e;
                    for ((xa, xz), (ya, yz)) in xs.into_iter().flat_map(|x| ys.map(|y| (x, y))) {
                        if xa < e[2] && xz > e[0] && ya < e[3] && yz > e[1] {
                            s = [s[0].min(xa), s[1].min(ya), s[2].max(xz), s[3].max(yz)];
                        }
                    }
                    let (x, y) = (s[0].floor().max(0.) as u32, s[1].floor().max(0.) as u32);
                    let right = (s[2].ceil() as u32).min(width);
                    (x, y, right - x, (s[3].ceil() as u32).min(height) - y)
                };
                let tall = clip.h >= clip.w;
                let (at, end, (_, lo), (hi, _)) = if tall {
                    (clip.y, clip.y + clip.h, ys[0], ys[1])
                } else {
                    (clip.x, clip.x + clip.w, xs[0], xs[1])
                };
                let cut = |v: f32| (v.max(at as f32) as u32).min(end);
                let (lo, hi) = (cut(lo.ceil()), cut(hi.floor()));
                // B0592: also where no corner box widens it (a control-centre side strip, wider
                // than its leading corner's box), so its straight part takes the crop and row copy.
                let split = lo < hi;
                #[cfg(test)]
                let (_, _, w, h) = guard(clip);
                #[cfg(test)]
                let split = split
                    && (B0584_OFF.get() & 16 == 0 || if tall { w > clip.w } else { h > clip.h });
                // A border's stroke is quads whose end tangents are only nearly axis-aligned: a
                // clipped scratch chops them at their x extrema, and the chop's f32 rounding moves
                // with the scratch's origin, so a corner-sized scratch can flip a border pixel on a
                // subpixel tie. A bordered fill keeps the guard from before B0548.
                let padded = border.is_some();
                #[cfg(test)]
                let padded = padded || repair_scratch.old_guard;
                let spans = if split && !padded {
                    [(at, lo), (lo, hi), (hi, end)]
                } else {
                    [(at, end), (end, end), (end, end)]
                };
                // Where a scratch at (x, y) puts the path.
                let place = |x: u32, y: u32| {
                    Transform::from_scale(scale, scale)
                        .post_translate(offset.0 * scale - x as f32, offset.1 * scale - y as f32)
                };
                for (from, to) in spans {
                    let mut clip = match (tall, from, to - from) {
                        (_, _, 0) => continue,
                        (true, y, h) => Damage { y, h, ..clip },
                        (false, x, w) => Damage { x, w, ..clip },
                    };
                    let (mut x, mut y, mut w, mut h) = if padded {
                        // The guard before B0548: radius × scale, the border, 4 px, every side.
                        let w = border.map_or(0, |(_, w)| (w * scale).ceil() as u32);
                        let p = ((radius * scale).ceil() as u32)
                            .saturating_add(w)
                            .saturating_add(4);
                        let (x, y) = (clip.x.saturating_sub(p), clip.y.saturating_sub(p));
                        let right = (clip.x + clip.w).saturating_add(p).min(width);
                        let bottom = (clip.y + clip.h).saturating_add(p).min(height);
                        (x, y, right - x, bottom - y)
                    } else {
                        guard(clip)
                    };
                    // B0584: a borderless opaque piece clear of the corners (only the straight
                    // sides cross it) stores its 255 band directly where it reaches one end, and
                    // tiny-skia rasterises only the edge band beside it. That scratch starts whole
                    // px along, so each path point near it must land there exactly (f32, as
                    // tiny-skia maps it), else the piece paints whole.
                    let clear = !padded && lo <= from && to <= hi;
                    let crop = clear && fill[3] == 255;
                    #[cfg(test)]
                    let crop = crop && !OLD_FILL.get() && B0584_OFF.get() & 1 == 0;
                    // B0615: a translucent one too, where its band holds one colour (below).
                    let tint = clear && fill[3] < 255;
                    #[cfg(test)]
                    let tint = tint && !B0615_OFF.get();
                    if crop || tint {
                        let i = fill_interior(r, radius, place(x, y), clip, (x, y));
                        let i = Damage {
                            x: i.x + x,
                            y: i.y + y,
                            ..i
                        };
                        let whole = if tall { i.h == clip.h } else { i.w == clip.w };
                        let (c0, c1, i0, i1) = if tall {
                            (clip.x, clip.x + clip.w, i.x, i.x + i.w)
                        } else {
                            (clip.y, clip.y + clip.h, i.y, i.y + i.h)
                        };
                        // The piece from `a` to `b` across.
                        let part = |a: u32, b: u32| match (tall, a, b - a) {
                            (true, x, w) => Damage { x, w, ..clip },
                            (false, y, h) => Damage { y, h, ..clip },
                        };
                        let rest = part(c0, i0).union(part(i1, c1));
                        let (t, u) = (place(x, y), place(rest.x, rest.y));
                        let lands = |v: f32, (s, a, b): (f32, f32, f32), (d, n): (u32, u32)| {
                            let moved = v * s + b;
                            !(-1.0..=n as f32 + 1.0).contains(&moved)
                                || f64::from(v * s + a) - f64::from(moved) == f64::from(d)
                        };
                        let exact = path.points().iter().all(|p| {
                            lands(p.x, (t.sx, t.tx, u.tx), (rest.x - x, rest.w))
                                && lands(p.y, (t.sy, t.ty, u.ty), (rest.y - y, rest.h))
                        });
                        if whole && rest != clip && exact {
                            let band = |row: u32| ((row * width + i.x) * 4) as usize;
                            let n = i.w as usize * 4;
                            // B0615: tiny-skia blends each band px (coverage 255; a 255 mask is
                            // the identity) from the paint and that px alone, so over one colour
                            // `d` it stores one colour, its own blend over a 1 × 1 `d`. Each row
                            // is checked as it is stored; at a px off `d`, the rows stored get `d`
                            // back and the piece paints as before.
                            let d = bytes[band(i.y)..].as_chunks::<4>().0[0];
                            let over = if crop {
                                *fill
                            } else {
                                let mut px = d;
                                let mut one = PixmapMut::from_bytes(&mut px, 1, 1).ok_or("px")?;
                                let mut color = Paint::default();
                                color.set_color_rgba8(fill[0], fill[1], fill[2], fill[3]);
                                let unit = tiny_skia::Rect::from_xywh(0., 0., 1., 1.);
                                let unit = unit.ok_or("unit")?;
                                one.fill_rect(unit, &color, Transform::identity(), None);
                                px
                            };
                            let mut stored = 0;
                            for row in i.y..i.y + i.h {
                                let pixels = bytes[band(row)..][..n].as_chunks_mut::<4>().0;
                                if !crop && pixels.iter().any(|p| *p != d) {
                                    break;
                                }
                                pixels.fill(over);
                                stored += 1;
                            }
                            if stored < i.h {
                                for row in i.y..i.y + stored {
                                    bytes[band(row)..][..n].as_chunks_mut::<4>().0.fill(d);
                                }
                            } else {
                                #[cfg(test)]
                                let px = if crop { &DIRECT_FILLS } else { &TINT_PX };
                                #[cfg(test)]
                                px.set(px.get() + (i.w * i.h) as usize);
                                (clip, x, y, w, h) = (rest, rest.x, rest.y, rest.w, rest.h);
                                if w == 0 || h == 0 {
                                    continue;
                                }
                            }
                        }
                    }
                    // B0584: a tall piece clear of the corners has the same coverage in every row
                    // (only the vertical sides cross it), so where its rows hold the same pixels
                    // too, its first row paints alone and is copied down.
                    let row_at = |k: u32| ((clip.y + k) * width + clip.x) as usize * 4;
                    let (first, len) = (row_at(0), clip.w as usize * 4);
                    // B0610: up to the fill that stores `dead` (not cleared), rows crossing the
                    // same part of it compare beside it, as that fill overwrites it.
                    let part = |k: u32| match index <= dead_fill {
                        true => hole(clip.y + k, clip.x, clip.x + clip.w),
                        false => 0..0,
                    };
                    let same = |k: u32| {
                        let (row, top) = (&bytes[row_at(k)..][..len], &bytes[first..][..len]);
                        let p = part(0);
                        let (a, b) = if part(k) == p {
                            (p.start * 4, p.end * 4)
                        } else {
                            (0, 0)
                        };
                        row[..a] == top[..a] && row[b..] == top[b..]
                    };
                    let rows = tall && clear && (y, h) == (clip.y, clip.h) && (1..h).all(same);
                    #[cfg(test)]
                    let rows = rows && B0584_OFF.get() & 2 == 0;
                    let rows = if rows { clip.h } else { 1 };
                    if rows > 1 {
                        (clip.h, h) = (1, 1);
                    }
                    let bottom = y + h;
                    match repair_scratch.obtain(w, h) {
                        Ok((scratch, scratch_mask)) => {
                            for row in y..bottom {
                                let source = ((row * width + x) * 4) as usize;
                                let dest = ((row - y) * w * 4) as usize;
                                scratch.data_mut()[dest..dest + w as usize * 4]
                                    .copy_from_slice(&bytes[source..source + w as usize * 4]);
                            }
                            for row in clip.y..clip.y + clip.h {
                                let start = ((row - y) * w + clip.x - x) as usize;
                                scratch_mask.data_mut()[start..start + clip.w as usize].fill(255);
                            }
                            let transform = place(x, y);
                            let mut color = Paint::default();
                            color.set_color_rgba8(fill[0], fill[1], fill[2], fill[3]);
                            let inner = fill_interior(r, radius, transform, clip, (x, y));
                            let to = &mut scratch.as_mut();
                            fill_holed(to, scratch_mask, &path, &color, transform, inner, *fill);
                            if let Some((rgba, line)) = border {
                                color.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
                                scratch.stroke_path(
                                    &path,
                                    &color,
                                    &Stroke {
                                        width: *line,
                                        ..Stroke::default()
                                    },
                                    transform,
                                    Some(&*scratch_mask),
                                );
                            }
                            for row in clip.y..clip.y + clip.h {
                                let source = (((row - y) * w + clip.x - x) * 4) as usize;
                                let dest = ((row * width + clip.x) * 4) as usize;
                                bytes[dest..dest + clip.w as usize * 4].copy_from_slice(
                                    &scratch.data()[source..source + clip.w as usize * 4],
                                );
                            }
                        }
                        Err(_) => {
                            // A curve guard can span most of the surface. Drop both the
                            // reusable RGBA scratch and strip mask, then paint directly into
                            // SHM with a charged full-canvas mask so tiny-skia sees the full
                            // curve while writes remain restricted to this clip.
                            mask = None;
                            repair_scratch.release();
                            // B0608: tiny-skia blends a translucent paint (only an opaque one
                            // becomes a Source fill) unmasked as through a 255 mask. So where
                            // few px of its padded bounds `b` lie past this clip, it paints
                            // without the mask and those px are put back.
                            let reach = b.pixels(scale, width, height).union(clip);
                            let area = |d: Damage| d.w as usize * d.h as usize;
                            let past = area(reach) - area(clip);
                            let bare = fill[3] < 255
                                && border.is_none_or(|(c, _)| c[3] < 255)
                                && past * 8 <= area(clip);
                            #[cfg(test)]
                            let bare = bare && !FULL_MASK.get();
                            #[cfg(test)]
                            BARE_FILLS.set(BARE_FILLS.get() + usize::from(bare));
                            // A row of `reach`: its spans beside the clip, or all of it.
                            let beside = |row: u32| {
                                let at = |x: u32| (row * width + x) as usize * 4;
                                let (l, r) = if (clip.y..clip.y + clip.h).contains(&row) {
                                    (clip.x, clip.x + clip.w)
                                } else {
                                    (reach.x + reach.w, reach.x + reach.w)
                                };
                                [at(reach.x)..at(l), at(r)..at(reach.x + reach.w)]
                            };
                            let held = if bare {
                                past * 4
                            } else {
                                (width as usize)
                                    .checked_mul(height as usize)
                                    .ok_or("repair mask overflow")?
                            };
                            let mask_charge = repair_scratch.charge_mask(held)?;
                            let mut kept = Vec::with_capacity(if bare { held } else { 0 });
                            let mut full_mask = None;
                            if bare {
                                for row in reach.y..reach.y + reach.h {
                                    for s in beside(row) {
                                        kept.extend_from_slice(&bytes[s]);
                                    }
                                }
                            } else {
                                let m = full_mask
                                    .insert(Mask::new(width, height).ok_or("full repair mask")?);
                                for row in clip.y..clip.y + clip.h {
                                    let start = (row * width + clip.x) as usize;
                                    m.data_mut()[start..start + clip.w as usize].fill(255);
                                }
                            }
                            {
                                let mut full = PixmapMut::from_bytes(bytes, width, height)
                                    .ok_or("full SHM repair target")?;
                                let transform = Transform::from_scale(scale, scale)
                                    .post_translate(offset.0 * scale, offset.1 * scale);
                                let mut color = Paint::default();
                                color.set_color_rgba8(fill[0], fill[1], fill[2], fill[3]);
                                full.fill_path(
                                    &path,
                                    &color,
                                    FillRule::Winding,
                                    transform,
                                    full_mask.as_ref(),
                                );
                                if let Some((rgba, line)) = border {
                                    color.set_color_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
                                    full.stroke_path(
                                        &path,
                                        &color,
                                        &Stroke {
                                            width: *line,
                                            ..Stroke::default()
                                        },
                                        transform,
                                        full_mask.as_ref(),
                                    );
                                }
                            }
                            let mut kept = kept.as_slice();
                            for row in (reach.y..reach.y + reach.h).filter(|_| bare) {
                                for s in beside(row) {
                                    let (head, rest) = kept.split_at(s.len());
                                    bytes[s].copy_from_slice(head);
                                    kept = rest;
                                }
                            }
                            drop(full_mask);
                            drop(mask_charge);
                            mask_clip = None;
                        }
                    }
                    for k in 1..rows {
                        bytes.copy_within(first..first + len, row_at(k));
                    }
                }
            }
        }
    }
    #[cfg(test)]
    {
        repair_scratch.strip_masks += u32::from(mask.is_some());
    }
    let _format_profile = bead_core::profile::Span::new("paint_format");
    if format == PixelFormat::Bgra {
        for y in damage.y..damage.y + damage.h {
            for x in damage.x..damage.x + damage.w {
                bytes[(y * width + x) as usize * 4..(y * width + x) as usize * 4 + 4].swap(0, 2);
            }
        }
    }
    Ok(())
}
/// Opaque composition can be compared without changing scene preparation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpaqueComposition {
    /// Measured direct opaque composition; alpha fades still reuse a group.
    #[default]
    Auto,
    Direct,
    Cached,
}
/// Immutable CPU fallback work, run only by the resource actor.
pub struct CpuPreparation {
    scene: Scene,
    scale: f32,
    fingerprint: SnapshotFingerprint,
    queued: std::sync::atomic::AtomicBool,
    result: std::sync::Mutex<Option<std::result::Result<PreparedCpuSnapshot, String>>>,
}
impl CpuPreparation {
    pub fn mark_requested(&self) -> bool {
        !self.queued.swap(true, std::sync::atomic::Ordering::AcqRel)
    }
    pub fn prepare(&self) -> std::result::Result<Option<TreeCache>, String> {
        let mut result = TreeCpuRenderer::prepare_snapshot(&self.scene, self.scale)
            .map_err(|error| error.to_string());
        // Keep the worker's already baked pixels warm for later scene changes.
        // The snapshot still owns its frame until the UI accepts it, including
        // the direct-paint fallback when compact-cache admission is denied.
        let cache = result
            .as_mut()
            .ok()
            .filter(|prepared| prepared.release_cache)
            .map(|prepared| {
                let frame = prepared.renderer.cache.frame.clone();
                let cache = std::mem::take(&mut prepared.renderer.cache);
                prepared.renderer.cache.frame = frame;
                cache
            });
        let status = result.as_ref().map(|_| cache).map_err(Clone::clone);
        *self.result.lock().map_err(|_| "CPU preparation poisoned")? = Some(result);
        status
    }
}
#[derive(Debug)]
pub struct ResourcePreparationFailed(pub String);
impl std::fmt::Display for ResourcePreparationFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ResourcePreparationFailed {}
/// Worker-only intermediate: it cannot paint before retained-cache admission.
pub struct PreparedCpuSnapshot {
    renderer: TreeCpuRenderer,
    native_budget: Option<bead_core::cache::Budget>,
    release_cache: bool,
}
impl PreparedCpuSnapshot {
    pub fn accept(mut self) -> Result<TreeCpuRenderer> {
        if let Some(budget) = self.native_budget {
            let bytes = self
                .renderer
                .flattened
                .as_ref()
                .map_or(0, |(_, _, pixels)| pixels.bytes());
            match budget.reserve(bytes + 64) {
                Ok(charge) => self.renderer.group_charge = Some(charge),
                Err("retained cache byte budget exceeded") => {
                    // A prepared GPU picker can already occupy its full native view
                    // allowance. Keep the prepared CPU frame and paint it directly
                    // rather than turning an optional flat-composite cache into a UI error.
                    self.renderer.flattened = None;
                    self.renderer.group_charge = None;
                    self.renderer.snapshot_fingerprint = None;
                    self.renderer.opaque_composition = OpaqueComposition::Direct;
                    self.renderer.group_budget = Some(budget);
                    return Ok(self.renderer);
                }
                Err(error) => return Err(error.into()),
            }
            self.renderer.group_budget = Some(budget);
        }
        if self.release_cache {
            self.renderer.cache.release_pixel_storage();
        }
        Ok(self.renderer)
    }
}
pub struct CpuResourcesPending {
    pub request: Arc<CpuPreparation>,
}
impl std::fmt::Debug for CpuResourcesPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CpuResourcesPending")
    }
}
impl std::fmt::Display for CpuResourcesPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CPU worker preparation pending")
    }
}
impl std::error::Error for CpuResourcesPending {}
#[derive(Default)]
pub struct TreeCpuRenderer {
    pub opaque_composition: OpaqueComposition,
    pub cache: TreeCache,
    /// Number of content-group composites; pose/opacity changes reuse each group.
    pub opacity_builds: usize,
    /// Opaque frames compose primitives directly rather than reuse an opacity group.
    pub direct_composites: usize,
    repair_scratch: RepairScratch,
    flattened: Option<(u64, f32, FlattenedPixels)>,
    group_budget: Option<bead_core::cache::Budget>,
    group_charge: Option<bead_core::cache::Charge>,
    keep_hidden_group: bool,
    sparse_snapshot: bool,
    snapshot_fingerprint: Option<SnapshotFingerprint>,
    snapshot_layers: usize,
    cpu_preparation: Option<Arc<CpuPreparation>>,
    worker_fingerprint: Option<SnapshotFingerprint>,
    /// B0185: the content of a sliding panel, flattened once per slide (see [`SlideContent`]),
    /// and its rows' runs as composited (B0576).
    slide_layer: Option<(u64, Raster, RowRuns)>,
    /// B0570: the slide key until the next prepare: a frame hashes its content once, not once
    /// per damage rect.
    slide_key: Option<(SlideStamp, u64)>,
    /// Slide layers flattened (a test hook: one per slide, none per frame).
    pub slide_layer_builds: usize,
    /// B0205: the close slide's layer, flattened on a low-priority thread while the panel rests open.
    background_layer: Option<BackgroundLayer>,
    /// The current slide layer's content, so a changed scene repaints only what changed.
    slide_damage: Option<(LayerShape, crate::damage::FrameDamage)>,
    /// Slide layers repaired in place instead of flattened again (a test hook).
    pub slide_layer_repairs: usize,
    /// B0205: the settled open picture, painted off the UI thread while the opening slides.
    settled: Option<SettledPaint>,
    /// Settled pictures painted in the background, and repairs served from them (test hooks).
    pub settled_builds: usize,
    pub settled_repairs: usize,
    /// Layers flattened in the background, and adopted by a slide (test hooks).
    pub background_layer_builds: usize,
    pub background_layer_adoptions: usize,
    /// When a reveal panel resting open last rendered new content, at a scale and format.
    close_due: Option<(std::time::Instant, f32, PixelFormat)>,
    close_timer: bool,
    /// B0419: the scroll planes' shifts, the content key of the frame they were placed against
    /// (a close's atlas may render a newer scene without new shifts), and whether the last
    /// render painted its frame directly with an item per scene primitive (the only paint that
    /// applies them).
    shifts: Vec<Shift>,
    shifts_key: u64,
    composites: bool,
    /// B0419 U3b: the shifted plane's clip as last painted; only while a plane is shifted.
    plane_copy: Option<PlaneCopy>,
    plane_steps: PlaneSteps,
    /// B0442: a slide's composite where its layer lies over one flat colour, as last painted.
    slide_copy: Option<SlideCopy>,
    /// B0442: slide paints by path: copy, full, unproven (CPU_SLIDE_STEPS; a test hook).
    slide_steps: [u32; 3],
    /// B0442b: full-compose slide paints over a flat region by why no copy served: first frame, new
    /// layer key, other colour, damage off the region, damage the copy does not reach.
    slide_why: [u32; 5],
    /// B0569: flat-region pixels a slide restored from its copy and saved into it, and its layer's
    /// builds, repairs and adoptions (CPU_SLIDE_STEPS; test hooks).
    slide_px: [u64; 2],
    slide_layers: [u32; 3],
    /// B0442: the body raster (key, region) last checked for one flat colour, and the colour.
    flat_under: Option<((u64, Damage), Option<Flat>)>,
    /// B0544: a test reference composes each damage rect in one piece, with no flat region.
    #[cfg(test)]
    whole: bool,
}
/// B0442: one flat opaque colour, and whether it is a raster texel (else a fill).
type Flat = (bool, [u8; 4]);
/// B0570: what a slide key is for: the scene and frame by address (the frame also by key), the
/// content's split, the scale's bits and whether the format is RGBA.
type SlideStamp = ([usize; 2], [usize; 2], u64, u32, bool);
/// B0442: a slide's composite where its layer lies over one flat colour; `key` is the layer's and
/// that colour (a raster texel or a fill). B0569: kept in LAYER space, which no pose changes:
/// `pixels` has the layer's size and holds the composite inside `rect` (layer px).
struct SlideCopy {
    key: (u64, Flat),
    rect: Damage,
    pixels: Vec<u8>,
}
/// B0442: the `w`×`h` rectangle at (x, y), cut to `within`.
fn placed((x, y): (i64, i64), (w, h): (u32, u32), within: Damage) -> Damage {
    let cut = |at: i64, len: u32, from: u32, to: u32| {
        let (lo, to) = (at.clamp(i64::from(from), i64::from(to)), i64::from(to));
        (lo as u32, ((at + i64::from(len)).clamp(lo, to) - lo) as u32)
    };
    let (x, w) = cut(x, w, within.x, within.x + within.w);
    let (y, h) = cut(y, h, within.y, within.y + within.h);
    Damage { x, y, w, h }
}
/// Where a raster item's texels start, in device px, at scene offset `at`.
fn raster_at(p: Rect, raster: &Raster, at: (f32, f32), scale: f32) -> (i64, i64) {
    let px = |v: f32, origin: u32| (v * scale).round() as i64 + i64::from(origin);
    (
        px(p.x + at.0, raster.origin.0),
        px(p.y + at.1, raster.origin.1),
    )
}
/// B0442: the one opaque colour `item` paints over all of `region` (device px, its clip aside):
/// a solid opaque fill covering it, or a 1:1 opaque raster of one texel value there (a host's
/// body art). Whether it is a texel, and the colour.
fn flat_colour(item: &Item, r: Damage, at: (f32, f32), scale: f32) -> Option<Flat> {
    match (&item.primitive, &item.raster) {
        (Primitive::Rounded { fill, radial, .. }, None) => {
            (fill[3] == 255 && radial.is_none() && fill_covers(&item.primitive, at, scale, r))
                .then_some((false, *fill))
        }
        (p, Some(raster)) if raster.stretch.is_none() && p.opacity() >= 1. => {
            let ((x, y), w) = (raster_at(rect(p), raster, at, scale), raster.pixels.width());
            if r.w * r.h == 0 || placed((x, y), (w, raster.pixels.height()), r) != r {
                return None;
            }
            let texels = raster.pixels.data().as_chunks::<4>().0;
            let line = |row: u32| {
                let at = (i64::from(row) - y) as usize * w as usize + (i64::from(r.x) - x) as usize;
                &texels[at..at + r.w as usize]
            };
            let first = line(r.y)[0];
            let flat = (r.y..r.y + r.h).all(|row| line(row).iter().all(|t| *t == first));
            (first[3] == 255 && flat).then_some((true, first))
        }
        _ => None,
    }
}
/// B0441: clip steps by path: band, then fallbacks background, fraction, damage, content, other.
#[derive(Default)]
struct PlaneSteps {
    at: (u32, u32, f32),
    counts: [u32; 6],
    under: &'static str,
}
impl PlaneSteps {
    /// The always-on line of an ended sequence; None for one of no steps.
    fn line(&self) -> Option<String> {
        let [band, background, fraction, damage, content, other] = self.counts;
        let fallback = background + fraction + damage + content + other;
        let ((w, h, scale), under, steps) = (self.at, self.under, band + fallback);
        (steps > 0).then(|| format!("CPU_PLANE_STEPS clip={w}x{h} scale={scale} steps={steps} band={band} fallback={fallback} fb_background={background} fb_fraction={fraction} fb_damage={damage} fb_content={content} fb_other={other} under={under}"))
    }
}
/// B0419 U3b: a shifted plane's clip in target bytes, with the content signature, presented
/// position (device px) and overlay columns it was painted with.
struct PlaneCopy {
    key: u64,
    clip: Damage,
    top: f32,
    overlays: Vec<Damage>,
    pixels: Vec<u8>,
}
/// B0205: an opening ends on the worker-prepared frame at the slide's offset, painted directly
/// over the whole surface (the window no longer clips any content), which avoids doing a full
/// repaint on the UI thread during the opening. The same paint runs on one
/// low-priority thread while the opening slides; the settled frames copy their owed regions from
/// it once it has finished (never waiting; otherwise they paint directly as before). The
/// painter is identical and a repair region paints the same pixels as a full paint, so the copy
/// is pixel-identical to painting directly.
struct SettledPaint {
    frame: Arc<Frame>,
    offset: (u32, u32),
    target: (u32, u32, u32, bool),
    job: Option<std::thread::JoinHandle<Option<Pixmap>>>,
    pixels: Option<Pixmap>,
    used: std::time::Instant,
}
impl SettledPaint {
    fn matches(&self, frame: &Frame, offset: (f32, f32), target: &ShmTarget<'_>) -> bool {
        // B0511: by content key, so an identical scene installed mid-slide (a new frame) still settles from it.
        self.frame.key == frame.key
            && self.offset == (offset.0.to_bits(), offset.1.to_bits())
            && self.target
                == (
                    target.width,
                    target.height,
                    target.scale.to_bits(),
                    target.format == PixelFormat::Rgba,
                )
    }
}
/// What a slide layer's pixels are laid out for; a repair needs the same shape.
#[derive(Clone, Copy, PartialEq)]
struct LayerShape {
    scene_start: usize,
    size: (u32, u32),
    origin: (u32, u32),
    scale: u32,
    rgba: bool,
}
/// B0205: closing, the whole open picture is the slide content, so its layer is known as soon
/// as the panel rests open. Flattening it on the slide's first frame was the longest UI-thread
/// stall of a close on battery (~100–140 ms live); one low-priority thread paints it instead,
/// and a close whose content key matches adopts it if it has finished (never waiting for it).
struct BackgroundLayer {
    key: u64,
    size: (u32, u32),
    job: std::thread::JoinHandle<Option<Pixmap>>,
    charge: bead_core::cache::Charge,
}
/// B0185: a panel slide in progress moves its content as one piece: the content above the
/// reshaped body slides behind the reveal window, opening and closing alike (B0431).
/// Painting that content primitive by primitive costs every frame as much as a full repaint
/// (fills, strokes and blends over the whole panel), so it is flattened once per slide into a
/// layer, and each frame paints only the body below it and composites the layer at its pose.
struct SlideContent {
    /// First content primitive in the scene, and its item in the posed frame (after the body's
    /// growing-edge pieces).
    scene_start: usize,
    posed_start: usize,
    /// Content offset relative to the scene this frame, and the reveal window clipping it.
    offset: (f32, f32),
    window: Option<Rect>,
}
impl SlideContent {
    fn of(scene: &Scene, frame: &Frame) -> Option<Self> {
        let motion = scene
            .motion
            .as_ref()
            .filter(|m| m.reveal && m.progress < 1.)?;
        let window = scene.reveal_window()?;
        // The body (its parts and whatever lies below them) is reshaped per frame.
        let scene_start = motion.parts.iter().map(|(index, _)| index + 1).max()?;
        let posed_start = scene_start + frame.items.len().checked_sub(scene.primitives.len())?;
        if scene_start >= scene.primitives.len() || posed_start >= frame.items.len() {
            return None;
        }
        let offset = scene.content_offset(scene_start);
        // The posed content must be the scene's content at this offset, item for item.
        let matches = |posed: usize, index: usize| {
            rect(&frame.items[posed].primitive)
                == rect(&scene.primitives[index]).translated(offset.0, offset.1)
        };
        if !matches(posed_start, scene_start)
            || !matches(frame.items.len() - 1, scene.primitives.len() - 1)
        {
            return None;
        }
        Some(Self {
            scene_start,
            posed_start,
            offset,
            window: Some(window),
        })
    }
    /// The content items at their scene (unposed) geometry, with the posed frame's rasters.
    fn items(&self, scene: &Scene, frame: &Frame) -> Vec<Item> {
        frame.items[self.posed_start..]
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let index = self.scene_start + index;
                Item {
                    id: item.id.clone(),
                    primitive: scene.primitives[index].clone(),
                    clip: scene.clips.get(&index).copied(),
                    raster: item.raster.clone(),
                    image: None,
                }
            })
            .collect()
    }
    /// The close slide of a reveal panel resting open (or held at the close's first frame, B0383): the
    /// content above the body, as an open's (B0312, B0431).
    fn closing_from_rest(scene: &Scene, frame: &Frame) -> Option<Self> {
        let motion = scene
            .motion
            .as_ref()
            .filter(|m| m.reveal && m.progress >= 1.)?;
        let scene_start = motion.parts.iter().map(|(index, _)| index + 1).max()?;
        let posed_start = scene_start + frame.items.len().checked_sub(scene.primitives.len())?;
        (scene_start < scene.primitives.len() && posed_start < frame.items.len()).then_some(Self {
            scene_start,
            posed_start,
            offset: (0., 0.),
            window: None,
        })
    }
    /// Identity of the content's pixels: its primitives, own clips and rasters at a scale and format.
    fn key(&self, scene: &Scene, frame: &Frame, scale: f32, format: PixelFormat) -> u64 {
        #[cfg(test)]
        SLIDE_KEYS.set(SLIDE_KEYS.get() + 1);
        let mut hash = KEYS.build_hasher();
        (
            scale.to_bits(),
            format == PixelFormat::Rgba,
            self.scene_start,
        )
            .hash(&mut hash);
        for value in [
            scene.bounds.x,
            scene.bounds.y,
            scene.bounds.w,
            scene.bounds.h,
        ] {
            value.to_bits().hash(&mut hash);
        }
        for (index, item) in frame.items[self.posed_start..].iter().enumerate() {
            let index = self.scene_start + index;
            hash_primitive(&scene.primitives[index], false, &mut hash);
            if let Some(clip) = scene.clips.get(&index) {
                [clip.x, clip.y, clip.w, clip.h]
                    .map(f32::to_bits)
                    .hash(&mut hash);
            }
            item.raster
                .as_ref()
                .map(|raster| raster.key)
                .hash(&mut hash);
        }
        hash.finish()
    }
}
/// Paint `items` into a new layer of `size` device pixels, in bands (the repair mask is
/// bounded per call).
fn flatten_layer(
    items: &[Item],
    offset: (f32, f32),
    (w, h): (u32, u32),
    scale: f32,
    format: PixelFormat,
    scratch: &mut RepairScratch,
) -> Result<Pixmap> {
    let mut pixels = Pixmap::new(w, h).ok_or("slide layer size")?;
    let band = (RepairScratch::CAP / w as usize).clamp(1, h as usize) as u32;
    for y in (0..h).step_by(band as usize) {
        paint_items_on(
            items,
            offset,
            ShmTarget {
                bytes: pixels.data_mut(),
                width: w,
                height: h,
                scale,
                format,
            },
            Damage {
                x: 0,
                y,
                w,
                h: band.min(h - y),
            },
            scratch,
            &[],
            true,
        )?;
    }
    Ok(pixels)
}
/// Repaint one region of a flattened layer from its items, in bands.
fn repaint_layer(
    items: &[Item],
    offset: (f32, f32),
    pixels: &mut Pixmap,
    scale: f32,
    format: PixelFormat,
    region: Damage,
    scratch: &mut RepairScratch,
) -> Result<()> {
    let (w, h) = (pixels.width(), pixels.height());
    let region = intersection(region, Damage::full(w, h));
    if region.w == 0 || region.h == 0 {
        return Ok(());
    }
    let band = (RepairScratch::CAP / w as usize).clamp(1, region.h as usize) as u32;
    for y in (region.y..region.y + region.h).step_by(band as usize) {
        paint_items(
            items,
            offset,
            ShmTarget {
                bytes: pixels.data_mut(),
                width: w,
                height: h,
                scale,
                format,
            },
            Damage {
                x: region.x,
                y,
                w: region.w,
                h: band.min(region.y + region.h - y),
            },
            scratch,
            &[],
        )?;
    }
    Ok(())
}
fn layer_raster(pixels: Pixmap, key: u64, charge: bead_core::cache::Charge) -> Raster {
    Raster {
        changed: Damage::full(pixels.width(), pixels.height()),
        pixels: Arc::new(pixels),
        origin: (0, 0),
        key,
        base_key: None,
        stretch: None,
        _charge: charge,
    }
}
impl Frame {
    /// A bare frame of `items` (no budget, assets or layers), for semantic damage of a layer.
    fn of_items(items: Vec<Item>, scale: f32) -> Self {
        Self {
            items,
            scale,
            key: 0,
            native_resource_budget: None,
            _assets: Vec::new(),
            layer_count: 0,
            layers: Vec::new(),
            edges: Vec::new(),
            _accounting: None,
        }
    }
}
enum FlattenedPixels {
    Dense(Pixmap),
    Sparse(SparsePixels),
}
struct SparsePixels {
    width: u32,
    height: u32,
    rows: Vec<usize>,
    words: Vec<u32>,
}
impl FlattenedPixels {
    fn bytes(&self) -> usize {
        match self {
            Self::Dense(pixels) => pixels.data().len(),
            Self::Sparse(sparse) => sparse.bytes(),
        }
    }
}
impl TreeCpuRenderer {
    /// Freeze prepared CPU content for immediate painting after retiring a GPU backend.
    /// Position and opacity remain live; the cached group also survives the hidden pose.
    pub fn snapshot(scene: &Scene, scale: f32) -> Result<Self> {
        Self::prepare_snapshot(scene, scale)?.accept()
    }
    pub fn prepare_snapshot(scene: &Scene, scale: f32) -> Result<PreparedCpuSnapshot> {
        let content = cpu_content_scene(scene);
        let mut renderer = Self::with_opaque_composition(OpaqueComposition::Cached);
        renderer.keep_hidden_group = true;
        renderer.sparse_snapshot = true;
        // Dense intermediates live only on this worker until the flat snapshot
        // is complete; the finished allocation rejoins the native view ceiling.
        let native_budget = scene
            .prepared
            .get(&scale.to_bits())
            .and_then(|frame| frame.native_resource_budget.clone());
        if native_budget.is_some() {
            let scratch =
                bead_core::cache::Budget::new("cpu-snapshot-scratch", 128 * bead_core::cache::MIB);
            renderer.cache.raster_budget = Some(scratch.clone());
            renderer.cache.node_budget = Some(scratch.clone());
            renderer.cache.frame_budget = Some(scratch.clone());
            renderer.group_budget = Some(scratch);
        }

        renderer.prepare(&content, scale)?;
        renderer.cache_content(&content)?;
        if !scene.motion.as_ref().is_some_and(|motion| motion.reveal) {
            let fingerprint = SnapshotFingerprint::new(&content, scale)?;
            renderer.snapshot_layers = renderer
                .cache
                .frame
                .as_ref()
                .map_or(0, |frame| frame.layer_count);
            renderer.snapshot_fingerprint = Some(fingerprint);
        }
        Ok(PreparedCpuSnapshot {
            renderer,
            native_budget,
            release_cache: !scene.motion.as_ref().is_some_and(|motion| motion.reveal),
        })
    }

    fn cache_content(&mut self, scene: &Scene) -> Result<()> {
        let frame = self.cache.frame.as_ref().ok_or("unprepared layer tree")?;
        // B0503: the flatten is painted at and sized from `scene.bounds`, which a host's crop can change
        // while the (adopted) frame stays the same, so the bounds belong to its key.
        let content = {
            use std::hash::{Hash, Hasher};
            let mut hasher = KEYS.build_hasher();
            frame.key.hash(&mut hasher);
            let b = scene.bounds;
            [b.x, b.y, b.w, b.h].map(f32::to_bits).hash(&mut hasher);
            hasher.finish()
        };
        if self
            .flattened
            .as_ref()
            .is_some_and(|(key, scale, _)| *key == content && *scale == frame.scale)
        {
            return Ok(());
        }
        let (w, h) = (
            (scene.bounds.w * frame.scale).ceil() as u32,
            (scene.bounds.h * frame.scale).ceil() as u32,
        );
        let full_bytes = u64::from(w) * u64::from(h) * 4;
        if full_bytes > 64 * 1024 * 1024 {
            return Err("opacity group exceeds budget".into());
        }
        self.flattened = None;
        self.group_charge = None;
        let full_charge = self
            .group_budget
            .get_or_insert_with(|| {
                bead_core::cache::Budget::new("cpu-composite", 64 * bead_core::cache::MIB)
            })
            .reserve(w as usize * h as usize * 4 + 64)?;
        let mut pixels = Pixmap::new(w, h).ok_or("opacity group")?;
        paint(
            frame,
            (-scene.bounds.x, -scene.bounds.y),
            ShmTarget {
                bytes: pixels.data_mut(),
                width: w,
                height: h,
                scale: frame.scale,
                format: PixelFormat::Rgba,
            },
            Damage::full(w, h),
        )?;
        let pixels = if self.sparse_snapshot {
            compress_rows(pixels)
        } else {
            FlattenedPixels::Dense(pixels)
        };
        if self.sparse_snapshot {
            bead_core::vprintln!(
                "CPU_SNAPSHOT full_bytes={full_bytes} retained_bytes={}",
                pixels.bytes()
            );
        }
        drop(full_charge);
        self.group_charge = Some(
            self.group_budget
                .get_or_insert_with(|| {
                    bead_core::cache::Budget::new("cpu-composite", 64 * bead_core::cache::MIB)
                })
                .reserve(pixels.bytes() + 64)?,
        );
        self.opacity_builds += 1;
        self.flattened = Some((content, frame.scale, pixels));
        Ok(())
    }
    /// B0205: start flattening the close layer of a reveal panel resting open, once per content
    /// key. The next slide adopts or drops it and a faded pose drops it, so nothing is held
    /// once the panel has closed.
    fn start_background_layer(
        &mut self,
        slide: SlideContent,
        scene: &Scene,
        frame: &Frame,
        scale: f32,
        format: PixelFormat,
    ) {
        let key = slide.key(scene, frame, scale, format);
        if self
            .background_layer
            .as_ref()
            .is_some_and(|layer| layer.key == key)
        {
            return;
        }
        // A superseded job finishes on its own; its pixels are dropped unseen.
        self.background_layer = None;
        let size = (
            (scene.bounds.w * scale).ceil().max(1.) as u32,
            (scene.bounds.h * scale).ceil().max(1.) as u32,
        );
        let Ok(charge) = self
            .group_budget
            .get_or_insert_with(|| {
                bead_core::cache::Budget::new("cpu-composite", 64 * bead_core::cache::MIB)
            })
            .reserve(size.0 as usize * size.1 as usize * 4 + 64)
        else {
            return;
        };
        let items = slide.items(scene, frame);
        let offset = (-scene.bounds.x, -scene.bounds.y);
        let job = bead_core::thread::spawn_background("bead-close-layer", move || {
            flatten_layer(
                &items,
                offset,
                size,
                scale,
                format,
                &mut RepairScratch::default(),
            )
            .ok()
        });
        if let Ok(job) = job {
            self.background_layer_builds += 1;
            self.background_layer = Some(BackgroundLayer {
                key,
                size,
                job,
                charge,
            });
        }
    }
    /// B0205: paint the opening's settled frame on a low-priority thread, once per opening.
    fn prepare_settled(
        &mut self,
        frame: &Arc<Frame>,
        offset: (f32, f32),
        (width, height): (u32, u32),
        scale: f32,
        format: PixelFormat,
    ) {
        if let Some(settled) = self.settled.as_mut() {
            // One paint per opening: a frame replaced mid-slide settles by painting directly
            // rather than starting a second background paint (total CPU matters on battery).
            settled.used = std::time::Instant::now();
            return;
        }
        let paint = frame.clone();
        let job = bead_core::thread::spawn_background("bead-settled", move || {
            flatten_layer(
                &paint.items,
                offset,
                (width, height),
                scale,
                format,
                &mut RepairScratch::default(),
            )
            .ok()
        });
        self.settled = job.ok().map(|job| {
            self.settled_builds += 1;
            SettledPaint {
                frame: frame.clone(),
                offset: (offset.0.to_bits(), offset.1.to_bits()),
                target: (width, height, scale.to_bits(), format == PixelFormat::Rgba),
                job: Some(job),
                pixels: None,
                used: std::time::Instant::now(),
            }
        });
    }
    /// B0205: serve a direct repair of a settled frame from its background paint, if one matches.
    fn repair_from_settled(
        &mut self,
        frame: &Frame,
        offset: (f32, f32),
        target: &mut ShmTarget<'_>,
        damage: Damage,
    ) -> bool {
        let Some(settled) = self
            .settled
            .as_mut()
            .filter(|settled| settled.matches(frame, offset, target))
        else {
            self.settled = None;
            return false;
        };
        if let Some(job) = settled.job.take() {
            if !job.is_finished() {
                // Never wait for it: paint this frame directly.
                self.settled = None;
                return false;
            }
            settled.pixels = job.join().ok().flatten();
        }
        let Some(pixels) = settled.pixels.as_ref() else {
            self.settled = None;
            return false;
        };
        settled.used = std::time::Instant::now();
        let damage = intersection(damage, Damage::full(target.width, target.height));
        let stride = target.width as usize * 4;
        for row in damage.y..damage.y + damage.h {
            let start = row as usize * stride + damage.x as usize * 4;
            let range = start..start + damage.w as usize * 4;
            target.bytes[range.clone()].copy_from_slice(&pixels.data()[range]);
        }
        self.settled_repairs += 1;
        true
    }
    /// The slide's content layer for this key: kept, adopted from the idle build, repaired or flattened.
    fn ensure_slide_layer(
        &mut self,
        scene: &Scene,
        frame: &Frame,
        slide: &SlideContent,
        scale: f32,
        format: PixelFormat,
    ) -> Result<()> {
        let stamp = (
            [
                scene as *const Scene as usize,
                frame as *const Frame as usize,
            ],
            [slide.scene_start, slide.posed_start],
            frame.key,
            scale.to_bits(),
            format == PixelFormat::Rgba,
        );
        let key = match self.slide_key {
            Some((last, key)) if last == stamp => key,
            _ => slide.key(scene, frame, scale, format),
        };
        self.slide_key = Some((stamp, key));
        if self
            .slide_layer
            .as_ref()
            .is_some_and(|(last, ..)| *last == key)
        {
            self.background_layer = None;
        } else {
            let _profile = bead_core::profile::Span::new("slide_layer");
            let (w, h) = (
                (scene.bounds.w * scale).ceil().max(1.) as u32,
                (scene.bounds.h * scale).ceil().max(1.) as u32,
            );
            let shape = LayerShape {
                scene_start: slide.scene_start,
                size: (w, h),
                origin: (scene.bounds.x.to_bits(), scene.bounds.y.to_bits()),
                scale: scale.to_bits(),
                rgba: format == PixelFormat::Rgba,
            };
            let offset = (-scene.bounds.x, -scene.bounds.y);
            let content = Frame::of_items(slide.items(scene, frame), scale);
            let background = self
                .background_layer
                .take()
                // Never wait: an unfinished job is dropped and the layer flattened here.
                .filter(|layer| layer.key == key && layer.size == (w, h) && layer.job.is_finished())
                .and_then(|layer| match layer.job.join() {
                    Ok(Some(pixels)) if (pixels.width(), pixels.height()) == (w, h) => {
                        Some((pixels, layer.charge))
                    }
                    _ => None,
                });
            if let Some((pixels, charge)) = background {
                self.background_layer_adoptions += 1;
                self.slide_layers[2] += 1;
                self.slide_layer = Some((key, layer_raster(pixels, key, charge), RowRuns(vec![])));
                let mut damage = crate::damage::FrameDamage::default();
                damage.update(&content, offset, 1., w, h)?;
                self.slide_damage = Some((shape, damage));
            } else if let (Some((last, layer, runs)), Some((current, damage))) =
                (self.slide_layer.as_mut(), self.slide_damage.as_mut())
                && *current == shape
            {
                // B0205: a new scene or new rasters mid-slide repaint only the content that
                // changed (semantic damage of the layer's own items), never the whole layer.
                let regions = damage.update(&content, offset, 1., w, h)?;
                let pixels = Arc::make_mut(&mut layer.pixels);
                *runs = RowRuns::default();
                for region in regions {
                    repaint_layer(
                        &content.items,
                        offset,
                        pixels,
                        scale,
                        format,
                        region,
                        &mut self.repair_scratch,
                    )?;
                }
                *last = key;
                layer.key = key;
                self.slide_layer_repairs += 1;
                self.slide_layers[1] += 1;
            } else {
                self.slide_layer = None;
                self.slide_damage = None;
                let charge = self
                    .group_budget
                    .get_or_insert_with(|| {
                        bead_core::cache::Budget::new("cpu-composite", 64 * bead_core::cache::MIB)
                    })
                    .reserve(w as usize * h as usize * 4 + 64)?;
                let pixels = flatten_layer(
                    &content.items,
                    offset,
                    (w, h),
                    scale,
                    format,
                    &mut self.repair_scratch,
                )?;
                self.slide_layer_builds += 1;
                self.slide_layers[0] += 1;
                self.slide_layer = Some((key, layer_raster(pixels, key, charge), RowRuns(vec![])));
                let mut damage = crate::damage::FrameDamage::default();
                damage.update(&content, offset, 1., w, h)?;
                self.slide_damage = Some((shape, damage));
            }
        }
        Ok(())
    }
    /// B0442: a slide ended (its copy is already dropped): log its paints by path, if any.
    fn end_slide_steps(&mut self) {
        self.flat_under = None;
        let [copy, full, unproven] = std::mem::take(&mut self.slide_steps);
        let [first, key, colour, off, short] = std::mem::take(&mut self.slide_why);
        let steps = copy + full + unproven;
        if steps > 0 {
            // Taken with the line, so a layer built in the hold counts on its slide.
            let [builds, repairs, adoptions] = std::mem::take(&mut self.slide_layers);
            let [restored, saved] = std::mem::take(&mut self.slide_px);
            bead_core::profile::eline(format_args!(
                "CPU_SLIDE_STEPS steps={steps} copy={copy} full={full} unproven={unproven} \
                 why_first={first} why_key={key} why_colour={colour} why_off={off} why_short={short} \
                 layer_builds={builds} layer_repairs={repairs} layer_adoptions={adoptions} \
                 restore_px={restored} save_px={saved}"
            ));
        }
    }
    /// B0441: a shifted sequence ended: drop the plane copy and log the steps (the line logged).
    fn end_plane_steps(&mut self) -> Option<String> {
        self.plane_copy = None;
        let line = std::mem::take(&mut self.plane_steps).line()?;
        bead_core::profile::eline(format_args!("{line}"));
        Some(line)
    }
    /// B0419 U3b: a plane clip repaint moves last step's clip by the delta and paints only the
    /// exposed band and the overlays' columns. One it cannot prove (another signature, a
    /// fractional delta, damage beyond the clip) paints the clip in full and keeps it.
    fn paint_shifted(
        &mut self,
        scene: &Scene,
        frame: &Frame,
        target: ShmTarget<'_>,
        damage: Damage,
        copy: Option<PlaneCopy>,
    ) -> Result<()> {
        let (width, height, scale, format) =
            (target.width, target.height, target.scale, target.format);
        let (bytes, shifts) = (target.bytes, &self.shifts[..]);
        let paint = |bytes: &mut [u8], region, scratch: &mut RepairScratch| {
            let target = ShmTarget {
                bytes,
                width,
                height,
                scale,
                format,
            };
            paint_items(&frame.items, scene.offset, target, region, scratch, shifts)
        };
        let clip = shifts[0].1.translated(scene.offset.0, scene.offset.1);
        let clip = clip.pixels(scale, width, height);
        let dims = (width, height, scale, format);
        let plan = plane_copy_plan(scene, &frame.items, shifts, clip, dims);
        let (proven, whole) = (plan.is_ok(), intersection(damage, clip) == clip);
        self.plane_steps.at = (clip.w, clip.h, scale);
        if let (Err(kind), true) = (&plan, whole) {
            self.plane_steps.counts[if kind.is_empty() { 5 } else { 1 }] += 1;
            if !kind.is_empty() {
                self.plane_steps.under = *kind;
            }
        }
        let Some((key, top, overlays)) = plan.ok().filter(|_| whole) else {
            // Another region keeps the copy (it still shows its step); an unproven plane drops it.
            self.plane_copy = copy.filter(|_| proven);
            return paint(bytes, damage, &mut self.repair_scratch);
        };
        let row =
            |y: u32| (y * width + clip.x) as usize * 4..(y * width + clip.x + clip.w) as usize * 4;
        let (mut repaint, mut pixels) = (vec![damage], Vec::new());
        let path = match &copy {
            Some(copy) if copy.key != key || copy.clip != clip => 4,
            Some(_) if damage != clip => 3,
            Some(c) if (c.top - top - (c.top - top).round()).abs() >= 1e-3 => 2,
            Some(c) if (c.top - top).abs() < clip.h as f32 => 0,
            _ => 5,
        };
        self.plane_steps.counts[path] += 1;
        if let Some(copy) = copy {
            if path == 0 {
                let (dy, stride) = ((copy.top - top).round() as i64, clip.w as usize * 4);
                for y in clip.y..clip.y + clip.h {
                    let from = i64::from(y - clip.y) - dy;
                    if (0..i64::from(clip.h)).contains(&from) {
                        bytes[row(y)]
                            .copy_from_slice(&copy.pixels[from as usize * stride..][..stride]);
                    }
                }
                let h = dy.unsigned_abs() as u32;
                let y = if dy > 0 { clip.y } else { clip.y + clip.h - h };
                let band = Damage { y, h, ..clip };
                repaint = [band]
                    .into_iter()
                    .chain(copy.overlays)
                    .chain(overlays.iter().copied())
                    .collect();
            }
            pixels = copy.pixels;
        }
        for region in repaint {
            paint(&mut *bytes, region, &mut self.repair_scratch)?;
        }
        pixels.clear();
        for y in clip.y..clip.y + clip.h {
            pixels.extend_from_slice(&bytes[row(y)]);
        }
        self.plane_copy = Some(PlaneCopy {
            key,
            clip,
            top,
            overlays,
            pixels,
        });
        Ok(())
    }
    /// B0185: one slide frame: the body below the content as primitives, then the content layer
    /// (flattened on the first frame of the slide) at its pose, inside the reveal window.
    fn paint_slide(
        &mut self,
        scene: &Scene,
        frame: &Frame,
        slide: &SlideContent,
        target: ShmTarget<'_>,
        damage: Damage,
        copy: Option<SlideCopy>,
    ) -> Result<()> {
        let ShmTarget {
            bytes,
            width,
            height,
            scale,
            format,
        } = target;
        // Not on the frame that flattens the layer: the settled paint starts once the slide runs.
        if scene.motion.as_ref().is_some_and(|m| m.open)
            && self.slide_layer.is_some()
            && let Some(settled) = scene.prepared.get(&scale.to_bits())
        {
            self.prepare_settled(settled, scene.offset, (width, height), scale, format);
        }
        self.ensure_slide_layer(scene, frame, slide, scale, format)?;
        let (key, layer, runs) = self.slide_layer.as_mut().expect("slide layer built");
        let x = ((scene.offset.0 + slide.offset.0 + scene.bounds.x) * scale).round() as i64;
        let y = ((scene.offset.1 + slide.offset.1 + scene.bounds.y) * scale).round() as i64;
        let window = slide
            .window
            .map(|c| c.translated(scene.offset.0, scene.offset.1));
        let window = window.map_or(Damage::full(width, height), |c| {
            c.pixels(scale, width, height)
        });
        let extent = (layer.pixels.width(), layer.pixels.height());
        let over = placed((x, y), extent, window);
        let lo = (i64::from(over.x) - x) as usize;
        let body = &frame.items[..slide.posed_start];
        let mut compose = |bytes: &mut [u8], region, scratch: &mut RepairScratch| -> Result<()> {
            let target = ShmTarget {
                bytes: &mut *bytes,
                width,
                height,
                scale,
                format,
            };
            paint_items(body, scene.offset, target, region, scratch, &[])?;
            let clip = intersection(region, over);
            if clip.w > 0 && clip.h > 0 {
                let _profile = bead_core::profile::Span::new("slide_blend");
                let runs = Some((&mut *runs, (lo, lo + over.w as usize)));
                blend_over(bytes, width, 0, clip, layer, (x, y), 1., extent, runs);
            }
            Ok(())
        };
        // B0442: where this frame is one flat colour ⊕ the layer, in `over`: the flat part of the last
        // body item at the posed body's middle, if it paints one opaque colour there and no later body
        // item reaches it. An art raster is flat past its growing edge's band: the posed body inset
        // 48 px (checked once over the open body's inset, cached by its key). B0544: a fill is flat
        // to within a few px of its sides, so a full-depth slide copies all but thin bands.
        let at = scene.offset;
        let px = |c: Rect| c.translated(at.0, at.1).pixels(scale, width, height);
        // Past the growing edge's band (`EDGE_INSIDE`), which is not the flat art.
        let m = EDGE_INSIDE + 4.;
        let inset = |b: Rect, (x, y): (f32, f32)| {
            px(Rect::new(b.x + x, b.y + y, b.w - 2. * x, b.h - 2. * y))
        };
        let posed = scene.posed_body().map(|b| b.translated(-at.0, -at.1));
        let r = intersection(over, posed.map_or(Damage::full(0, 0), |b| inset(b, (m, m))));
        let flat = (|| {
            // As painted: a raster's texels, else the rect padded past its antialiasing and half its
            // border or stroke (`paint_items`); `drawn` inside the item's clip.
            let bounds = |item: &Item| {
                let (p, full) = (rect(&item.primitive), Damage::full(width, height));
                let Some(t) = &item.raster else {
                    let d = 4.
                        + match &item.primitive {
                            Primitive::Rounded { border, .. } => {
                                border.map_or(0., |(_, w)| w / 2.) + 2. / scale
                            }
                            Primitive::Arc { stroke_width, .. }
                            | Primitive::Polyline { stroke_width, .. } => stroke_width / 2.,
                            _ => 0.,
                        };
                    return px(Rect::new(p.x - d, p.y - d, p.w + 2. * d, p.h + 2. * d));
                };
                placed(raster_at(p, t, at, scale), t.extent(p, scale), full)
            };
            let drawn = |i: &Item| i.clip.map_or(bounds(i), |c| intersection(bounds(i), px(c)));
            let under = |r: Damage| {
                let reaches = |i: &Item| intersection(drawn(i), r).w * intersection(drawn(i), r).h;
                body.iter().rposition(|i| reaches(i) > 0)
            };
            // The middle: a line while the body is under 2 × 48 px deep.
            let (b, edge) = (posed?, scene.motion.as_ref()?.edge);
            let mid = m.min(b.w.min(b.h) / 2. - 1.);
            let found = under(intersection(over, inset(b, (mid, mid))))?;
            let item = &body[found];
            let fits = |r: Damage| {
                r.w * r.h > 0 && under(r) == Some(found) && intersection(drawn(item), r) == r
            };
            let Some(raster) = &item.raster else {
                // B0544: a fill is flat inside its rect less its radius along the slide, and inside the
                // posed body past a neighbour's 4 px pad (`bounds`: a fillet's); else as art.
                let Primitive::Rounded {
                    rect,
                    radius,
                    border,
                    ..
                } = &item.primitive
                else {
                    return None;
                };
                let aa = border.map_or(0., |(_, w)| w / 2.) + 3. / scale;
                let k = radius.max(0.).min(rect.w.min(rect.h) / 2.) + aa;
                let along = if edge.inward().0 == 0. {
                    (aa, k)
                } else {
                    (k, aa)
                };
                let fill = intersection(inset(*rect, along), inset(b, (4. + aa, 4. + aa)));
                return [intersection(over, fill), r]
                    .into_iter()
                    .filter(|&r| fits(r))
                    .find_map(|r| flat_colour(item, r, at, scale).map(|colour| (r, colour)));
            };
            if !fits(r) {
                return None;
            }
            let whole = intersection(inset(scene.reveal_body()?, (m, m)), bounds(item));
            if self.flat_under.as_ref().map(|(key, _)| *key) != Some((raster.key, whole)) {
                self.flat_under = Some(((raster.key, whole), flat_colour(item, whole, at, scale)));
            }
            let colour = self.flat_under.as_ref()?.1?;
            (intersection(whole, r) == r).then_some((r, colour))
        })();
        #[cfg(test)]
        let flat = flat.filter(|_| !self.whole);
        // What the copy holds of this frame (its layer moved by the pose delta) is copied.
        let miss = flat.and_then(|(_, under)| match &copy {
            None => Some(0),
            Some(c) if c.key.0 != *key => Some(1),
            Some(c) if c.key.1 != under => Some(2),
            _ => None,
        });
        let reuse = copy.filter(|c| flat.is_some_and(|(_, under)| c.key == (*key, under)));
        // B0569: the flat region this call owes, and a rect of it in layer px (`r` is inside
        // `over`, so inside the layer as posed).
        let s = flat.map_or(Damage::full(0, 0), |(r, _)| intersection(r, damage));
        let in_layer = |d: Damage| Damage {
            x: (i64::from(d.x) - x) as u32,
            y: (i64::from(d.y) - y) as u32,
            ..d
        };
        let stride = extent.0 as usize * 4;
        let mut moved = Damage::full(0, 0);
        if let Some(c) = reuse.as_ref().filter(|_| s.w > 0 && s.h > 0) {
            let cut = intersection(c.rect, in_layer(s));
            if cut.w > 0 && cut.h > 0 {
                moved = Damage {
                    x: (i64::from(cut.x) + x) as u32,
                    y: (i64::from(cut.y) + y) as u32,
                    ..cut
                };
            }
            let len = moved.w as usize * 4;
            let _profile = bead_core::profile::Span::new("slide_restore");
            self.slide_px[0] += u64::from(moved.w) * u64::from(moved.h);
            for row in 0..moved.h {
                let from = (cut.y + row) as usize * stride + cut.x as usize * 4;
                let to = ((moved.y + row) * width + moved.x) as usize * 4;
                bytes[to..to + len].copy_from_slice(&c.pixels[from..from + len]);
            }
        }
        let copied = moved.w > 0 && moved.h > 0;
        // Copy, full (no copy matched or reached, or no flat region), or unproven.
        let unproven = flat.is_none() && r.w * r.h > 0;
        self.slide_steps[usize::from(!copied) + usize::from(unproven)] += 1;
        if let (false, Some((r, _))) = (copied, flat) {
            let off = intersection(r, damage).w * intersection(r, damage).h == 0;
            self.slide_why[miss.unwrap_or(3 + usize::from(!off))] += 1;
        }
        // The damage around the flat region composes as before, and the flat region around what was
        // copied apart (B0544: no piece spans both the body's edges, painted through a mask, and its
        // flat middle, which a fill paints directly; the slide's two ends span only the inner rect
        // across it, so a joined end inside a fill paints directly too).
        let vertical = scene
            .motion
            .as_ref()
            .is_some_and(|m| m.edge.inward().0 == 0.);
        let around = |d: Damage, m: Damage| {
            let cut = |x, y, w, h| Damage { x, y, w, h };
            let m = if m.w * m.h > 0 {
                m
            } else {
                cut(d.x, d.y + d.h, d.w, 0)
            };
            let (o, i) = if vertical { (m, d) } else { (d, m) };
            [
                cut(o.x, d.y, o.w, m.y - d.y),
                cut(o.x, m.y + m.h, o.w, d.y + d.h - m.y - m.h),
                cut(d.x, i.y, m.x - d.x, i.h),
                cut(m.x + m.w, i.y, d.x + d.w - m.x - m.w, i.h),
            ]
        };
        // Art splits only around the copy (B0442): more pieces, each a mask and a walk of the body,
        // would cost more than its texel blits.
        let inside = match flat {
            Some((r, (false, _))) => intersection(r, damage),
            _ => moved,
        };
        let rest = around(damage, inside)
            .into_iter()
            .chain(around(inside, moved));
        self.repair_scratch.polylines = Some(Vec::new());
        #[cfg(test)]
        if B0584_OFF.get() & 4 != 0 {
            self.repair_scratch.polylines = None;
        }
        let composed = rest
            .filter(|r| r.w > 0 && r.h > 0)
            .try_for_each(|region| compose(&mut *bytes, region, &mut self.repair_scratch));
        self.repair_scratch.polylines = None;
        composed?;
        let Some((_, under)) = flat else {
            return Ok(());
        };
        if s.w == 0 || s.h == 0 {
            self.slide_copy = reuse;
            return Ok(());
        }
        // B0569: only what this call composed of the flat region is saved, at its place in the
        // layer (several damage rects per frame and rotating buffers stay exact).
        let mut copy = reuse.unwrap_or_else(|| SlideCopy {
            key: (*key, under),
            rect: Damage::full(0, 0),
            pixels: vec![0; stride * extent.1 as usize],
        });
        let _profile = bead_core::profile::Span::new("slide_save");
        for piece in around(s, moved) {
            let (len, at) = (piece.w as usize * 4, in_layer(piece));
            self.slide_px[1] += u64::from(piece.w) * u64::from(piece.h);
            for row in 0..piece.h * u32::from(piece.w > 0) {
                let from = ((piece.y + row) * width + piece.x) as usize * 4;
                let to = (at.y + row) as usize * stride + at.x as usize * 4;
                copy.pixels[to..to + len].copy_from_slice(&bytes[from..from + len]);
            }
        }
        // The copy grows by a rect that keeps it one rectangle; else the larger stays (B0442b: a
        // later, smaller damage rect keeps the larger copy).
        let (n, area) = (in_layer(s), |d: Damage| u64::from(d.w) * u64::from(d.h));
        let (both, shared) = (copy.rect.union(n), intersection(copy.rect, n));
        if area(both) + area(shared) == area(copy.rect) + area(n) {
            copy.rect = both;
        } else if area(n) > area(copy.rect) {
            copy.rect = n;
        }
        self.slide_copy = Some(copy);
        Ok(())
    }
    pub fn with_opaque_composition(mode: OpaqueComposition) -> Self {
        Self {
            opaque_composition: mode,
            ..Self::default()
        }
    }
}
/// B0205: a resting panel's content is quiet this long before its close layer is flattened,
/// so hover and live updates do not each start a background paint.
const CLOSE_LAYER_QUIET: std::time::Duration = std::time::Duration::from_millis(150);
impl Renderer for TreeCpuRenderer {
    /// B0419: a frozen snapshot, an opacity group, a slide or a frame not one item per primitive
    /// last rendered (or nothing did): main's steps take the worker path.
    fn scroll_shifts(&mut self, shifts: &[Shift]) -> bool {
        self.shifts = shifts.to_vec();
        self.shifts_key = self.cache.frame.as_ref().map_or(0, |frame| frame.key);
        if shifts.is_empty() {
            self.end_plane_steps();
        }
        shifts.is_empty() || self.composites
    }
    fn take_transient_timer(&mut self) -> bool {
        let scratch = self.repair_scratch.used.is_some() && !self.repair_scratch.timer;
        let close = (self.close_due.is_some() || self.settled.is_some()) && !self.close_timer;
        self.repair_scratch.timer |= scratch;
        self.close_timer |= close;
        scratch || close
    }
    fn trim_transient_idle(&mut self) -> Option<std::time::Duration> {
        let scratch = self.repair_scratch.trim_idle(std::time::Instant::now());
        if scratch.is_none() {
            self.end_plane_steps();
        }
        // The settled paint serves the frames that still owe the opening's last damage (one
        // per buffer), then goes once the surface is quiet.
        if self.settled.as_ref().is_some_and(|settled| {
            settled.job.as_ref().is_none_or(|job| job.is_finished())
                && settled.used.elapsed() >= CLOSE_LAYER_QUIET
        }) {
            self.settled = None;
        }
        let close = self
            .close_due
            .map(|(at, _, _)| at)
            .into_iter()
            .chain(self.settled.as_ref().map(|settled| settled.used))
            .map(|at| {
                CLOSE_LAYER_QUIET
                    .saturating_sub(at.elapsed())
                    .max(std::time::Duration::from_millis(1))
            })
            .min();
        self.close_timer = close.is_some();
        match (scratch, close) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    fn idle_work(&mut self, scene: &Scene) {
        let Some((at, scale, format)) = self.close_due else {
            return;
        };
        if at.elapsed() < CLOSE_LAYER_QUIET {
            return;
        }
        self.close_due = None;
        if let Some(frame) = self.cache.frame.clone()
            && let Some(slide) = SlideContent::closing_from_rest(scene, &frame)
        {
            self.start_background_layer(slide, scene, &frame, scale, format);
        }
    }
    fn prepared_frame(&self) -> Option<std::sync::Arc<crate::tree::Frame>> {
        self.cache.frame.clone()
    }
    fn raster_builds(&self) -> usize {
        self.cache.builds
    }
    fn resource_counts(&self) -> (usize, usize) {
        (
            self.cache
                .frame
                .as_ref()
                .map_or(self.snapshot_layers, |frame| frame.layer_count),
            0,
        )
    }
    fn resume_prepared(&mut self, scene: &Scene, scale: f32) -> Result<()> {
        if self.snapshot_fingerprint.is_none()
            || !scale.is_finite()
            || scale <= 0.
            || scene.opacity != 1.
            || scene.slide.is_some()
            || scene
                .motion
                .as_ref()
                .is_none_or(|motion| !motion.open || motion.reveal)
        {
            return Ok(());
        }
        let Some(frame) = scene
            .prepared
            .get(&scale.to_bits())
            .filter(|frame| frame.scale.to_bits() == scale.to_bits())
            .filter(|frame| prepared_rasters_match_visibility(scene, frame))
            .filter(|frame| frame.items.iter().all(|item| item.image.is_none()))
        else {
            return Ok(());
        };
        let mut resumed = Self::default();
        resumed.cache.prepare(scene, scale)?;
        if !resumed
            .cache
            .frame
            .as_ref()
            .is_some_and(|imported| Arc::ptr_eq(imported, frame))
        {
            return Ok(());
        }
        resumed.opacity_builds = self.opacity_builds;
        resumed.direct_composites = self.direct_composites;
        *self = resumed;
        Ok(())
    }
    fn reusable_scene(&self, scene: &Scene, scale: f32) -> Result<bool> {
        if let Some(fingerprint) = self.worker_fingerprint.as_ref() {
            return fingerprint.matches_content(scene, scale);
        }
        if let Some(fingerprint) = self.snapshot_fingerprint.as_ref() {
            return fingerprint.matches_snapshot(scene, scale);
        }
        Ok(false)
    }
    fn prepare_on_ui(&mut self, scene: &Scene, scale: f32) -> Result<()> {
        self.slide_key = None;
        let motion = scene.motion.as_ref().filter(|motion| motion.reveal);
        let native_images = scene
            .prepared
            .get(&scale.to_bits())
            .is_some_and(|frame| frame.items.iter().any(|item| item.image.is_some()));
        if motion.is_some_and(|motion| !motion.open || motion.progress < 1.) && !native_images {
            // Dense CPU scenes already have their source assets. Prepare the
            // reveal pose directly instead of flattening a second worker snapshot.
            self.cpu_preparation = None;
            self.prepare(scene, scale)?;
            self.opaque_composition = OpaqueComposition::Direct;
            return Ok(());
        }
        if self.reusable_scene(scene, scale)? {
            // Worker-prepared content is reused across a reveal; each frame only
            // derives its pose (clip and growing edge) from the retained frame.
            if self.worker_fingerprint.is_some()
                && let Some(motion) = scene.motion.as_ref().filter(|motion| motion.reveal)
            {
                self.opaque_composition = if !motion.open || motion.progress < 1. {
                    OpaqueComposition::Direct
                } else {
                    OpaqueComposition::Cached
                };
                return self.cache.prepare(scene, scale);
            }
            return Ok(());
        }
        // B0396: changed content with a matching dense worker frame leaves snapshot mode.
        self.resume_prepared(scene, scale)?;
        let dense = self.snapshot_fingerprint.is_none()
            && scene.prepared.get(&scale.to_bits()).is_some_and(|frame| {
                prepared_rasters_match_visibility(scene, frame)
                    && frame.items.iter().all(|item| item.image.is_none())
            })
            && !scene.motion.as_ref().is_some_and(|motion| {
                motion.reveal
                    && motion.progress < 1.
                    && motion
                        .parts
                        .iter()
                        .any(|(_, primitive)| matches!(primitive, Primitive::Image { .. }))
            });
        if dense {
            return self.prepare(scene, scale);
        }
        if self.snapshot_fingerprint.is_none()
            && self.worker_fingerprint.is_none()
            && !scene
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Image { .. }))
        {
            return self.prepare(scene, scale);
        }
        if self.cpu_preparation.as_ref().is_none_or(|request| {
            !request
                .fingerprint
                .matches_content(scene, scale)
                .unwrap_or(false)
        }) {
            self.cpu_preparation = Some(Arc::new(CpuPreparation {
                scene: scene.clone(),
                scale,
                fingerprint: SnapshotFingerprint::new(scene, scale)?,
                queued: Default::default(),
                result: Default::default(),
            }));
        }
        let request = self.cpu_preparation.as_ref().unwrap().clone();
        let ready = {
            let mut result = request
                .result
                .lock()
                .map_err(|_| "CPU preparation poisoned")?;
            match result.as_ref() {
                Some(Err(error)) => return Err(Box::new(ResourcePreparationFailed(error.clone()))),
                Some(Ok(_)) => result.take(),
                None => None,
            }
        };
        if let Some(Ok(prepared)) = ready {
            let mut renderer = prepared.accept()?;
            if renderer.snapshot_fingerprint.is_none() {
                // Reveal and denied-snapshot fallbacks retain the worker frame;
                // reuse it rather than queueing a second preparation per draw.
                renderer.worker_fingerprint = Some(SnapshotFingerprint::new(scene, scale)?);
            }
            if let Some(motion) = scene.motion.as_ref().filter(|motion| motion.reveal) {
                // Reveals animate the prepared frame instead of a frozen composite.
                renderer.snapshot_fingerprint = None;
                renderer.opaque_composition = if !motion.open || motion.progress < 1. {
                    OpaqueComposition::Direct
                } else {
                    OpaqueComposition::Cached
                };
                // The worker's flattened content is the open-state base. Derive
                // this first reveal pose before the first buffer can be committed.
                renderer.cache.prepare(scene, scale)?;
            }
            *self = renderer;
            return Ok(());
        }
        Err(Box::new(CpuResourcesPending { request }))
    }
    fn prepare(&mut self, scene: &Scene, scale: f32) -> Result<()> {
        self.slide_key = None;
        if let Some(snapshot) = &self.snapshot_fingerprint {
            if snapshot.matches_snapshot(scene, scale)? {
                return Ok(());
            }

            // Build replacement content off to the side. A failed reprepare
            // keeps the last accepted sparse snapshot available for paint.
            let fingerprint = (!scene.motion.as_ref().is_some_and(|motion| motion.reveal))
                .then(|| SnapshotFingerprint::new(scene, scale))
                .transpose()?;
            let mut replacement = Self::with_opaque_composition(OpaqueComposition::Cached);
            replacement.keep_hidden_group = self.keep_hidden_group;
            replacement.sparse_snapshot = self.sparse_snapshot;
            replacement.opacity_builds = self.opacity_builds;
            replacement.direct_composites = self.direct_composites;
            replacement.cache.prepare(scene, scale)?;
            replacement.cache_content(scene)?;
            if let Some(fingerprint) = fingerprint {
                replacement.snapshot_layers = replacement
                    .cache
                    .frame
                    .as_ref()
                    .map_or(0, |frame| frame.layer_count);
                replacement.cache.release_pixel_storage();
                replacement.snapshot_fingerprint = Some(fingerprint);
            }
            *self = replacement;
            return Ok(());
        }
        self.cache.prepare(scene, scale)
    }
    fn render(&mut self, scene: &Scene, target: ShmTarget<'_>, damage: Damage) -> Result<()> {
        if damage
            .x
            .checked_add(damage.w)
            .is_none_or(|x| x > target.width)
            || damage
                .y
                .checked_add(damage.h)
                .is_none_or(|y| y > target.height)
        {
            return Err("damage outside SHM".into());
        }
        self.composites = false;
        // Every path but a shifted direct paint drops the plane copy (B0442: a slide, the slide copy).
        let (copy, slide_copy) = (self.plane_copy.take(), self.slide_copy.take());
        let frozen_snapshot = self.snapshot_fingerprint.is_some();
        let frame = if frozen_snapshot {
            None
        } else {
            Some(self.cache.frame.clone().ok_or("unprepared layer tree")?)
        };
        let cached_opaque = match self.opaque_composition {
            OpaqueComposition::Auto => false,
            OpaqueComposition::Direct => false,
            OpaqueComposition::Cached => true,
        };
        if !frozen_snapshot && scene.opacity >= 1. && !cached_opaque {
            self.direct_composites += 1;
            self.flattened = None;
            self.group_charge = None;
            let frame = frame.expect("non-snapshot frame checked");
            if let Some(slide) = SlideContent::of(scene, &frame) {
                self.close_due = None;
                return self.paint_slide(scene, &frame, &slide, target, damage, slide_copy);
            }
            self.end_slide_steps();
            self.slide_layer = None;
            self.slide_damage = None;
            self.close_due = None;
            if let Some(slide) = SlideContent::closing_from_rest(scene, &frame) {
                if scene.motion.as_ref().is_some_and(|m| m.open) {
                    self.close_due = Some((std::time::Instant::now(), target.scale, target.format));
                } else {
                    // B0383: the close's first frame (progress 1, not yet a slide) flattens the layer
                    // in the background for frame 1, which a panel that never rests has not built.
                    self.start_background_layer(slide, scene, &frame, target.scale, target.format);
                }
            }
            let mut target = target;
            // Shift ranges index scene primitives; the settled picture has none applied.
            self.composites = frame.items.len() == scene.primitives.len();
            let shifted =
                self.composites && self.shifts_key == frame.key && !self.shifts.is_empty();
            if self.settled.is_some()
                && !shifted
                && self.repair_from_settled(&frame, scene.offset, &mut target, damage)
            {
                return Ok(());
            }
            if shifted {
                return self.paint_shifted(scene, &frame, target, damage, copy);
            }
            self.end_plane_steps();
            return paint_items(
                &frame.items,
                scene.offset,
                target,
                damage,
                &mut self.repair_scratch,
                &[],
            );
        }
        self.end_slide_steps();
        self.close_due = None;
        // B0569: a non-fade opening is hidden while its progress is at most 0.001
        // (`Motion::opacity`), so such a step is the hold too: it keeps or repairs the hold's layer
        // and paints no group.
        let opening = scene.motion.as_ref().is_some_and(|m| m.open && !m.fade);
        let held = frame
            .as_ref()
            .filter(|_| scene.opacity <= 0.001 && opening)
            .and_then(|frame| SlideContent::of(scene, frame).map(|slide| (frame, slide)));
        if held.is_none() {
            self.slide_layer = None;
            self.slide_damage = None;
        }
        if scene.opacity <= 0. || held.is_some() {
            if !frozen_snapshot && scene.motion.as_ref().is_some_and(|m| m.fade && m.open) {
                // The held first pose of an opening: flatten now so the first moving frame only blits.
                self.cache_content(scene)?;
            } else if let Some((frame, slide)) = held {
                // A plain reveal's held first pose (B0312): flatten the content layer now, not on frame 1.
                let (scale, format) = (target.scale, target.format);
                self.ensure_slide_layer(scene, frame, &slide, scale, format)?;
            } else if !self.keep_hidden_group {
                self.flattened = None;
                self.group_charge = None;
            }
            let ShmTarget { bytes, width, .. } = target;
            for y in damage.y..damage.y + damage.h {
                let i = (y * width + damage.x) as usize * 4;
                bytes[i..i + damage.w as usize * 4].fill(0);
            }
            return Ok(());
        }
        // Group opacity preserves previous semantics; compose cached local rasters,
        // never reload fonts or re-bake glyphs for an animated pose.
        if !frozen_snapshot {
            self.cache_content(scene)?;
        }
        let (_, _, pixels) = self.flattened.as_ref().ok_or("opacity group missing")?;
        let ShmTarget {
            bytes,
            width,
            height,
            scale,
            format,
        } = target;
        let origin = (
            ((scene.offset.0 + scene.bounds.x) * scale).round() as i32,
            ((scene.offset.1 + scene.bounds.y) * scale).round() as i32,
        );
        match pixels {
            FlattenedPixels::Dense(pixels) => blit_with_opacity(
                bytes,
                (width, height),
                damage,
                pixels.as_ref(),
                origin,
                scene.opacity.clamp(0., 1.),
                format == PixelFormat::Bgra,
            ),
            FlattenedPixels::Sparse(pixels) => pixels.blit(
                bytes,
                (width, height),
                damage,
                origin,
                scene.opacity.clamp(0., 1.),
                format == PixelFormat::Bgra,
            ),
        }
        Ok(())
    }
}

/// Store exact repeated pixels compactly, including transparent and dimmer borders.
fn compress_rows(pixels: Pixmap) -> FlattenedPixels {
    let (width, height) = (pixels.width(), pixels.height());
    // Compression is an optional CPU snapshot optimization. A 4K-sized view
    // fits the bound; larger surfaces stay dense to keep the worker scan bounded.
    const MAX_COMPRESSION_PIXELS: u64 = 8 * 1024 * 1024;
    if u64::from(width) * u64::from(height) > MAX_COMPRESSION_PIXELS {
        return FlattenedPixels::Dense(pixels);
    }
    let mut rows = Vec::with_capacity(height as usize + 1);
    let mut words = Vec::new();
    for y in 0..height as usize {
        rows.push(words.len());
        let row = &pixels.data()[y * width as usize * 4..(y + 1) * width as usize * 4];
        let pixel = |x: usize| u32::from_ne_bytes(row[x * 4..x * 4 + 4].try_into().unwrap());
        let mut x = 0;
        while x < width as usize {
            let mut run = 1;
            while x + run < width as usize && pixel(x + run) == pixel(x) {
                run += 1;
            }
            if run >= 3 {
                words.extend([0x8000_0000 | run as u32, pixel(x)]);
                x += run;
            } else {
                let start = x;
                x += run;
                while x < width as usize {
                    let mut next = 1;
                    while x + next < width as usize && pixel(x + next) == pixel(x) {
                        next += 1;
                    }
                    if next >= 3 {
                        break;
                    }
                    x += next;
                }
                words.push((x - start) as u32);
                words.extend((start..x).map(pixel));
            }
        }
    }
    rows.push(words.len());
    rows.shrink_to_fit();
    words.shrink_to_fit();
    let sparse = SparsePixels {
        width,
        height,
        rows,
        words,
    };
    if sparse.bytes() >= pixels.data().len() {
        FlattenedPixels::Dense(pixels)
    } else {
        FlattenedPixels::Sparse(sparse)
    }
}
impl SparsePixels {
    fn bytes(&self) -> usize {
        self.words.capacity() * 4
            + self.rows.capacity() * std::mem::size_of::<usize>()
            + std::mem::size_of::<Self>()
    }
    fn blit(
        &self,
        bytes: &mut [u8],
        size: (u32, u32),
        damage: Damage,
        origin: (i32, i32),
        opacity: f32,
        swap_red_blue: bool,
    ) {
        let (width, height) = size;
        let alpha = u32::from((opacity * 255.).round() as u8);
        let scale = |v: u8| (((u32::from(v) * alpha + 128) * 257) >> 16) as u8;
        for y in damage.y.min(height)..(damage.y + damage.h).min(height) {
            let x0 = damage.x.min(width) as i64;
            let x1 = (damage.x + damage.w).min(width) as i64;
            let out = &mut bytes[(y as usize * width as usize + x0 as usize) * 4
                ..(y as usize * width as usize + x1 as usize) * 4];
            out.fill(0);
            let sy = i64::from(y) - i64::from(origin.1);
            if sy < 0 || sy >= i64::from(self.height) {
                continue;
            }
            let sx0 = x0.max(i64::from(origin.0)).max(0) - i64::from(origin.0);
            let sx1 = x1
                .min(i64::from(origin.0) + i64::from(self.width))
                .min(i64::from(width))
                - i64::from(origin.0);
            let (mut x, mut index) = (0_i64, self.rows[sy as usize]);
            while index < self.rows[sy as usize + 1] {
                let command = self.words[index];
                index += 1;
                let repeat = command & 0x8000_0000 != 0;
                let len = (command & 0x7fff_ffff) as i64;
                let start = x.max(sx0);
                let end = (x + len).min(sx1);
                if start < end {
                    if repeat {
                        let [r, g, b, a] = self.words[index].to_ne_bytes();
                        let color = [
                            if swap_red_blue { scale(b) } else { scale(r) },
                            scale(g),
                            if swap_red_blue { scale(r) } else { scale(b) },
                            scale(a),
                        ];
                        let from = (y as usize * width as usize
                            + (i64::from(origin.0) + start) as usize)
                            * 4;
                        let to = from + (end - start) as usize * 4;
                        bytes[from..to].as_chunks_mut::<4>().0.fill(color);
                    } else {
                        for sx in start..end {
                            let [r, g, b, a] = self.words[index + (sx - x) as usize].to_ne_bytes();
                            let dst = (y as usize * width as usize
                                + (i64::from(origin.0) + sx) as usize)
                                * 4;
                            bytes[dst..dst + 4].copy_from_slice(&[
                                if swap_red_blue { scale(b) } else { scale(r) },
                                scale(g),
                                if swap_red_blue { scale(r) } else { scale(b) },
                                scale(a),
                            ]);
                        }
                    }
                }
                if repeat {
                    index += 1;
                } else {
                    index += len as usize;
                }
                x += len;
            }
        }
    }
}
/// Write premultiplied pixels into cleared damage, with opacity and optional BGRA swap.
fn blit_with_opacity(
    bytes: &mut [u8],
    (width, height): (u32, u32),
    damage: Damage,
    pixels: tiny_skia::PixmapRef<'_>,
    (dx, dy): (i32, i32),
    opacity: f32,
    swap_red_blue: bool,
) {
    let alpha = u32::from((opacity * 255.).round() as u8);
    let (src_w, src_h) = (pixels.width() as i64, pixels.height() as i64);
    let src = pixels.data();
    for y in damage.y.min(height)..(damage.y + damage.h).min(height) {
        let row = y as usize * width as usize;
        let x0 = damage.x.min(width) as usize;
        let x1 = (damage.x + damage.w).min(width) as usize;
        let out = &mut bytes[(row + x0) * 4..(row + x1) * 4];
        let sy = i64::from(y) - i64::from(dy);
        // Source columns covering target columns x0..x1.
        let first = (i64::from(dx) - x0 as i64).clamp(0, (x1 - x0) as i64) as usize;
        let last =
            (i64::from(dx) + src_w - x0 as i64).clamp(first as i64, (x1 - x0) as i64) as usize;
        if sy < 0 || sy >= src_h || first == last {
            out.fill(0);
            continue;
        }
        out[..first * 4].fill(0);
        out[last * 4..].fill(0);
        let from = ((sy * src_w + (x0 + first) as i64 - i64::from(dx)) * 4) as usize;
        let source = &src[from..from + (last - first) * 4];
        for (d, s) in out[first * 4..last * 4]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(source.as_chunks::<4>().0)
        {
            let scale = |v: u8| (((u32::from(v) * alpha + 128) * 257) >> 16) as u8;
            let (r, b) = (scale(s[0]), scale(s[2]));
            d[0] = if swap_red_blue { b } else { r };
            d[1] = scale(s[1]);
            d[2] = if swap_red_blue { r } else { b };
            d[3] = scale(s[3]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn integer_blend_matches_the_float_source_over_exactly() {
        // B0202: every (alpha, source channel, destination channel) against the float formula,
        // and a mixed row (opaque, clear and partial runs, unaligned lengths).
        for alpha in 1..255u8 {
            for s in 0..=255u8 {
                let source: Vec<u8> = (0..=255u8).flat_map(|_| [s, s, s, alpha]).collect();
                let mut target: Vec<u8> = (0..=255u8).flat_map(|d| [d, d, d, d]).collect();
                blend_row(&source, &mut target);
                let inverse = 1. - f32::from(alpha) / 255.;
                for d in 0..=255u8 {
                    let expected = (f32::from(d) * inverse + f32::from(s) + 0.5) as u8;
                    let expected_alpha = (f32::from(d) * inverse + f32::from(alpha) + 0.5) as u8;
                    let got = &target[d as usize * 4..d as usize * 4 + 4];
                    assert_eq!(
                        got,
                        [expected, expected, expected, expected_alpha],
                        "a={alpha} s={s} d={d}"
                    );
                }
            }
        }
        let alphas = [
            255, 255, 0, 0, 0, 7, 255, 128, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 3,
        ];
        let source: Vec<u8> = alphas.iter().flat_map(|&a| [a / 2, a / 3, a, a]).collect();
        let mut target = vec![90u8; source.len()];
        blend_row(&source, &mut target);
        for (k, &a) in alphas.iter().enumerate() {
            let inverse = 1. - f32::from(a) / 255.;
            let want: Vec<u8> = [a / 2, a / 3, a, a]
                .iter()
                .map(|&c| (90. * inverse + f32::from(c) + 0.5) as u8)
                .collect();
            assert_eq!(&target[k * 4..k * 4 + 4], &want[..], "pixel {k}");
        }
    }
    #[test]
    fn cpu_snapshot_freezes_after_native_budget_is_released() {
        let scene = scene();
        let mut cache = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        cache.prepare(&scene, 1.).unwrap();
        let mut scene = scene;
        scene
            .prepared
            .insert(1_f32.to_bits(), cache.frame.as_ref().unwrap().clone());

        let prepared = TreeCpuRenderer::prepare_snapshot(&scene, 1.).unwrap();
        let budget = prepared.native_budget.as_ref().unwrap().clone();
        let remaining = 40 * bead_core::cache::MIB - budget.used();
        let gpu = budget.reserve(remaining).unwrap();
        let renderer = prepared
            .accept()
            .expect("optional flattened snapshot must fall back to CPU layers");
        assert!(renderer.flattened.is_none());
        assert!(renderer.group_charge.is_none());
        assert!(renderer.cache.frame.is_some());
        assert!(renderer.snapshot_fingerprint.is_none());
        drop(gpu);
        let after_release = TreeCpuRenderer::prepare_snapshot(&scene, 1.)
            .unwrap()
            .accept()
            .unwrap();
        assert!(after_release.flattened.is_some());
        assert!(after_release.group_charge.is_some());
        assert!(after_release.snapshot_fingerprint.is_some());
    }

    #[test]
    fn ui_cpu_prepare_reuses_frame_after_snapshot_budget_fallback() {
        let mut scene = scene();
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.).unwrap();
        scene
            .prepared
            .insert(1_f32.to_bits(), worker.frame.as_ref().unwrap().clone());
        let budget = scene
            .prepared
            .get(&1_f32.to_bits())
            .unwrap()
            .native_resource_budget
            .as_ref()
            .unwrap()
            .clone();

        let mut renderer = TreeCpuRenderer::default();
        let pending = renderer.prepare_on_ui(&scene, 1.).unwrap_err();
        let request = pending
            .downcast_ref::<CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        assert!(request.mark_requested());
        request.prepare().unwrap();

        let remaining = 40 * bead_core::cache::MIB - budget.used();
        let _fill = budget.reserve(remaining).unwrap();
        renderer.prepare_on_ui(&scene, 1.).unwrap();
        assert!(renderer.flattened.is_none());
        assert!(renderer.cache.frame.is_some());
        assert!(renderer.snapshot_fingerprint.is_none());
        assert!(renderer.worker_fingerprint.is_some());

        renderer.prepare_on_ui(&scene, 1.).unwrap();
        assert_snapshot_pixels_match_reference(&mut renderer, &scene, 1.);
    }

    #[test]
    fn raster_blend_matches_the_masked_pixmap_composite() {
        let mut source = Pixmap::new(24, 12).unwrap();
        for (i, px) in source
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let a = match i % 5 {
                0 => 0,
                1 => 255,
                _ => (i * 29 % 256) as u8,
            };
            *px = [
                (i * 5 % 256) as u8 % a.max(1),
                (i * 3 % 256) as u8 % a.max(1),
                (i % 256) as u8 % a.max(1),
                a,
            ];
        }
        let budget = bead_core::cache::Budget::new("blend-test", 1 << 20);
        let raster = Raster {
            pixels: Arc::new(source.clone()),
            origin: (0, 0),
            key: 1,
            base_key: None,
            changed: Damage::full(24, 12),
            stretch: None,
            _charge: budget.reserve(source.data().len()).unwrap(),
        };
        let (width, rows) = (40u32, 20u32);
        let clip = Damage {
            x: 6,
            y: 3,
            w: 15,
            h: 7,
        };
        let (dx, dy) = (4i64, 2i64);
        let background: Vec<u8> = (0..width * rows * 4)
            .map(|i| (i * 11 % 251) as u8)
            .collect();
        let mut expected = background.clone();
        let mut mask = Mask::new(width, rows).unwrap();
        for y in clip.y..clip.y + clip.h {
            let i = (y * width + clip.x) as usize;
            mask.data_mut()[i..i + clip.w as usize].fill(255);
        }
        PixmapMut::from_bytes(&mut expected, width, rows)
            .unwrap()
            .draw_pixmap(
                dx as i32,
                dy as i32,
                source.as_ref(),
                &PixmapPaint::default(),
                Transform::identity(),
                Some(&mask),
            );
        let mut actual = background;
        blend_over(
            &mut actual,
            width,
            0,
            clip,
            &raster,
            (dx, dy),
            1.,
            (24, 12),
            None,
        );
        let worst = expected
            .iter()
            .zip(&actual)
            .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
            .max()
            .unwrap();
        assert_eq!(worst, 0, "blend differs from tiny-skia");
    }
    #[test]
    fn row_runs_blend_the_same_pixels_as_the_scan() {
        // B0576: row runs (built across columns 20-120, mixed outside them) blend the scan's
        // pixels at any opacity as clips grow past them and the raster moves; a second pass over
        // the unchanged raster scans no row. B0584: their partial runs need no scan to blend.
        let (sw, sh) = (160u32, 8u32);
        let mut source = Pixmap::new(sw, sh).unwrap();
        for (i, px) in source
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let (x, c) = (i % sw as usize, (i * 37 % 256) as u8);
            let a: u8 = match i / sw as usize {
                0 => 255,
                1 => 0,
                2 => 90 + (x % 7) as u8,
                3 if x < 40 => 255,
                3 if x < 80 => 0,
                3 if x < 90 => 140,
                3 if x < 110 => 255,
                3 => 0,
                4 => [0, 255][x % 2],
                5 => [255, 0][x / 32 % 2],
                6 if (10..41).contains(&x) || (60..93).contains(&x) => 255,
                6 => 200,
                _ => [255, 0][usize::from(x % 40 == 39)],
            };
            *px = [c.min(a), (c / 2).min(a), (c / 3).min(a), a];
        }
        let budget = bead_core::cache::Budget::new("row-runs-test", 1 << 20);
        let raster = Raster {
            pixels: Arc::new(source.clone()),
            origin: (0, 0),
            key: 1,
            base_key: None,
            changed: Damage::full(sw, sh),
            stretch: None,
            _charge: budget.reserve(source.data().len()).unwrap(),
        };
        let (width, rows) = (200u32, 12u32);
        let background: Vec<u8> = (0..width * rows * 4)
            .map(|i| (i * 11 % 251) as u8)
            .collect();
        let blend = |at, clip, o, runs: Option<(&mut RowRuns, (usize, usize))>| {
            let mut b = background.clone();
            blend_over(&mut b, width, 0, clip, &raster, at, o, (sw, sh), runs);
            b
        };
        let d = |x, y, w, h| Damage { x, y, w, h };
        // A clip, one inside it, the whole raster past the built columns, a 9 px band, a move.
        let passes = [
            ((17, 2), d(37, 2, 100, 8)),
            ((17, 2), d(67, 3, 40, 6)),
            ((17, 2), d(17, 2, 160, 8)),
            ((17, 2), d(117, 2, 9, 8)),
            ((5, 3), d(30, 3, 120, 8)),
        ];
        let mut runs = RowRuns::default();
        for round in 0..2 {
            let before = ROW_SCANS.get();
            for (at, clip) in passes {
                for opacity in [1., 0.6, 0.] {
                    let tabled = blend(at, clip, opacity, Some((&mut runs, (20, 120))));
                    let scanned = blend(at, clip, opacity, None);
                    assert!(tabled == scanned, "{clip:?} at {opacity}");
                }
            }
            assert_eq!(ROW_SCANS.get() - before, [8, 0][round], "round {round}");
        }
        // B0584: split exactly (3: partial) where that stays in bound.
        let row3 = [
            (20, 2),
            (40, 1),
            (80, 0),
            (90, 3),
            (110, 1),
            (120, 0),
            (160, 2),
        ];
        let row5 = [(20, 2), (32, 1), (64, 0), (96, 1), (120, 0), (160, 2)];
        assert_eq!(runs.0[3], row3);
        assert_eq!(runs.0[4], [(160, 2)], "alternating: one mixed run");
        assert_eq!(runs.0[5], row5);
        let bound = 2 * sw as usize / RUN_MIN + 3;
        assert!(runs.0.iter().all(|row| row.len() <= bound));
    }
    #[test]
    fn opacity_blit_matches_the_masked_pixmap_composite_and_swaps_channels() {
        let mut source = Pixmap::new(20, 10).unwrap();
        for (i, px) in source
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let a = (i * 13 % 256) as u8;
            *px = [
                (i as u8).min(a),
                (i * 7 % 256) as u8 % a.max(1),
                (i * 3 % 256) as u8 % a.max(1),
                a,
            ];
        }
        let (width, height) = (40, 30);
        let damage = Damage {
            x: 3,
            y: 4,
            w: 30,
            h: 20,
        };
        let origin = (8, 9);
        for opacity in [0.25, 0.5, 1.0] {
            let mut expected = vec![0xAA_u8; (width * height * 4) as usize];
            let mut mask = Mask::new(width, height).unwrap();
            for y in damage.y..damage.y + damage.h {
                let i = (y * width + damage.x) as usize;
                mask.data_mut()[i..i + damage.w as usize].fill(255);
                expected[i * 4..(i + damage.w as usize) * 4].fill(0);
            }
            PixmapMut::from_bytes(&mut expected, width, height)
                .unwrap()
                .draw_pixmap(
                    origin.0,
                    origin.1,
                    source.as_ref(),
                    &PixmapPaint {
                        opacity,
                        ..Default::default()
                    },
                    Transform::identity(),
                    Some(&mask),
                );
            let mut rgba = vec![0xAA_u8; (width * height * 4) as usize];
            blit_with_opacity(
                &mut rgba,
                (width, height),
                damage,
                source.as_ref(),
                origin,
                opacity,
                false,
            );
            let mut bgra = vec![0xAA_u8; (width * height * 4) as usize];
            blit_with_opacity(
                &mut bgra,
                (width, height),
                damage,
                source.as_ref(),
                origin,
                opacity,
                true,
            );
            for ((e, r), b) in expected
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgba.as_chunks::<4>().0)
                .zip(bgra.as_chunks::<4>().0)
            {
                for c in 0..4 {
                    assert!(
                        e[c].abs_diff(r[c]) <= 2,
                        "opacity {opacity}: {e:?} vs {r:?}"
                    );
                }
                assert_eq!([r[0], r[1], r[2], r[3]], [b[2], b[1], b[0], b[3]]);
            }
        }
    }
    #[test]
    fn unclipped_arc_remains_visible_without_a_damage_mask() {
        let mut scene = scene();
        scene.layers.clear();
        scene.primitives = vec![Primitive::Arc {
            rect: Rect::new(0., 0., 24., 24.),
            start_angle: 0.,
            sweep_angle: 270.,
            stroke_width: 4.,
            color: [255, 255, 255, 255],
            round_caps: true,
        }];
        let mut renderer = TreeCpuRenderer::default();
        renderer.prepare(&scene, 1.).unwrap();
        let mut bytes = vec![0; 24 * 24 * 4];
        renderer
            .render(
                &scene,
                ShmTarget {
                    bytes: &mut bytes,
                    width: 24,
                    height: 24,
                    scale: 1.,
                    format: PixelFormat::Rgba,
                },
                Damage::full(24, 24),
            )
            .unwrap();
        assert!(bytes.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0));
    }

    #[test]
    fn repair_scratch_is_region_sized_reused_capped_and_released_when_idle() {
        let mut scratch = RepairScratch::default();
        let now = std::time::Instant::now();
        let pointer = {
            let (p, _) = scratch.obtain(60, 40).unwrap();
            p.data().as_ptr()
        };
        let bytes = scratch.charge.as_ref().unwrap().bytes();
        assert_eq!(bytes, 60 * 40 * 5);
        assert_eq!(scratch.obtain(40, 20).unwrap().0.data().as_ptr(), pointer);
        assert_eq!(scratch.charge.as_ref().unwrap().bytes(), bytes);
        scratch.used = Some(now);
        scratch.timer = true;
        assert_eq!(
            scratch.trim_idle(now + std::time::Duration::from_millis(499)),
            Some(std::time::Duration::from_millis(1))
        );
        assert_eq!(scratch.trim_idle(now + RepairScratch::IDLE), None);
        assert!(
            scratch.pixels.is_none()
                && scratch.mask.is_none()
                && scratch.charge.is_none()
                && !scratch.timer
        );
        assert!(scratch.obtain(4096, 4096).is_err());
        assert!(scratch.pixels.is_none() && scratch.mask.is_none());
    }

    #[test]
    fn fullscreen_translucent_repair_matches_full_canvas_with_bounded_mask() {
        let (width, height, scale) = (2880, 1800, 1.5_f32);
        let mut scene = scene();
        scene.width = 1920.;
        scene.bounds = Rect::new(0., 0., 1920., 1200.);
        scene.layers.clear();
        scene.asset_data.clear();
        scene.primitives = vec![
            Primitive::Rounded {
                rect: Rect::new(0., 0., 1920., 1200.),
                radius: 12.,
                fill: [25, 40, 70, 112],
                border: None,
                radial: None,
            },
            Primitive::Rounded {
                rect: Rect::new(80., 100., 260., 34.),
                radius: 9999.,
                fill: [210, 40, 70, 220],
                border: Some(([255, 255, 255, 180], 2.)),
                radial: None,
            },
        ];
        let mut cache = TreeCache::default();
        cache.prepare(&scene, scale).unwrap();
        let frame = cache.frame.as_ref().unwrap();
        let damage = Damage {
            x: 3,
            y: 2,
            w: width - 6,
            h: height - 4,
        };
        let full_scratch = width as usize * height as usize * 5;
        let mask_only = width as usize * damage.h as usize;
        assert!(full_scratch > RepairScratch::CAP);
        assert!(mask_only <= RepairScratch::CAP);

        let mut full = vec![0; width as usize * height as usize * 4];
        paint(
            frame,
            (0., 0.),
            ShmTarget {
                bytes: &mut full,
                width,
                height,
                scale,
                format: PixelFormat::Rgba,
            },
            Damage::full(width, height),
        )
        .unwrap();
        let outside = [17_u8, 29, 41, 233];
        let mut partial = outside.repeat(width as usize * height as usize);
        let mut scratch = RepairScratch::default();
        paint_with_scratch(
            frame,
            (0., 0.),
            ShmTarget {
                bytes: &mut partial,
                width,
                height,
                scale,
                format: PixelFormat::Rgba,
            },
            damage,
            &mut scratch,
        )
        .unwrap();
        for y in 0..height {
            for x in 0..width {
                let at = ((y * width + x) * 4) as usize;
                let inside = x >= damage.x
                    && x < damage.x + damage.w
                    && y >= damage.y
                    && y < damage.y + damage.h;
                if inside {
                    assert_eq!(
                        &partial[at..at + 4],
                        &full[at..at + 4],
                        "partial pixel differs at ({x},{y})"
                    );
                } else {
                    assert_eq!(
                        &partial[at..at + 4],
                        &outside,
                        "pixels outside damage must remain untouched"
                    );
                }
            }
        }
        assert!(
            scratch
                .charge
                .as_ref()
                .is_some_and(|charge| charge.bytes() < bead_core::cache::MIB)
        );
        let used = scratch.used.unwrap();
        assert_eq!(scratch.trim_idle(used + RepairScratch::IDLE), None);
        assert!(scratch.pixels.is_none() && scratch.mask.is_none() && scratch.charge.is_none());
    }

    #[test]
    fn trimmed_ink_preserves_fractional_pose_clips_alpha_and_partial_damage() {
        let mut original = Pixmap::new(30, 18).unwrap();
        for y in 3..11 {
            for x in 5..17 {
                original.pixels_mut()[y * 30 + x] =
                    tiny_skia::Color::from_rgba8(40, 180, 90, if x % 3 == 0 { 1 } else { 128 })
                        .premultiply()
                        .to_color_u8();
            }
        }
        let (trimmed, origin) = trim_text(original.clone()).unwrap();
        assert_eq!(origin, (5, 3));
        assert_eq!((trimmed.width(), trimmed.height()), (12, 8));
        assert!(trimmed.data().len() < original.data().len() / 4);
        let (empty, empty_origin) = trim_text(Pixmap::new(30, 18).unwrap()).unwrap();
        assert_eq!(
            (empty.width(), empty.height(), empty_origin),
            (1, 1, (0, 0))
        );
        assert!(empty.data().iter().all(|byte| *byte == 0));
        let budget = bead_core::cache::Budget::new("trimmed-text-test", 65536);
        for scale in [1., 1.25, 1.5] {
            for offset in [(0., 0.), (0.3333, -0.5), (-0.6667, 0.25)] {
                for background in [false, true] {
                    let frame = |pixels: &Pixmap, origin| {
                        let mut items = Vec::new();
                        if background {
                            items.push(Item {
                                image: None,
                                id: "background".into(),
                                primitive: Primitive::Rounded {
                                    rect: Rect::new(0., 0., 48., 40.),
                                    radius: 0.,
                                    fill: [20, 30, 40, 255],
                                    border: None,
                                    radial: None,
                                },
                                clip: None,
                                raster: None,
                            });
                        }
                        items.push(Item {
                            image: None,
                            id: "text".into(),
                            primitive: Primitive::Text {
                                rect: Rect::new(2.25, 3.75, 30., 18.),
                                text: "fixture".into(),
                                family: "unused".into(),
                                size: 12.,
                                color: [40, 180, 90, 128],
                                weight: 400,
                                align: Some(crate::TextAlign::Left),
                                shadow: None,
                                features: Vec::new(),
                            },
                            clip: Some(Rect::new(4., 3., 20., 14.)),
                            raster: Some(Arc::new(Raster {
                                pixels: Arc::new(pixels.clone()),
                                origin,
                                key: 1,
                                base_key: None,
                                changed: Damage::full(pixels.width(), pixels.height()),
                                stretch: None,
                                _charge: budget.reserve(pixels.data().len()).unwrap(),
                            })),
                        });
                        Frame {
                            native_resource_budget: None,
                            _assets: Vec::new(),
                            items,
                            scale,
                            key: 1,
                            layer_count: 0,
                            layers: vec![],
                            edges: Vec::new(),
                            _accounting: None,
                        }
                    };
                    let full = frame(&original, (0, 0));
                    let cropped = frame(&trimmed, origin);
                    for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
                        for damage in [
                            Damage::full(48, 40),
                            Damage {
                                x: 7,
                                y: 5,
                                w: 20,
                                h: 16,
                            },
                        ] {
                            let mut a = vec![31; 48 * 40 * 4];
                            let mut b = a.clone();
                            paint(
                                &full,
                                offset,
                                ShmTarget {
                                    bytes: &mut a,
                                    width: 48,
                                    height: 40,
                                    scale,
                                    format,
                                },
                                damage,
                            )
                            .unwrap();
                            paint(
                                &cropped,
                                offset,
                                ShmTarget {
                                    bytes: &mut b,
                                    width: 48,
                                    height: 40,
                                    scale,
                                    format,
                                },
                                damage,
                            )
                            .unwrap();
                            assert!(
                                a == b,
                                "cropped text changed pixels at {scale}/{offset:?}/{background}/{damage:?}"
                            );
                        }
                        let moved = frame(&trimmed, (8, 4));
                        let mut tracker = crate::damage::FrameDamage::default();
                        tracker.update(&cropped, offset, 1., 48, 40).unwrap();
                        let dirty = tracker
                            .update(&moved, offset, 1., 48, 40)
                            .unwrap()
                            .into_iter()
                            .fold(Damage::full(0, 0), Damage::union);
                        let mut repaired = vec![0; 48 * 40 * 4];
                        let mut expected = repaired.clone();
                        for (frame, bytes, damage) in [
                            (&cropped, &mut repaired, Damage::full(48, 40)),
                            (&moved, &mut expected, Damage::full(48, 40)),
                        ] {
                            paint(
                                frame,
                                offset,
                                ShmTarget {
                                    bytes,
                                    width: 48,
                                    height: 40,
                                    scale,
                                    format,
                                },
                                damage,
                            )
                            .unwrap();
                        }
                        paint(
                            &moved,
                            offset,
                            ShmTarget {
                                bytes: &mut repaired,
                                width: 48,
                                height: 40,
                                scale,
                                format,
                            },
                            dirty,
                        )
                        .unwrap();
                        assert!(repaired == expected, "ink-origin change left stale pixels");
                    }
                }
            }
        }
    }
    #[test]
    fn opaque_interior_partial_damage_preserves_edges_and_border() {
        let scene = Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 0,
            asset_data: Default::default(),
            clips: Default::default(),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![],
            width: 20.,
            slide: None,
            offset: (0., 0.),
            bounds: Rect::new(0., 0., 20., 20.),
            primitives: vec![Primitive::Rounded {
                rect: Rect::new(0., 0., 20., 20.),
                radius: 6.,
                fill: [70, 80, 90, 255],
                border: Some(([200, 30, 40, 255], 2.)),
                radial: None,
            }],
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        let mut cache = TreeCache::default();
        cache.prepare(&scene, 1.).unwrap();
        let frame = cache.frame.as_ref().unwrap();
        let mut full = vec![0; 1600];
        paint(
            frame,
            (0., 0.),
            ShmTarget {
                bytes: &mut full,
                width: 20,
                height: 20,
                scale: 1.,
                format: PixelFormat::Rgba,
            },
            Damage::full(20, 20),
        )
        .unwrap();
        for d in [
            Damage {
                x: 8,
                y: 8,
                w: 4,
                h: 4,
            },
            Damage {
                x: 1,
                y: 1,
                w: 5,
                h: 5,
            },
        ] {
            let mut partial = full.clone();
            for y in d.y..d.y + d.h {
                for x in d.x..d.x + d.w {
                    partial[((y * 20 + x) * 4) as usize..((y * 20 + x) * 4 + 4) as usize]
                        .copy_from_slice(&[1, 2, 3, 255]);
                }
            }
            paint(
                frame,
                (0., 0.),
                ShmTarget {
                    bytes: &mut partial,
                    width: 20,
                    height: 20,
                    scale: 1.,
                    format: PixelFormat::Rgba,
                },
                d,
            )
            .unwrap();
            assert_eq!(partial, full, "damage {d:?}");
        }
    }
    #[test]
    fn reused_scissors_preserve_alternating_clips_and_partial_damage() {
        let mut scene = Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 0,
            asset_data: Default::default(),
            clips: Default::default(),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![],
            width: 10.,
            slide: None,
            offset: (0., 0.),
            bounds: Rect::new(0., 0., 10., 6.),
            primitives: vec![],
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        for (color, clip) in [
            ([220, 30, 40, 255], Rect::new(0., 0., 5., 6.)),
            ([250, 250, 250, 128], Rect::new(0., 0., 5., 6.)),
            ([0, 255, 0, 255], Rect::new(0., 0., 10., 3.)),
            ([0, 0, 255, 255], Rect::new(0., 0., 5., 6.)),
            ([255, 255, 0, 0], Rect::new(5., 0., 5., 6.)),
        ] {
            scene.clips.insert(scene.primitives.len(), clip);
            scene.primitives.push(Primitive::Rounded {
                rect: Rect::new(0., 0., 10., 6.),
                radius: 0.,
                fill: color,
                border: None,
                radial: None,
            });
        }
        scene
            .clips
            .insert(scene.primitives.len(), Rect::new(5., 0., 5., 6.));
        scene.primitives.push(Primitive::Rounded {
            rect: Rect::new(8., 4., 2., 2.),
            radius: 0.,
            fill: [0, 255, 255, 255],
            border: None,
            radial: None,
        });
        let mut cache = TreeCache::default();
        cache.prepare(&scene, 1.).unwrap();
        let frame = Arc::get_mut(cache.frame.as_mut().unwrap()).unwrap();
        let mut image = Pixmap::new(10, 6).unwrap();
        image.fill(tiny_skia::Color::from_rgba8(200, 40, 60, 128));
        let charge = bead_core::cache::Budget::new("test-first-raster", 1024)
            .reserve(240)
            .unwrap();
        frame.items.insert(
            0,
            Item {
                image: None,
                id: "seed".into(),
                primitive: Primitive::Rounded {
                    rect: Rect::new(0., 0., 10., 6.),
                    radius: 0.,
                    fill: [0; 4],
                    border: None,
                    radial: None,
                },
                clip: None,
                raster: Some(Arc::new(Raster {
                    pixels: Arc::new(image),
                    origin: (0, 0),
                    key: 0,
                    base_key: None,
                    changed: Damage::full(10, 6),
                    stretch: None,
                    _charge: charge,
                })),
            },
        );
        for damage in [
            Damage::full(10, 6),
            Damage {
                x: 2,
                y: 1,
                w: 7,
                h: 4,
            },
        ] {
            let mut bytes = [77, 66, 55, 255].repeat(60);
            paint(
                frame,
                (0., 0.),
                ShmTarget {
                    bytes: &mut bytes,
                    width: 10,
                    height: 6,
                    scale: 1.,
                    format: PixelFormat::Rgba,
                },
                damage,
            )
            .unwrap();
            for y in 0..6 {
                for x in 0..10 {
                    let expected = if x < damage.x
                        || x >= damage.x + damage.w
                        || y < damage.y
                        || y >= damage.y + damage.h
                    {
                        [77, 66, 55, 255]
                    } else if x < 5 {
                        [0, 0, 255, 255]
                    } else if y < 3 {
                        [0, 255, 0, 255]
                    } else if x >= 8 && y >= 4 {
                        [0, 255, 255, 255]
                    } else {
                        [100, 20, 30, 128]
                    };
                    assert_eq!(
                        &bytes[((y * 10 + x) * 4) as usize..((y * 10 + x) * 4 + 4) as usize],
                        &expected,
                        "pixel {x},{y} damage {damage:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn whole_frame_masked_replacement_fits_after_superseded_gpu_retirement() {
        let _serial = LARGE_RASTER_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut scene = scene();
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.).unwrap();
        let old = worker.frame.clone().unwrap();
        let payload = old.items[0].image.as_ref().unwrap();
        drop(payload.take_upload().unwrap());
        let budget = payload.budget.clone();
        let gpu = payload.budget.reserve(28 * bead_core::cache::MIB).unwrap();
        scene.primitives.clear();
        scene.layers.clear();
        scene.asset_data.clear();
        for index in 0..25 {
            let path = PathBuf::from(format!("thumb-{index}.png"));
            let mut pixels = Pixmap::new(8, 8).unwrap();
            pixels.fill(tiny_skia::Color::from_rgba8(index * 9, 50, 100, 255));
            scene
                .asset_data
                .insert(path.clone(), Arc::from(pixels.encode_png().unwrap()));
            scene.primitives.push(Primitive::Image {
                opacity: 1.,
                rect: Rect::new(
                    (index % 5) as f32 * 512.,
                    (index / 5) as f32 * 432.,
                    512.,
                    432.,
                ),
                path,
                fit: crate::ImageFit::Cover,
                blur: 0.,
                clip_polygon: Some(vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]]),
                bake_size: None,
                radius: 0.,
                tint: None,
            });
        }
        assert!(worker.prepare(&scene, 1.).is_err());
        assert!(Arc::ptr_eq(&old, worker.frame.as_ref().unwrap()));
        drop(gpu); // The accepted compositor buffer is independent of these textures.
        worker.prepare(&scene, 1.).unwrap();
        let frame = worker.frame.as_ref().unwrap();
        let cpu_bytes = frame
            .items
            .iter()
            .map(|item| {
                item.image
                    .as_ref()
                    .unwrap()
                    .upload
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .pixels
                    .data()
                    .len()
            })
            .sum::<usize>();
        assert!(cpu_bytes > 21 * bead_core::cache::MIB);
        let mut textures = Vec::new();
        for item in &frame.items {
            let payload = item.image.as_ref().unwrap();
            let upload = payload.take_upload().unwrap();
            textures.push(
                payload
                    .budget
                    .reserve(upload.pixels.data().len() + 192)
                    .unwrap(),
            );
            assert!(budget.used() <= 40 * bead_core::cache::MIB);
            drop(upload);
        }
        assert!(budget.used() <= 40 * bead_core::cache::MIB);
    }
    #[test]
    fn uhd_cover_uses_smaller_exact_target_and_bounded_decode_scratch() {
        let _serial = LARGE_RASTER_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut scene = scene();
        let mut source = Pixmap::new(3840, 2160).unwrap();
        source.fill(tiny_skia::Color::from_rgba8(20, 40, 80, 255));
        scene
            .asset_data
            .insert("proof.png".into(), Arc::from(source.encode_png().unwrap()));
        drop(source);
        if let Primitive::Image { rect, fit, .. } = &mut scene.primitives[0] {
            *rect = Rect::new(0., 0., 1920., 1080.);
            *fit = crate::ImageFit::Cover;
        }
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.).unwrap();
        let payload = worker.frame.as_ref().unwrap().items[0]
            .image
            .as_ref()
            .unwrap();
        assert!(!payload.native_cover);
        assert_eq!((payload.width, payload.height), (1920, 1080));
        assert_eq!(payload.scratch_budget.used(), 0);
        assert!(payload.budget.used() < 40 * bead_core::cache::MIB);
    }
    #[test]
    fn a_decode_reserves_its_peak_with_a_progressive_jpeg_or_webp() {
        // B0551: a JPEG holds its encoded copy and RGB (a Fill or a cover alike), a progressive
        // scan (SOF2) adds zune-jpeg's coefficients and a WebP its decoder's buffers.
        use image::ImageEncoder;
        let px = 64 * 32;
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .write_image(&[90; 64 * 32 * 3], 64, 32, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert_eq!(decode_scratch(&jpeg).unwrap(), jpeg.len() + 3 * px);
        let sof = jpeg.windows(2).position(|m| m == [0xFF, 0xC0]).unwrap();
        jpeg[sof + 1] = 0xC2;
        assert_eq!(decode_scratch(&jpeg).unwrap(), jpeg.len() + 9 * px);
        // 4:2:0 keeps half the samples (3 bytes a pixel); a fill byte before the marker hides
        // nothing.
        jpeg[sof + 11] = 0x22;
        jpeg.insert(sof, 0xFF);
        assert_eq!(progressive_jpeg(&jpeg), 3);
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .write_image(&[90; 64 * 32 * 4], 64, 32, image::ExtendedColorType::Rgba8)
            .unwrap();
        assert_eq!(decode_scratch(&webp).unwrap(), webp.len() + 11 * px);
    }
    /// B0264: the native cover decode skips the tint, so a tinted cover image is rasterised.
    #[test]
    fn tinted_cover_image_skips_the_native_decode() {
        for (tint, native) in [(None, true), (Some([1, 2, 3, 255]), false)] {
            let mut scene = scene();
            if let Primitive::Image { fit, tint: t, .. } = &mut scene.primitives[0] {
                (*fit, *t) = (crate::ImageFit::Cover, tint);
            }
            let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
            worker.prepare(&scene, 1.).unwrap();
            let items = &worker.frame.as_ref().unwrap().items;
            assert_eq!(items[0].image.as_ref().unwrap().native_cover, native);
        }
    }
    #[test]
    fn ui_cpu_prepare_reuses_exact_snapshot_and_defers_native_or_changed_images() {
        let mut scene = scene();
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.).unwrap();
        scene
            .prepared
            .insert(1.0f32.to_bits(), worker.frame.clone().unwrap());
        let mut renderer = TreeCpuRenderer::default();
        let error = renderer.prepare_on_ui(&scene, 1.).unwrap_err();
        assert!(
            renderer.cache.frame.is_none(),
            "UI never materializes native pixels"
        );
        let request = error
            .downcast_ref::<CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        assert!(request.mark_requested());
        assert!(!request.mark_requested());
        std::thread::scope(|scope| scope.spawn(|| request.prepare().unwrap()).join().unwrap());
        renderer.prepare_on_ui(&scene, 1.).unwrap();
        let builds = renderer.opacity_builds;
        renderer.prepare_on_ui(&scene, 1.).unwrap();
        assert_eq!(
            renderer.opacity_builds, builds,
            "warm exact fingerprint is reused"
        );
        assert!(
            renderer.cache.frame.is_none(),
            "accepted snapshot releases source rasters"
        );
        assert!(
            renderer.snapshot_fingerprint.is_some(),
            "non-reveal content stays frozen"
        );
        assert!(renderer.worker_fingerprint.is_none());
        for (opacity, offset) in [(1., (0., 0.)), (0.45, (1.25, -0.75))] {
            scene.opacity = opacity;
            scene.offset = offset;
            assert_snapshot_pixels_match_reference(&mut renderer, &scene, 1.);
        }
        scene.prepared.clear();
        let mut dense_worker = TreeCache::default();
        dense_worker.prepare(&scene, 1.).unwrap();
        scene
            .prepared
            .insert(1.0f32.to_bits(), dense_worker.frame.clone().unwrap());
        renderer.prepare_on_ui(&scene, 1.).unwrap();
        assert!(
            renderer.cpu_preparation.is_none(),
            "matching frozen snapshot reuses its exact content"
        );
        let accepted = renderer.flattened.as_ref().unwrap().0;
        let mut changed_scene = scene.clone();
        changed_scene.resource_revision += 1;
        let mut changed_source = Pixmap::new(8, 8).unwrap();
        changed_source.fill(tiny_skia::Color::from_rgba8(90, 20, 40, 255));
        changed_scene.asset_data.insert(
            "proof.png".into(),
            Arc::from(changed_source.encode_png().unwrap()),
        );
        let mut dense_worker = TreeCache::default();
        dense_worker.prepare(&changed_scene, 1.).unwrap();
        changed_scene.prepared.clear();
        changed_scene
            .prepared
            .insert(1.0f32.to_bits(), dense_worker.frame.clone().unwrap());
        let pending = renderer.prepare_on_ui(&changed_scene, 1.).unwrap_err();
        let request = pending
            .downcast_ref::<CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        assert_eq!(renderer.flattened.as_ref().unwrap().0, accepted);
        assert!(renderer.snapshot_fingerprint.is_some());
        assert!(request.mark_requested());
        request.prepare().unwrap();
        renderer.prepare_on_ui(&changed_scene, 1.).unwrap();
        assert!(renderer.cache.frame.is_none());
        assert!(renderer.snapshot_fingerprint.is_some());
        assert_snapshot_pixels_match_reference(&mut renderer, &changed_scene, 1.);
        let changed_accepted = renderer.flattened.as_ref().unwrap().0;

        let mut scene = changed_scene;
        scene.prepared.clear();
        // B0545: an invalid asset draws nothing now, so an empty clip polygon is the failure.
        if let Primitive::Image { clip_polygon, .. } = &mut scene.primitives[0] {
            *clip_polygon = Some(Vec::new());
        }
        let error = renderer.prepare_on_ui(&scene, 1.).unwrap_err();
        let request = error
            .downcast_ref::<CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        assert!(request.prepare().is_err());
        assert!(renderer.prepare_on_ui(&scene, 1.).is_err());
        assert_eq!(
            renderer.flattened.as_ref().unwrap().0,
            changed_accepted,
            "failed worker replacement keeps accepted pixels"
        );
    }

    #[test]
    fn stable_snapshot_resumes_only_a_matching_dense_prepared_frame() {
        let mut scene = scene();
        scene.motion = Some(crate::Motion {
            id: "resume-test".into(),
            open: true,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: false,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        let mut worker = TreeCache::default();
        worker.prepare(&scene, 1.).unwrap();
        let prepared = worker.frame.as_ref().unwrap().clone();
        scene.prepared.insert(1_f32.to_bits(), prepared.clone());
        let mut renderer = TreeCpuRenderer::snapshot(&scene, 1.).unwrap();
        assert!(renderer.snapshot_fingerprint.is_some());
        assert!(renderer.cache.frame.is_none());

        let mut no_frame = scene.clone();
        no_frame.resource_revision += 1;
        no_frame.prepared.clear();
        renderer.resume_prepared(&no_frame, 1.).unwrap();
        renderer.resume_prepared(&scene, 1.5).unwrap();
        let mut faded = scene.clone();
        faded.opacity = 0.5;
        renderer.resume_prepared(&faded, 1.).unwrap();
        let mut closing = scene.clone();
        closing.motion.as_mut().unwrap().open = false;
        renderer.resume_prepared(&closing, 1.).unwrap();
        assert!(renderer.snapshot_fingerprint.is_some());
        assert!(renderer.flattened.is_some());
        assert!(renderer.cache.frame.is_none());

        let mut changed_scene = scene.clone();
        changed_scene.resource_revision += 1;
        let mut changed_source = Pixmap::new(8, 8).unwrap();
        changed_source.fill(tiny_skia::Color::from_rgba8(90, 20, 40, 255));
        changed_scene.asset_data.insert(
            "proof.png".into(),
            Arc::from(changed_source.encode_png().unwrap()),
        );
        changed_scene.prepared.clear();
        let mut changed_worker = TreeCache::default();
        changed_worker.prepare(&changed_scene, 1.).unwrap();
        let changed_frame = changed_worker.frame.as_ref().unwrap().clone();
        changed_scene
            .prepared
            .insert(1_f32.to_bits(), changed_frame.clone());
        renderer.resume_prepared(&changed_scene, 1.).unwrap();
        assert!(renderer.snapshot_fingerprint.is_none());
        assert!(renderer.flattened.is_none());
        assert!(Arc::ptr_eq(
            renderer.cache.frame.as_ref().unwrap(),
            &changed_frame
        ));
        assert_snapshot_pixels_match_reference(&mut renderer, &changed_scene, 1.);

        let mut native_scene = scene.clone();
        native_scene.prepared.clear();
        let mut upload_worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        upload_worker.prepare(&native_scene, 1.).unwrap();
        assert!(
            upload_worker
                .frame
                .as_ref()
                .unwrap()
                .items
                .iter()
                .any(|item| item.image.is_some())
        );
        native_scene.prepared.insert(
            1_f32.to_bits(),
            upload_worker.frame.as_ref().unwrap().clone(),
        );
        let mut frozen = TreeCpuRenderer::snapshot(&native_scene, 1.).unwrap();
        frozen.resume_prepared(&native_scene, 1.).unwrap();
        assert!(frozen.snapshot_fingerprint.is_some());
        assert!(frozen.flattened.is_some());
        assert!(frozen.cache.frame.is_none());
    }

    #[test]
    fn ui_cpu_dense_reveal_prepares_the_pose_without_a_flattened_worker_snapshot() {
        let mut scene = scene();
        scene.motion = Some(crate::Motion {
            id: "reveal-test".into(),
            open: true,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 0.2,
            parts: vec![(1, scene.primitives[1].clone())],
            art: None,
            body: None,
            origin: None,
        });
        scene.reveal(0.2);
        let mut expected = TreeCache::default();
        expected.prepare(&scene, 1.).unwrap();
        let expected_key = expected.frame.as_ref().unwrap().key;

        let mut renderer = TreeCpuRenderer::default();
        renderer.prepare_on_ui(&scene, 1.).unwrap();

        assert!(renderer.cpu_preparation.is_none());
        assert_eq!(renderer.opaque_composition, OpaqueComposition::Direct);
        assert_eq!(renderer.cache.frame.as_ref().unwrap().key, expected_key);
    }

    /// A dashboard-sized revealing panel (far edge) with its own blur-10 shadow, open-state, `parts` empty.
    fn edge_shadow_scene() -> Scene {
        let mut scene = Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 1,
            asset_data: BTreeMap::new(),
            clips: BTreeMap::new(),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![],
            width: 1000.,
            slide: None,
            primitives: vec![
                Primitive::Shadow {
                    rect: Rect::new(-30., -30., 1060., 860.),
                    radius: 12.,
                    blur: 10.,
                    spread: 0.,
                    dy: 0.,
                    alpha: 1.,
                },
                Primitive::Rounded {
                    rect: Rect::new(0., 0., 1000., 800.),
                    radius: 12.,
                    fill: [30, 30, 40, 255],
                    border: None,
                    radial: None,
                },
            ],
            offset: (32., 32.),
            bounds: Rect::new(-32., -32., 1064., 864.),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        scene.motion = Some(crate::Motion {
            id: "edge-test".into(),
            open: false,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![],
            art: None,
            body: None,
            origin: None,
        });
        scene
    }
    #[test]
    fn a_revealing_far_edge_shadow_slides_its_band_up_to_rest() {
        let mut scene = edge_shadow_scene();
        scene.reveal(1.);
        let mut worker = TreeCache::default();
        worker.prepare(&scene, 1.5).unwrap();
        scene
            .prepared
            .insert(1.5f32.to_bits(), worker.frame.clone().unwrap());
        for progress in [0.2, 0.5, 0.9, 0.97, 0.99, 0.995, 0.999] {
            let mut cache = TreeCache::default();
            scene.motion.as_mut().unwrap().progress = progress;
            scene.reveal(progress);
            cache.prepare(&scene, 1.5).unwrap();
            let items = &cache.frame.as_ref().unwrap().items;
            assert!(
                items.iter().any(|item| item.id.ends_with("/edge")),
                "progress {progress} draws the shadow the slow way"
            );
        }
        // The trimmed band composes to what a direct paint of the reshaped scene gives.
        let (w, h) = (1600u32, 1320u32);
        let compose = |scene: &Scene| {
            let mut cache = TreeCache::default();
            cache.prepare(scene, 1.5).unwrap();
            let mut bytes = vec![0u8; (w * h * 4) as usize];
            paint(
                cache.frame.as_ref().unwrap(),
                scene.offset,
                ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                },
                Damage::full(w, h),
            )
            .unwrap();
            bytes
        };
        for progress in [0.1, 0.3, 0.5, 0.7, 0.9, 0.97, 0.99, 0.995, 0.998, 0.999] {
            scene.motion.as_mut().unwrap().progress = progress;
            scene.reveal(progress);
            let band = compose(&scene);
            let mut direct = scene.clone();
            direct.prepared.clear();
            let direct = compose(&direct);
            let worst = band.iter().zip(&direct).map(|(a, b)| a.abs_diff(*b)).max();
            let bad: Vec<usize> = band
                .iter()
                .zip(&direct)
                .enumerate()
                .filter(|(_, (a, b))| a.abs_diff(**b) > 2)
                .map(|(i, _)| i / 4 / w as usize)
                .collect();
            // Within 1 px of rest the band's whole-pixel slide leaves one seam row of corner pixels off by
            // up to 34; every other pose is exact.
            let seam = progress >= 0.999;
            assert!(
                bad.is_empty() || (seam && bad.first() == bad.last() && worst.unwrap() <= 40),
                "progress {progress}: {} pixels differ, worst {worst:?}",
                bad.len()
            );
        }
    }
    #[test]
    fn a_revealing_shadow_prepared_before_the_first_pose_slides_its_edge() {
        // Production order: the worker prepares the open state before any pose, so `parts` is empty.
        let mut scene = edge_shadow_scene();
        let mut worker = TreeCache::default();
        worker.prepare(&scene, 1.5).unwrap();
        let open_state = worker.frame.clone().unwrap();
        let shadow = open_state.items[0].raster.as_ref().unwrap();
        let open_shape = (shadow.stretch, shadow.pixels.width());
        scene.prepared.insert(1.5f32.to_bits(), open_state);
        let mut cache = TreeCache::default();
        let (mut frames, mut slow) = (vec![], vec![]);
        // From 0.2 up: under EDGE_MIN_REVEALED (84 px) a narrow shadow is rastered directly.
        let up = [0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9];
        let poses = up
            .iter()
            .map(|p| (*p, true))
            .chain(up.iter().rev().map(|p| (*p, false)));
        for (progress, open) in poses {
            scene.panel_offset(progress, open);
            let before = crate::SHADOW_RASTER_COUNT.get();
            cache.prepare(&scene, 1.5).unwrap();
            frames.push(crate::SHADOW_RASTER_COUNT.get() - before);
            let items = &cache.frame.as_ref().unwrap().items;
            if !items.iter().any(|item| item.id.ends_with("/edge")) {
                slow.push((progress, open));
            }
        }
        // The first pose builds the edge once (B0622: its ghost band from the template); no slide
        // frame, either way, builds a shadow.
        assert!(
            frames.iter().all(|n| *n == 0),
            "shadow rasters per frame {frames:?}"
        );
        assert!(
            slow.is_empty(),
            "poses drawing the shadow the slow way: {slow:?}"
        );
        // B0622: the open state is its stretched template (cut 108 at 1.5x).
        assert_eq!(
            open_shape,
            (Some(108), 218),
            "the revealing shadow's raster"
        );
    }
    /// A revealing panel whose art reaches 32 px past the body's growing (right) edge, open-state, `parts` set.
    fn edge_art_scene() -> Scene {
        // The art reaches 32 px past the body's growing (left) edge, like a joined fillet.
        let body = Rect::new(300., 40., 600., 300.);
        let draw: Arc<dyn Fn(Rect, Option<Rect>) -> crate::RevealFrame + Send + Sync> = Arc::new(
            |rev, crop| {
                let r = crop.unwrap_or(Rect::new(rev.x - 32., rev.y, rev.w + 32., rev.h));
                let text = format!(
                    "<svg xmlns='http://www.w3.org/2000/svg' width='{}' height='{}' viewBox='{} {} {} {}'>\
                     <rect x='{}' y='{}' width='{}' height='{}' fill='#1e1e28'/>\
                     <rect x='{}' y='{}' width='32' height='24' fill='#c83232'/></svg>",
                    r.w,
                    r.h,
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    rev.x,
                    rev.y,
                    rev.w,
                    rev.h,
                    rev.x - 32.,
                    rev.y
                );
                (r, Arc::from(text.into_bytes()))
            },
        );
        let (open_rect, open_svg) = draw(body, None);
        let mut scene = Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 1,
            asset_data: BTreeMap::from([("open.svg".into(), open_svg)]),
            clips: BTreeMap::new(),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![],
            width: 1000.,
            slide: None,
            primitives: vec![Primitive::image(open_rect, "open.svg")],
            offset: (0., 0.),
            bounds: Rect::new(0., 0., 1000., 400.),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        let primitive = scene.primitives[0].clone();
        scene.motion = Some(crate::Motion {
            id: "edge-art-test".into(),
            open: true,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Right,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![(0, primitive)],
            art: Some(crate::RevealArt {
                body,
                index: 0,
                contour: None,
                draw,
            }),
            body: Some(body),
            origin: None,
        });
        scene.reveal(1.);
        scene
    }
    /// B0460: a worker cache prepares the open-state frame at 1.5; a fresh presenter poses it opening and closing.
    /// Returns the presenter's edge builds and its edge cache, and whether every pose took the edge fast path.
    fn present_poses(mut scene: Scene, hand_off: bool) -> (usize, TreeCache) {
        scene.reveal(1.);
        let mut worker = TreeCache {
            hand_off_edges: hand_off,
            ..Default::default()
        };
        worker.prepare(&scene, 1.5).unwrap();
        scene
            .prepared
            .insert(1.5f32.to_bits(), worker.frame.clone().unwrap());
        let mut cache = TreeCache::default();
        EDGE_BUILDS.set(0);
        for progress in [0.2, 0.5, 0.9, 0.5, 0.2] {
            scene.reveal(progress);
            cache.prepare(&scene, 1.5).unwrap();
            let items = &cache.frame.as_ref().unwrap().items;
            assert!(
                items.iter().any(|item| item.id.ends_with("/edge")),
                "progress {progress} draws the edge the slow way"
            );
        }
        (EDGE_BUILDS.get(), cache)
    }
    fn assert_edge_adopted(scene: Scene) {
        let (built, plain) = present_poses(scene.clone(), false);
        assert_eq!(built, 1, "a presenter without a worker template builds it");
        let (built, adopted) = present_poses(scene, true);
        assert_eq!(built, 0, "the presenter adopts the worker's template");
        assert_eq!(adopted.edges.len(), plain.edges.len());
        for ((key, a), (plain_key, p)) in adopted.edges.iter().zip(&plain.edges) {
            assert_eq!(key, plain_key);
            let (a, p) = (a.as_ref().unwrap(), p.as_ref().unwrap());
            assert!(a.pixels.data() == p.pixels.data(), "band pixels differ");
        }
    }
    #[test]
    fn an_edge_the_worker_built_is_adopted_for_an_islands_shadow() {
        assert_edge_adopted(edge_shadow_scene());
    }
    #[test]
    fn an_edge_the_worker_built_is_adopted_for_framed_art() {
        assert_edge_adopted(edge_art_scene());
    }
    /// B0467: a parked (trimmed) worker keeps only the templates its kept frame carries, so a warm
    /// reopen's bake and the fresh presenter that adopts it build no edge at all.
    #[test]
    fn a_trimmed_worker_keeps_its_frame_edges_so_a_warm_reopen_builds_none() {
        for scene in [edge_shadow_scene(), edge_art_scene()] {
            let mut scene = scene;
            scene.reveal(1.);
            let mut worker = TreeCache {
                hand_off_edges: true,
                ..Default::default()
            };
            worker.prepare(&scene, 1.5).unwrap();
            let kept = worker.edges.len();
            assert!(kept > 0);
            worker.edges.push((u64::MAX, None));
            worker.trim_idle();
            assert!(
                worker.edges.iter().all(|(k, _)| *k != u64::MAX),
                "a stale template stays"
            );
            EDGE_BUILDS.set(0);
            // The reopen's bake runs the full path on a new scene value, as the worker's bake does.
            let mut reopen = scene.clone();
            reopen.prepared.clear();
            worker.prepare(&reopen, 1.5).unwrap();
            assert_eq!(
                EDGE_BUILDS.get(),
                0,
                "the warm reopen rebuilt the edge on the worker"
            );
            assert!(!worker.frame.as_ref().unwrap().edges.is_empty());
            reopen
                .prepared
                .insert(1.5f32.to_bits(), worker.frame.clone().unwrap());
            let mut presenter = TreeCache::default();
            reopen.reveal(0.2);
            presenter.prepare(&reopen, 1.5).unwrap();
            assert_eq!(EDGE_BUILDS.get(), 0, "the presenter rebuilt the edge");
            assert_eq!(worker.edges.len(), kept);
        }
        let mut cold = TreeCache::default();
        cold.trim_idle();
        assert!(cold.edges.is_empty());
    }
    /// B0605: production order for a CPU panel whose body resizes at rest. The worker bakes six
    /// sizes and hands off templates on the first and last bake only (those between are armed),
    /// the presenter prepares each bake twice, then a close poses the last. Neither side builds a
    /// template for the bakes between, the presenter holds one set (appending kept one per bake),
    /// and every presented frame paints the bytes of the reference that hands off every bake. A
    /// close from a bake without templates builds once, in its first pose; a body too short for
    /// an edge band (a 120 px peek) builds none.
    #[test]
    fn a_body_resizing_at_rest_builds_no_edge_per_bake_and_paints_the_same() {
        let scale = 1.25f32;
        let sized = |(w, h): (f32, f32)| {
            let mut scene = edge_shadow_scene();
            for p in &mut scene.primitives {
                if let Primitive::Shadow { rect, .. } | Primitive::Rounded { rect, .. } = p {
                    (rect.w, rect.h) = (rect.w - 1000. + w, rect.h - 800. + h);
                }
            }
            (scene.width, scene.bounds.w, scene.bounds.h) = (w, w + 64., h + 64.);
            scene.reveal(1.);
            scene
        };
        // A presented frame: the presenter's edge builds and templates, whether it draws an edge
        // band, and its pixels.
        fn show(presenter: &mut TreeCache, scene: &Scene) -> (usize, usize, bool, Vec<u8>) {
            EDGE_BUILDS.set(0);
            presenter.prepare(scene, 1.25).unwrap();
            let frame = presenter.frame.as_ref().unwrap();
            let band = frame.items.iter().any(|item| item.id.ends_with("/edge"));
            let (width, height) = (520, 370);
            let mut bytes = vec![0; width as usize * height as usize * 4];
            let target = ShmTarget {
                bytes: &mut bytes,
                width,
                height,
                scale: 1.25,
                format: PixelFormat::Rgba,
            };
            paint(frame, scene.offset, target, Damage::full(width, height)).unwrap();
            (EDGE_BUILDS.get(), presenter.edges.len(), band, bytes)
        }
        // The worker's edge builds per bake and the presented frames.
        let run = |hand_off: &[bool]| {
            let (mut worker, mut presenter) = (TreeCache::default(), TreeCache::default());
            let (mut baked, mut shown, mut last) = (vec![], vec![], None);
            for (step, &hand_off) in hand_off.iter().enumerate() {
                let mut scene = sized((300. + 8. * step as f32, 200. + 5. * step as f32));
                worker.hand_off_edges = hand_off;
                EDGE_BUILDS.set(0);
                worker.prepare(&scene, scale).unwrap();
                baked.push(EDGE_BUILDS.get());
                let frame = worker.frame.clone().unwrap();
                scene.prepared.insert(scale.to_bits(), frame);
                shown.push(show(&mut presenter, &scene));
                shown.push(show(&mut presenter, &scene));
                last = Some(scene);
            }
            let mut scene = last.unwrap();
            for progress in [0.9, 0.7, 0.5] {
                scene.panel_offset(progress, false);
                shown.push(show(&mut presenter, &scene));
            }
            (baked, shown)
        };
        let builds = |shown: &[(usize, usize, bool, Vec<u8>)]| {
            shown.iter().map(|frame| frame.0).collect::<Vec<_>>()
        };
        let resize = [true, false, false, false, false, true];
        let ((baked, shown), (all_baked, all)) = (run(&resize), run(&[true; 6]));
        assert_eq!(baked, [1, 0, 0, 0, 0, 1], "the worker's builds per bake");
        assert_eq!(all_baked, [1; 6], "the reference builds one per size");
        assert_eq!(builds(&shown), [0; 15], "the presenter's builds per frame");
        assert_eq!(builds(&all), [0; 15], "the reference presenter's builds");
        for frames in [&shown, &all] {
            let most = frames.iter().map(|frame| frame.1).max().unwrap();
            assert!(most <= 2, "the presenter holds {most} templates");
            assert!(frames[12..].iter().all(|frame| frame.2), "a slow close");
        }
        let same = shown.iter().zip(&all).all(|(a, b)| a.3 == b.3);
        assert!(same, "a presented frame's pixels differ from the reference");
        // The close starts from a bake that handed off nothing: its first pose builds the template.
        let ((baked, shown), (_, all)) = (run(&resize[..4]), run(&[true; 4]));
        assert_eq!(baked, [1, 0, 0, 0]);
        assert_eq!(builds(&shown), [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0]);
        let same = shown.iter().zip(&all).all(|(a, b)| a.3 == b.3);
        assert!(same, "a presented frame's pixels differ from the reference");
        assert!(shown[8..].iter().all(|frame| frame.2), "a slow close");
        // A body too short for an edge band (a 120 px peek) builds no template on either side.
        let mut peek = sized((320., 120.));
        let mut worker = TreeCache {
            hand_off_edges: true,
            ..Default::default()
        };
        EDGE_BUILDS.set(0);
        worker.prepare(&peek, scale).unwrap();
        assert_eq!(EDGE_BUILDS.get(), 0, "the peek's bake built a template");
        peek.prepared
            .insert(scale.to_bits(), worker.frame.clone().unwrap());
        let mut presenter = TreeCache::default();
        for progress in [1., 0.9, 0.5] {
            peek.panel_offset(progress, false);
            let (built, _, band, _) = show(&mut presenter, &peek);
            assert_eq!((built, band), (0, false), "the peek at {progress}");
        }
    }
    /// B0622: `edge_shadow_scene` with a `w` x `h` body revealing from `edge`, open-state.
    fn edge_shadow_sized((w, h): (f32, f32), edge: bead_core::Edge) -> Scene {
        let mut scene = edge_shadow_scene();
        for p in &mut scene.primitives {
            if let Primitive::Shadow { rect, .. } | Primitive::Rounded { rect, .. } = p {
                (rect.w, rect.h) = (rect.w - 1000. + w, rect.h - 800. + h);
            }
        }
        (scene.width, scene.bounds.w, scene.bounds.h) = (w, w + 64., h + 64.);
        scene.motion.as_mut().unwrap().edge = edge;
        scene
    }
    /// B0622: `frame` painted at `scene`'s offset into a cleared `size` canvas within `damage`.
    fn painted(
        frame: &Frame,
        scene: &Scene,
        scale: f32,
        size: (u32, u32),
        damage: Damage,
    ) -> Vec<u8> {
        let mut bytes = vec![0; size.0 as usize * size.1 as usize * 4];
        let target = ShmTarget {
            bytes: &mut bytes,
            width: size.0,
            height: size.1,
            scale,
            format: PixelFormat::Rgba,
        };
        paint(frame, scene.offset, target, damage).unwrap();
        bytes
    }
    /// B0622: production order for a revealing CPU panel. The worker bakes the open state (`parts`
    /// empty) and hands off its edge templates; a fresh presenter poses it opening, then closing,
    /// every `step`. Each frame paints (full damage and a band) the bytes of the reference that
    /// keeps the shadow 1:1 (`REVEAL_ONE_TO_ONE`), the same poses slide an edge band, and both
    /// build as many templates. The 120 px body takes the slow path only.
    fn reveal_stretch_sweep(step: f32, scales: &[f32]) {
        let bodies = [
            ((300., 120.), bead_core::Edge::Top),
            ((600., 300.), bead_core::Edge::Top),
            ((400., 900.), bead_core::Edge::Left),
        ];
        let n = (1. / step).round() as usize;
        let up = (1..=n).map(|i| (i as f32 * step, true));
        let poses: Vec<_> = up
            .chain((1..n).rev().map(|i| (i as f32 * step, false)))
            .collect();
        for &scale in scales {
            for (body, edge) in bodies {
                let px = |v: f32| ((v + 64.) * scale).ceil() as u32;
                let size = (px(body.0), px(body.1));
                let (x, y, w, h) = (size.0 / 5, size.1 / 3, size.0 / 2 + 1, size.1 / 4 + 1);
                let damages = [Damage::full(size.0, size.1), Damage { x, y, w, h }];
                let run = |one_to_one| {
                    REVEAL_ONE_TO_ONE.set(one_to_one);
                    EDGE_BUILDS.set(0);
                    let mut scene = edge_shadow_sized(body, edge);
                    let mut worker = TreeCache {
                        hand_off_edges: true,
                        ..Default::default()
                    };
                    worker.prepare(&scene, scale).unwrap();
                    let frame = worker.frame.clone().unwrap();
                    let stretched = frame.items[0].raster.as_ref().unwrap().stretch.is_some();
                    scene.prepared.insert(scale.to_bits(), frame);
                    let mut presenter = TreeCache::default();
                    let (mut bands, mut frames) = (vec![], vec![]);
                    for &(progress, open) in &poses {
                        scene.panel_offset(progress, open);
                        presenter.prepare(&scene, scale).unwrap();
                        let frame = presenter.frame.as_ref().unwrap();
                        bands.push(frame.items.iter().any(|item| item.id.ends_with("/edge")));
                        frames.push(damages.map(|d| painted(frame, &scene, scale, size, d)));
                    }
                    REVEAL_ONE_TO_ONE.set(false);
                    (stretched, EDGE_BUILDS.get(), bands, frames)
                };
                let ((stretched, built, bands, frames), (_, old_built, old_bands, old)) =
                    (run(false), run(true));
                let what = format!("{body:?} from {edge:?} at {scale}x");
                assert!(stretched, "{what}: the open state is not its template");
                assert_eq!(bands, old_bands, "{what}: the poses sliding a band");
                assert_eq!(bands.contains(&true), body.1 > 120., "{what}: bands");
                assert_eq!(built, old_built, "{what}: edge template builds");
                for (pose, (a, b)) in poses.iter().zip(frames.iter().zip(&old)) {
                    assert!(a == b, "{what}: {pose:?} differs from the 1:1 reference");
                }
            }
        }
    }
    #[test]
    fn a_revealing_shadow_posed_from_its_template_paints_the_one_to_one_bytes() {
        reveal_stretch_sweep(0.1, &[1.5]);
    }
    /// B0622's sweep: every 0.02 of the reveal at three scales (the checks run it optimised).
    #[test]
    #[ignore = "about 3600 painted frames: the B0622 checks run it optimised"]
    fn reveal_stretch_sweep_every_fiftieth() {
        reveal_stretch_sweep(0.02, &[1., 1.5, 2.]);
    }
    /// B0622: B0605's production order (six bakes of a body resizing at rest, the first and last
    /// handing off their edge templates) at three scales. Every bake's shadow is its stretched
    /// template and no bake rasters a shadow, the hand-off's ghost band included; the presented
    /// rest frames and a close (0.9, 0.5, 0.1) paint the bytes of the 1:1 reference.
    #[test]
    fn a_revealing_shadow_resizing_at_rest_is_its_template_and_rasters_none() {
        for scale in [1_f32, 1.25, 2.] {
            let px = |v: f32| (v * scale).ceil() as u32;
            let (cut, size) = (px(72.), (px(404.), px(289.)));
            let show = |presenter: &mut TreeCache, scene: &Scene| {
                presenter.prepare(scene, scale).unwrap();
                let frame = presenter.frame.as_ref().unwrap();
                painted(frame, scene, scale, size, Damage::full(size.0, size.1))
            };
            let run = |one_to_one| {
                REVEAL_ONE_TO_ONE.set(one_to_one);
                let (mut worker, mut presenter) = (TreeCache::default(), TreeCache::default());
                let (mut baked, mut shown, mut last) = (vec![], vec![], None);
                let hand_offs = [true, false, false, false, false, true];
                for (step, hand_off) in hand_offs.into_iter().enumerate() {
                    let body = (300. + 8. * step as f32, 200. + 5. * step as f32);
                    let mut scene = edge_shadow_sized(body, bead_core::Edge::Top);
                    worker.hand_off_edges = hand_off;
                    let before = crate::SHADOW_RASTER_COUNT.get();
                    worker.prepare(&scene, scale).unwrap();
                    let frame = worker.frame.clone().unwrap();
                    let shadow = frame.items[0].raster.as_ref().unwrap();
                    let shape = (
                        shadow.stretch,
                        shadow.pixels.width(),
                        shadow.pixels.height(),
                    );
                    baked.push((crate::SHADOW_RASTER_COUNT.get() - before, shape));
                    scene.prepared.insert(scale.to_bits(), frame);
                    shown.push(show(&mut presenter, &scene));
                    shown.push(show(&mut presenter, &scene));
                    last = Some(scene);
                }
                let mut scene = last.unwrap();
                for progress in [0.9, 0.5, 0.1] {
                    scene.panel_offset(progress, false);
                    shown.push(show(&mut presenter, &scene));
                }
                REVEAL_ONE_TO_ONE.set(false);
                (baked, shown)
            };
            let ((baked, shown), (_, old)) = (run(false), run(true));
            let side = 2 * cut + 2;
            let want = [(0, (Some(cut), side, side)); 6];
            assert_eq!(baked, want, "{scale}x: shadow rasters per bake, the raster");
            for (frame, (a, b)) in shown.iter().zip(&old).enumerate() {
                assert!(
                    a == b,
                    "{scale}x frame {frame} differs from the 1:1 reference"
                );
            }
        }
    }
    #[test]
    fn a_revealing_edge_band_draws_the_art_past_the_body_whole() {
        let mut scene = edge_art_scene();
        let mut worker = TreeCache::default();
        worker.prepare(&scene, 1.5).unwrap();
        scene
            .prepared
            .insert(1.5f32.to_bits(), worker.frame.clone().unwrap());
        let (w, h) = (1500u32, 600u32);
        let compose = |scene: &Scene| {
            let mut cache = TreeCache::default();
            cache.prepare(scene, 1.5).unwrap();
            let mut bytes = vec![0u8; (w * h * 4) as usize];
            paint(
                cache.frame.as_ref().unwrap(),
                scene.offset,
                ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                },
                Damage::full(w, h),
            )
            .unwrap();
            (bytes, cache.frame.unwrap())
        };
        // The columns where two composed frames differ by more than 2 in a channel.
        let columns = |a: &[u8], b: &[u8]| {
            let mut bad: Vec<usize> = (0..a.len())
                .filter(|i| a[*i].abs_diff(b[*i]) > 2)
                .map(|i| i / 4 % w as usize)
                .collect();
            bad.dedup();
            bad
        };
        let mut at_rest = vec![];
        for progress in [0.5, 0.9, 0.99, 0.999, 0.9999, 1.] {
            scene.reveal(progress);
            let (band, frame) = compose(&scene);
            if progress < 0.9999 {
                assert!(
                    frame.items.iter().any(|item| item.id.ends_with("/edge")),
                    "progress {progress} draws the art the slow way"
                );
            }
            let mut direct = scene.clone();
            direct.prepared.clear();
            let direct = compose(&direct).0;
            let bad = columns(&band, &direct);
            // Within a pixel of rest the band's whole-pixel slide may leave one seam column.
            assert!(
                bad.is_empty() || (progress == 0.999 && bad.first() == bad.last()),
                "progress {progress}: {} columns differ from a direct paint",
                bad.len()
            );
            if progress == 0.9999 {
                at_rest = band;
            } else if progress == 1. {
                assert!(columns(&at_rest, &band).is_empty(), "0.9999 steps to rest");
            }
        }
    }
    #[test]
    fn a_joined_art_clipped_out_of_the_frame_strip_paints_its_rim_once() {
        // B0430: a bar (rows 0..50) with a translucent rim along its bottom up to the body. The bar's strip tile
        // covers rows 48..52; the joined art starts 2 px above the body and 32 px left of it, and is clipped below
        // the strip's rows (as a host clips it out of its tiles). Strip then panel must give one coat there.
        let body = Rect::new(300., 50., 600., 300.);
        let svg = |rev: Rect, r: Rect| -> Arc<[u8]> {
            let text = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{}' height='{}' viewBox='{} {} {} {}'>\
                 <rect width='1000' height='50' fill='#1e1e28'/>\
                 <rect x='{}' y='{}' width='{}' height='{}' fill='#1e1e28'/>\
                 <path d='M0 50H{}' stroke='#fff' stroke-width='1' opacity='.25'/></svg>",
                r.w, r.h, r.x, r.y, r.w, r.h, rev.x, rev.y, rev.w, rev.h, rev.x
            );
            Arc::from(text.into_bytes())
        };
        let draw: Arc<dyn Fn(Rect, Option<Rect>) -> crate::RevealFrame + Send + Sync> =
            Arc::new(move |rev, crop| {
                let r = crop.unwrap_or(Rect::new(rev.x - 32., rev.y - 2., rev.w + 32., rev.h + 2.));
                (r, svg(rev, r))
            });
        let (w, h) = (1500u32, 600u32);
        let compose = |scene: &Scene| {
            let mut cache = TreeCache::default();
            cache.prepare(scene, 1.5).unwrap();
            let mut bytes = vec![0u8; (w * h * 4) as usize];
            paint(
                cache.frame.as_ref().unwrap(),
                scene.offset,
                ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                },
                Damage::full(w, h),
            )
            .unwrap();
            (bytes, cache.frame.unwrap())
        };
        let strip_rect = Rect::new(0., 48., 1000., 4.);
        let mut strip = Scene::empty(1000., 400.);
        strip
            .asset_data
            .insert("strip.svg".into(), svg(body, strip_rect));
        strip.primitives = vec![Primitive::image(strip_rect, "strip.svg")];
        let strip = compose(&strip).0;
        let (open_rect, open_svg) = draw(body, None);
        let mut scene = Scene::empty(1000., 400.);
        scene.resource_revision = 1;
        scene.asset_data.insert("open.svg".into(), open_svg);
        scene.primitives = vec![Primitive::image(open_rect, "open.svg")];
        scene.clips.insert(
            0,
            Rect::new(0., 52., 1000., open_rect.y + open_rect.h - 52.),
        );
        let primitive = scene.primitives[0].clone();
        scene.motion = Some(crate::Motion {
            id: "one-coat-test".into(),
            open: true,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Right,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![(0, primitive)],
            art: Some(crate::RevealArt {
                body,
                index: 0,
                contour: None,
                draw,
            }),
            body: Some(body),
            origin: None,
        });
        scene.reveal(1.);
        let mut worker = TreeCache::default();
        worker.prepare(&scene, 1.5).unwrap();
        scene
            .prepared
            .insert(1.5f32.to_bits(), worker.frame.clone().unwrap());
        let pixel = |bytes: &[u8], x: f32, y: u32| {
            let i = (y * w + (x * 1.5) as u32) as usize * 4;
            [bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]
        };
        let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2);
        // Physical rows 72..78 are the strip's; row 75 holds the rim's translucent outer half.
        let rim = pixel(&strip, body.x - 16., 75);
        assert!(
            rim[3] > 20 && rim[3] < 128,
            "the strip's rim is translucent: {rim:?}"
        );
        for progress in [0.999, 0.9, 1.] {
            scene.reveal(progress);
            let (panel, frame) = compose(&scene);
            if progress < 1. {
                assert!(
                    frame.items.iter().any(|item| item.id.ends_with("/edge")),
                    "progress {progress} draws the art the slow way"
                );
            }
            let mut composed = strip.clone();
            blend_row(&panel, &mut composed);
            let rows = 72 * w as usize * 4..78 * w as usize * 4;
            let coats = composed[rows.clone()]
                .iter()
                .zip(&strip[rows])
                .filter(|(a, b)| a.abs_diff(**b) > 2)
                .count();
            let (overlap, left) = (
                pixel(&composed, body.x - 16., 75),
                pixel(&composed, body.x - 40., 75),
            );
            assert!(
                coats == 0 && near(overlap, left) && near(overlap, rim),
                "progress {progress}: {coats} strip channels painted twice; the rim under the art is \
                 {overlap:?}, left of it {left:?}, one coat {rim:?}"
            );
        }
    }
    #[test]
    fn a_revealing_shadow_keeps_its_open_raster_resident_while_the_pose_is_rastered_apart() {
        let mut scene = Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 1,
            asset_data: BTreeMap::new(),
            clips: BTreeMap::new(),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![],
            width: 984.,
            slide: None,
            primitives: vec![
                Primitive::Shadow {
                    rect: Rect::new(-30., -30., 1044., 710.),
                    radius: 12.,
                    blur: 10.,
                    spread: 0.,
                    dy: 0.,
                    alpha: 1.,
                },
                Primitive::Rounded {
                    rect: Rect::new(0., 0., 984., 650.),
                    radius: 12.,
                    fill: [30, 30, 40, 255],
                    border: None,
                    radial: None,
                },
            ],
            offset: (32., 32.),
            bounds: Rect::new(-32., -32., 1048., 714.),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        scene.motion = Some(crate::Motion {
            id: "resident-test".into(),
            open: true,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![],
            art: None,
            body: None,
            origin: None,
        });
        scene.reveal(1.);
        let mut worker = TreeCache::default();
        worker.prepare(&scene, 1.5).unwrap();
        let open = worker.frame.clone().unwrap();
        let open_raster = open.items[0].raster.clone().unwrap();
        scene.prepared.insert(1.5f32.to_bits(), open);
        let mut cache = TreeCache::default();
        // 0: the held pose and 0.05: a slow-path pose (under the edge threshold); 0.5: the sliding band.
        for progress in [0., 0.05, 0.5] {
            scene.motion.as_mut().unwrap().progress = progress;
            scene.reveal(progress);
            cache.prepare(&scene, 1.5).unwrap();
            let items = &cache.frame.as_ref().unwrap().items;
            let base = items
                .iter()
                .find(|i| i.id == "primitive-0/shadow/0")
                .unwrap();
            assert!(
                Arc::ptr_eq(base.raster.as_ref().unwrap(), &open_raster),
                "progress {progress}: the open-state raster stays in its slot"
            );
            let hidden = base.clip.is_some_and(|c| c.w == 0. && c.h == 0.);
            assert_eq!(hidden, progress < 0.5, "progress {progress}");
            let pose = items.iter().any(|i| i.id == "primitive-0/shadow/0/pose");
            assert_eq!(pose, progress < 0.5, "progress {progress}");
        }
    }
    #[test]
    fn ui_cpu_prepare_reuses_content_across_reveal_progress() {
        let mut scene = scene();
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.).unwrap();
        scene
            .prepared
            .insert(1.0f32.to_bits(), worker.frame.clone().unwrap());
        scene.motion = Some(crate::Motion {
            id: "reveal-test".into(),
            open: true,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 0.2,
            parts: vec![(1, scene.primitives[1].clone())],
            art: None,
            body: None,
            origin: None,
        });
        scene.reveal(0.2);

        let mut renderer = TreeCpuRenderer::default();
        let pending = renderer.prepare_on_ui(&scene, 1.).unwrap_err();
        let request = pending
            .downcast_ref::<CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        assert!(request.mark_requested());
        request.prepare().unwrap();

        scene.reveal(0.45);
        scene.resource_revision += 1;
        let same_asset_bytes = Arc::from(
            scene
                .asset_data
                .get(std::path::Path::new("proof.png"))
                .unwrap()
                .as_ref(),
        );
        scene
            .asset_data
            .insert("proof.png".into(), same_asset_bytes);
        let mut expected = TreeCache::default();
        expected.prepare(&scene, 1.).unwrap();
        let expected_key = expected.frame.as_ref().unwrap().key;
        renderer.prepare_on_ui(&scene, 1.).unwrap();
        assert_eq!(renderer.cache.frame.as_ref().unwrap().key, expected_key);
        assert_eq!(renderer.opaque_composition, OpaqueComposition::Direct);
        let builds = renderer.opacity_builds;

        let pose = renderer.prepared_frame().unwrap();

        scene.reveal(0.7);
        scene.resource_revision += 1;
        assert!(renderer.reusable_scene(&scene, 1.).unwrap());
        renderer.prepare_on_ui(&scene, 1.).unwrap();
        assert_eq!(renderer.opacity_builds, builds);
        // The reused content still takes each frame's reveal pose.
        assert!(!Arc::ptr_eq(&renderer.prepared_frame().unwrap(), &pose));
        assert_eq!(renderer.opaque_composition, OpaqueComposition::Direct);

        scene.reveal(1.);
        renderer.prepare_on_ui(&scene, 1.).unwrap();
        assert_eq!(renderer.opaque_composition, OpaqueComposition::Cached);

        let mut changed = scene.clone();
        changed.motion.as_mut().unwrap().parts[0].1 = Primitive::Rounded {
            rect: Rect::new(2., 12., 8., 3.),
            radius: 0.,
            fill: [41, 100, 30, 255],
            border: None,
            radial: None,
        };
        assert!(!renderer.reusable_scene(&changed, 1.).unwrap());
        assert!(!renderer.reusable_scene(&scene, 1.5).unwrap());
    }
    /// B0185: a sliding panel body below vector content with an own clip.
    fn sliding_panel(open: bool, progress: f32) -> Scene {
        let rounded = |rect, fill, border| Primitive::Rounded {
            rect,
            radius: 6.,
            fill,
            border,
            radial: None,
        };
        let mut scene = Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 1,
            asset_data: BTreeMap::new(),
            clips: BTreeMap::from([(3, Rect::new(20., 20., 60., 30.))]),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![],
            width: 200.,
            slide: None,
            primitives: vec![
                Primitive::Shadow {
                    rect: Rect::new(-30., -30., 260., 160.),
                    radius: 12.,
                    blur: 8.,
                    spread: 0.,
                    dy: 0.,
                    alpha: 1.,
                },
                rounded(Rect::new(0., 0., 200., 100.), [30, 30, 40, 255], None),
                rounded(
                    Rect::new(10., 10., 120., 60.),
                    [90, 60, 200, 200],
                    Some(([250, 250, 250, 255], 1.5)),
                ),
                rounded(Rect::new(30., 30., 90., 40.), [200, 80, 40, 255], None),
                Primitive::Arc {
                    rect: Rect::new(140., 20., 40., 40.),
                    start_angle: 0.,
                    sweep_angle: 270.,
                    stroke_width: 4.,
                    color: [240, 200, 20, 255],
                    round_caps: true,
                },
            ],
            offset: (32., 32.),
            bounds: Rect::new(-32., -32., 264., 164.),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        scene.motion = Some(crate::Motion {
            id: "slide-test".into(),
            open: true,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: Some(80.),
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![],
            art: None,
            body: None,
            origin: None,
        });
        scene.reveal(1.);
        let mut worker = TreeCache::default();
        worker.prepare(&scene, 1.5).unwrap();
        scene
            .prepared
            .insert(1.5f32.to_bits(), worker.frame.clone().unwrap());
        let (_, dy) = scene.panel_offset(progress, open);
        scene.offset.1 += dy;
        scene
    }
    #[test]
    fn an_opening_fade_flattens_its_group_on_the_hidden_first_pose() {
        let (w, h) = (396u32, 246 + 120);
        let mut renderer = TreeCpuRenderer::default();
        let mut bytes = vec![0u8; (w * h * 4) as usize];
        let mut draw = |renderer: &mut TreeCpuRenderer, open: bool, opacity: f32| {
            let mut scene = sliding_panel(open, 0.5);
            let motion = scene.motion.as_mut().unwrap();
            (motion.fade, motion.open, motion.reveal) = (true, open, false);
            scene.opacity = opacity;
            renderer.prepare_on_ui(&scene, 1.5).unwrap();
            let target = ShmTarget {
                bytes: &mut bytes,
                width: w,
                height: h,
                scale: 1.5,
                format: PixelFormat::Rgba,
            };
            renderer.render(&scene, target, Damage::full(w, h)).unwrap();
        };
        draw(&mut renderer, false, 0.);
        assert_eq!(
            renderer.opacity_builds, 0,
            "a closed panel flattens nothing"
        );
        draw(&mut renderer, true, 0.);
        assert_eq!(renderer.opacity_builds, 1, "held first pose flattens");
        draw(&mut renderer, true, 0.3);
        assert_eq!(renderer.opacity_builds, 1, "first moving frame only blits");
    }
    #[test]
    fn slide_frames_composite_one_content_layer_matching_primitive_paint() {
        for open in [true, false] {
            let mut renderer = TreeCpuRenderer::default();
            let (w, h) = (396, 246 + 120);
            for progress in [0.25, 0.5, 0.75] {
                let scene = sliding_panel(open, progress);
                renderer.prepare_on_ui(&scene, 1.5).unwrap();
                let posed = renderer.prepared_frame().unwrap();
                let slide = SlideContent::of(&scene, &posed).expect("slide content split");
                // The content above the reshaped body, both ways (B0431).
                assert_eq!(slide.scene_start, 2);
                let mut expected = vec![0u8; w * h * 4];
                paint(
                    &posed,
                    scene.offset,
                    ShmTarget {
                        bytes: &mut expected,
                        width: w as u32,
                        height: h as u32,
                        scale: 1.5,
                        format: PixelFormat::Rgba,
                    },
                    Damage::full(w as u32, h as u32),
                )
                .unwrap();
                let mut actual = vec![7u8; w * h * 4];
                renderer
                    .render(
                        &scene,
                        ShmTarget {
                            bytes: &mut actual,
                            width: w as u32,
                            height: h as u32,
                            scale: 1.5,
                            format: PixelFormat::Rgba,
                        },
                        Damage::full(w as u32, h as u32),
                    )
                    .unwrap();
                let worst = expected
                    .iter()
                    .zip(&actual)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap();
                assert!(
                    worst <= 2,
                    "open={open} progress={progress}: channel diff {worst}"
                );
            }
            // One flatten per slide; every later frame only composites it.
            assert_eq!(renderer.slide_layer_builds, 1, "open={open}");
            let mut done = sliding_panel(true, 1.);
            done.motion.as_mut().unwrap().progress = 1.;
            renderer.prepare_on_ui(&done, 1.5).unwrap();
            renderer
                .render(
                    &done,
                    ShmTarget {
                        bytes: &mut vec![0u8; w * h * 4],
                        width: w as u32,
                        height: h as u32,
                        scale: 1.5,
                        format: PixelFormat::Rgba,
                    },
                    Damage::full(w as u32, h as u32),
                )
                .unwrap();
            assert!(
                renderer.slide_layer.is_none(),
                "the layer lives only during a slide"
            );
        }
    }
    #[test]
    fn a_resting_panel_flattens_its_close_layer_off_the_ui_thread() {
        let (w, h) = (396u32, 246 + 120);
        let draw = |renderer: &mut TreeCpuRenderer, scene: &Scene, bytes: &mut [u8]| {
            renderer.prepare_on_ui(scene, 1.5).unwrap();
            renderer
                .render(
                    scene,
                    ShmTarget {
                        bytes,
                        width: w,
                        height: h,
                        scale: 1.5,
                        format: PixelFormat::Rgba,
                    },
                    Damage::full(w, h),
                )
                .unwrap();
        };
        let mut renderer = TreeCpuRenderer::default();
        let mut rest = sliding_panel(true, 1.);
        rest.motion.as_mut().unwrap().progress = 1.;
        draw(&mut renderer, &rest, &mut vec![0u8; (w * h * 4) as usize]);
        assert!(
            renderer.take_transient_timer(),
            "quiet-time work is scheduled"
        );
        renderer.idle_work(&rest);
        assert_eq!(
            renderer.background_layer_builds, 0,
            "not before the content is quiet"
        );
        std::thread::sleep(CLOSE_LAYER_QUIET);
        renderer.idle_work(&rest);
        assert_eq!(renderer.background_layer_builds, 1);
        while !renderer
            .background_layer
            .as_ref()
            .is_some_and(|layer| layer.job.is_finished())
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        renderer.idle_work(&rest);
        assert_eq!(
            renderer.background_layer_builds, 1,
            "one background flatten per content"
        );
        let mut fresh = TreeCpuRenderer::default();
        for progress in [0.25, 0.5, 0.75] {
            let scene = sliding_panel(false, progress);
            let mut adopted = vec![7u8; (w * h * 4) as usize];
            draw(&mut renderer, &scene, &mut adopted);
            let mut painted = vec![7u8; (w * h * 4) as usize];
            draw(&mut fresh, &scene, &mut painted);
            assert!(
                adopted == painted,
                "progress {progress}: adopted layer pixels differ"
            );
        }
        assert_eq!(renderer.background_layer_adoptions, 1);
        assert_eq!(
            renderer.slide_layer_builds, 0,
            "the close slide never flattens on the UI thread"
        );
        assert_eq!(fresh.slide_layer_builds, 1);
    }
    #[test]
    fn a_slide_frame_keys_its_content_once_for_all_its_damage_rects() {
        // B0570: the key is kept for the frame being painted; a new frame or content keys again.
        let (w, h) = (396u32, 246 + 120);
        let mut renderer = TreeCpuRenderer::default();
        let mut draw = |scene: &Scene| {
            renderer.prepare_on_ui(scene, 1.5).unwrap();
            let before = SLIDE_KEYS.get();
            let mut bytes = vec![7u8; (w * h * 4) as usize];
            for y in [0, h / 2] {
                let target = ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                };
                let half = Damage {
                    x: 0,
                    y,
                    w,
                    h: h / 2,
                };
                renderer.render(scene, target, half).unwrap();
            }
            assert_eq!(SLIDE_KEYS.get() - before, 1, "one slide key per frame");
            renderer.slide_layer.as_ref().unwrap().0
        };
        let first = draw(&sliding_panel(true, 0.5));
        assert_eq!(draw(&sliding_panel(true, 0.6)), first, "same content");
        let mut edited = sliding_panel(true, 0.6);
        if let Primitive::Arc { color, .. } = &mut edited.primitives[4] {
            color[0] = 10;
        }
        assert_ne!(draw(&edited), first, "new content, new key");
    }
    /// A plain reveal: a slid panel's scene without `slide_distance`, so the body reshapes both ways.
    fn plain_reveal(open: bool, progress: f32) -> Scene {
        let mut scene = sliding_panel(open, progress);
        scene.motion.as_mut().unwrap().slide_distance = None;
        scene
    }
    fn draw_plain(renderer: &mut TreeCpuRenderer, scene: &Scene) -> Vec<u8> {
        let (w, h) = (396u32, 246 + 120);
        let mut bytes = vec![7u8; (w * h * 4) as usize];
        renderer.prepare_on_ui(scene, 1.5).unwrap();
        let target = ShmTarget {
            bytes: &mut bytes,
            width: w,
            height: h,
            scale: 1.5,
            format: PixelFormat::Rgba,
        };
        renderer.render(scene, target, Damage::full(w, h)).unwrap();
        bytes
    }
    #[test]
    fn a_plain_reveals_layer_is_built_in_the_hold() {
        let mut renderer = TreeCpuRenderer::default();
        let mut hold = plain_reveal(true, 0.);
        hold.opacity = 0.;
        draw_plain(&mut renderer, &hold);
        assert_eq!(renderer.slide_layer_builds, 1, "the held first pose builds");
        let first = draw_plain(&mut renderer, &plain_reveal(true, 0.25));
        assert_eq!(renderer.slide_layer_builds, 1, "frame 1 only poses it");
        assert_eq!(renderer.slide_layer_repairs, 0);
        let mut fresh = TreeCpuRenderer::default();
        let expected = draw_plain(&mut fresh, &plain_reveal(true, 0.25));
        assert_eq!(fresh.slide_layer_builds, 1);
        assert!(
            first == expected,
            "frame 1 differs from a layer built on it"
        );
    }
    #[test]
    fn a_hidden_first_step_keeps_the_holds_layer() {
        // B0569: a redraw at 0 < progress <= 0.001 is still invisible (opacity = progress): it
        // paints zeros, as the group at alpha 0 did, and neither drops the layer nor builds a
        // group.
        for panel in [plain_reveal, sliding_panel] {
            let mut renderer = TreeCpuRenderer::default();
            let mut hold = panel(true, 0.);
            hold.opacity = 0.;
            draw_plain(&mut renderer, &hold);
            let mut step = panel(true, 0.0005);
            step.opacity = step.motion.as_ref().unwrap().opacity(0.0005);
            assert_eq!(step.opacity, 0.0005);
            let hidden = draw_plain(&mut renderer, &step);
            assert!(hidden.iter().all(|b| *b == 0), "the hidden step shows");
            let first = draw_plain(&mut renderer, &panel(true, 0.25));
            assert_eq!(
                (
                    renderer.slide_layer_builds,
                    renderer.slide_layer_repairs,
                    renderer.opacity_builds,
                ),
                (1, 0, 0),
                "the hold's layer serves frame 1"
            );
            let expected = draw_plain(&mut TreeCpuRenderer::default(), &panel(true, 0.25));
            assert!(first == expected, "frame 1 differs from a cold frame 1");
        }
    }
    #[test]
    fn a_hold_repeated_with_new_content_repairs_its_layer() {
        // B0569: each hold frame is two render calls (two owed rects); the second has new content.
        let (w, h) = (396u32, 246 + 120);
        let scene = |progress: f32, edit: bool| {
            let mut scene = plain_reveal(true, progress);
            if edit {
                scene.primitives[3] = Primitive::Rounded {
                    rect: Rect::new(30., 30., 90., 40.),
                    radius: 6.,
                    fill: [20, 160, 90, 255],
                    border: None,
                    radial: None,
                };
            }
            scene
        };
        let draw = |renderer: &mut TreeCpuRenderer, scene: &Scene| {
            let mut bytes = vec![7u8; (w * h * 4) as usize];
            renderer.prepare_on_ui(scene, 1.5).unwrap();
            for y in [0, h / 2] {
                let target = ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                };
                let half = Damage {
                    x: 0,
                    y,
                    w,
                    h: h / 2,
                };
                renderer.render(scene, target, half).unwrap();
            }
            bytes
        };
        let mut renderer = TreeCpuRenderer::default();
        for edit in [false, true] {
            let mut hold = scene(0., edit);
            hold.opacity = 0.;
            draw(&mut renderer, &hold);
        }
        assert_eq!(
            (renderer.slide_layer_builds, renderer.slide_layer_repairs),
            (1, 1),
            "the second hold repairs the first's layer"
        );
        let first = draw(&mut renderer, &scene(0.25, true));
        assert_eq!(renderer.slide_layer_builds, 1, "frame 1 only poses it");
        let expected = draw(&mut TreeCpuRenderer::default(), &scene(0.25, true));
        assert!(first == expected, "frame 1 differs from a cold frame 1");
    }
    #[test]
    fn a_slide_layer_keeps_its_row_runs_until_its_pixels_change() {
        // B0576: a second frame over the unchanged layer scans no row; a hold repair that turns an
        // opaque run partial and a mid-slide edit over clear runs drop the runs (stale ones would
        // copy or skip those pixels), so each frame equals a cold one.
        let scene = |progress: f32, partial: bool, block: bool| {
            let mut scene = plain_reveal(true, progress);
            let rounded = |rect, fill| Primitive::Rounded {
                rect,
                radius: 6.,
                fill,
                border: None,
                radial: None,
            };
            if partial {
                scene.primitives[3] = rounded(Rect::new(30., 30., 90., 40.), [200, 80, 40, 120]);
            }
            if block {
                scene.primitives[4] = rounded(Rect::new(130., 20., 60., 50.), [240, 200, 20, 255]);
            }
            scene
        };
        let mut renderer = TreeCpuRenderer::default();
        let mut hold = scene(0., false, false);
        hold.opacity = 0.;
        draw_plain(&mut renderer, &hold);
        let before = ROW_SCANS.get();
        let first = draw_plain(&mut renderer, &scene(0.75, false, false));
        let scanned = ROW_SCANS.get() - before;
        assert!(scanned > 0, "frame 1 scans the rows it blends");
        let again = draw_plain(&mut renderer, &scene(0.75, false, false));
        assert!(again == first, "a repeat differs");
        assert_eq!(ROW_SCANS.get(), before + scanned, "a repeat scans no row");
        hold = scene(0., true, false);
        hold.opacity = 0.;
        draw_plain(&mut renderer, &hold);
        assert_eq!(renderer.slide_layer_repairs, 1, "the hold repairs");
        for (progress, block) in [(0.75, false), (0.85, true)] {
            let edit = scene(progress, true, block);
            let shown = draw_plain(&mut renderer, &edit);
            let fresh = draw_plain(&mut TreeCpuRenderer::default(), &edit);
            assert!(shown == fresh, "progress {progress}: stale row runs");
        }
        assert_eq!(
            (renderer.slide_layer_builds, renderer.slide_layer_repairs),
            (1, 2)
        );
    }
    #[test]
    fn a_fresh_layer_is_not_cleared_again() {
        // B0569: `flatten_layer` paints into a zeroed pixmap, so its paint skips the clear.
        let items = [Item {
            id: String::new(),
            primitive: Primitive::Rounded {
                rect: Rect::new(10., 10., 12., 12.),
                radius: 3.,
                fill: [200, 80, 40, 255],
                border: None,
                radial: None,
            },
            clip: None,
            raster: None,
            image: None,
        }];
        let (w, h) = (40u32, 40u32);
        let paint = |fill: u8, zeroed: bool| {
            let mut bytes = vec![fill; (w * h * 4) as usize];
            let target = ShmTarget {
                bytes: &mut bytes,
                width: w,
                height: h,
                scale: 1.,
                format: PixelFormat::Rgba,
            };
            let (full, scratch) = (Damage::full(w, h), &mut RepairScratch::default());
            paint_items_on(&items, (0., 0.), target, full, scratch, &[], zeroed).unwrap();
            bytes
        };
        assert_eq!(paint(7, false)[..4], [0; 4], "a paint clears its damage");
        assert_eq!(paint(7, true)[..4], [7; 4], "a zeroed target was cleared");
        let scratch = &mut RepairScratch::default();
        let layer = flatten_layer(&items, (0., 0.), (w, h), 1., PixelFormat::Rgba, scratch);
        assert!(
            layer.unwrap().data() == paint(0, false),
            "the layer differs"
        );
    }
    #[test]
    fn a_warm_reopen_of_a_slid_panel_builds_its_layer_in_the_hold() {
        // B0407: a kept panel keeps its renderer through open, rest, close and reopen.
        let hold = |open| {
            let mut scene = sliding_panel(open, 0.);
            scene.opacity = 0.;
            scene
        };
        let mut renderer = TreeCpuRenderer::default();
        draw_plain(&mut renderer, &hold(true));
        assert_eq!(renderer.slide_layer_builds, 1, "the cold hold builds");
        for scene in [
            sliding_panel(true, 0.25),
            sliding_panel(true, 1.),
            sliding_panel(false, 0.5),
            hold(false),
        ] {
            draw_plain(&mut renderer, &scene);
        }
        let builds = renderer.slide_layer_builds;
        draw_plain(&mut renderer, &hold(true));
        assert_eq!(
            renderer.slide_layer_builds,
            builds + 1,
            "the warm hold builds, not the close's last pose"
        );
        let first = draw_plain(&mut renderer, &sliding_panel(true, 0.25));
        assert_eq!(
            renderer.slide_layer_builds,
            builds + 1,
            "frame 1 only poses it"
        );
        assert_eq!(renderer.slide_layer_repairs, 0);
        let expected = draw_plain(&mut TreeCpuRenderer::default(), &sliding_panel(true, 0.25));
        assert!(first == expected, "frame 1 differs from a cold frame 1");
    }
    #[test]
    fn a_panel_that_never_rests_starts_its_close_layer_at_the_first_close_frame() {
        let mut renderer = TreeCpuRenderer::default();
        for _ in 0..3 {
            draw_plain(&mut renderer, &plain_reveal(true, 1.));
        }
        assert_eq!(
            renderer.background_layer_builds, 0,
            "never quiet, never prebuilt"
        );
        draw_plain(&mut renderer, &plain_reveal(false, 1.));
        assert_eq!(
            renderer.background_layer_builds, 1,
            "the held first frame starts it"
        );
        while !renderer
            .background_layer
            .as_ref()
            .is_some_and(|layer| layer.job.is_finished())
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        draw_plain(&mut renderer, &plain_reveal(false, 0.75));
        assert_eq!(renderer.background_layer_adoptions, 1);
        assert_eq!(renderer.slide_layer_builds, 0, "frame 1 never flattens");
    }
    #[test]
    fn a_plain_reveals_close_from_rest_reuses_the_idle_built_layer() {
        let mut renderer = TreeCpuRenderer::default();
        draw_plain(&mut renderer, &plain_reveal(true, 1.));
        std::thread::sleep(CLOSE_LAYER_QUIET);
        let rest = plain_reveal(true, 1.);
        renderer.idle_work(&rest);
        assert_eq!(renderer.background_layer_builds, 1);
        while !renderer
            .background_layer
            .as_ref()
            .is_some_and(|layer| layer.job.is_finished())
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let mut fresh = TreeCpuRenderer::default();
        for progress in [0.75, 0.5] {
            let scene = plain_reveal(false, progress);
            let adopted = draw_plain(&mut renderer, &scene);
            assert!(
                adopted == draw_plain(&mut fresh, &scene),
                "progress {progress}"
            );
        }
        assert_eq!(renderer.background_layer_adoptions, 1);
        assert_eq!(
            renderer.slide_layer_builds, 0,
            "close frame 1 never flattens"
        );
        assert_eq!(fresh.slide_layer_builds, 1);
        // Changed content is not served stale: the key differs, so the layer is flattened afresh.
        let edited = Primitive::Rounded {
            rect: Rect::new(30., 30., 90., 40.),
            radius: 6.,
            fill: [20, 160, 90, 255],
            border: None,
            radial: None,
        };
        let mut stale = TreeCpuRenderer::default();
        draw_plain(&mut stale, &rest);
        std::thread::sleep(CLOSE_LAYER_QUIET);
        stale.idle_work(&rest);
        while !stale
            .background_layer
            .as_ref()
            .is_some_and(|layer| layer.job.is_finished())
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let mut closing = plain_reveal(false, 0.75);
        closing.primitives[3] = edited;
        let pixels = draw_plain(&mut stale, &closing);
        assert_eq!(stale.background_layer_adoptions, 0);
        assert!(pixels == draw_plain(&mut TreeCpuRenderer::default(), &closing));
    }
    /// B0442: a panel whose body is a host's art (one flat colour inside, or a stripe across it),
    /// its content (translucent cards, rings) sliding by its extent behind the reveal window.
    fn art_slide(edge: bead_core::Edge, (w, h): (f32, f32), flat: bool, scale: f32) -> Scene {
        let body = Rect::new(0., 0., w, h);
        let stripe = (!flat).then(|| {
            format!(
                "<rect x='{}' width='24' height='{h}' fill='#283040'/>",
                w / 2.
            )
        });
        let stripe = stripe.unwrap_or_default();
        let draw: Arc<dyn Fn(Rect, Option<Rect>) -> crate::RevealFrame + Send + Sync> = Arc::new(
            move |rev, crop| {
                let r = crop.unwrap_or(Rect::new(
                    rev.x - 32.,
                    rev.y - 32.,
                    rev.w + 64.,
                    rev.h + 64.,
                ));
                let svg = format!(
                    "<svg xmlns='http://www.w3.org/2000/svg' width='{}' height='{}' viewBox='{} {} {} {}'>\
                     <rect x='{}' y='{}' width='{}' height='{}' rx='12' fill='#1e1e28'/>{stripe}</svg>",
                    r.w, r.h, r.x, r.y, r.w, r.h, rev.x, rev.y, rev.w, rev.h
                );
                (r, Arc::from(svg.into_bytes()))
            },
        );
        let (open_rect, open_svg) = draw(body, None);
        let mut primitives = vec![Primitive::image(open_rect, "open.svg")];
        for (i, j) in
            (0..(w / 180.) as u16).flat_map(|i| (0..(h / 140.) as u16).map(move |j| (i, j)))
        {
            let (x, y) = (24. + 180. * f32::from(i), 24. + 140. * f32::from(j));
            primitives.push(Primitive::Rounded {
                rect: Rect::new(x, y, 160., 120.),
                radius: 10.,
                fill: [255, 255, 255, 18],
                border: Some(([255, 255, 255, 40], 1.)),
                radial: None,
            });
            primitives.push(Primitive::Arc {
                rect: Rect::new(x + 16., y + 16., 40., 40.),
                start_angle: 0.,
                sweep_angle: 270.,
                stroke_width: 4.,
                color: [120, 180, 240, 255],
                round_caps: true,
            });
        }
        let mut scene = Scene::empty(w + 64., h + 64.);
        (scene.bounds, scene.offset) = (Rect::new(-32., -32., w + 64., h + 64.), (32., 32.));
        scene.asset_data = BTreeMap::from([("open.svg".into(), open_svg)]);
        scene.resource_revision = 1;
        scene.primitives = primitives;
        scene.motion = Some(crate::Motion {
            id: "art-slide".into(),
            open: true,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge,
            slide_distance: Some(
                if matches!(edge, bead_core::Edge::Left | bead_core::Edge::Right) {
                    w
                } else {
                    h
                },
            ),
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![(0, scene.primitives[0].clone())],
            art: Some(crate::RevealArt {
                body,
                index: 0,
                contour: None,
                draw,
            }),
            body: Some(body),
            origin: None,
        });
        scene.reveal(1.);
        let mut worker = TreeCache::default();
        worker.prepare(&scene, scale).unwrap();
        scene
            .prepared
            .insert(scale.to_bits(), worker.frame.unwrap());
        scene
    }
    /// B0442: `frames` slide frames drawn as presented (one buffer, semantic damage); `full`
    /// composes each fully instead (no copy). The frames' pixels and per-frame compose times (ms).
    fn draw_art_slide(
        renderer: &mut TreeCpuRenderer,
        base: &Scene,
        (open, scale, frames): (bool, f32, u16),
        full: bool,
        mut edit: impl FnMut(u16, &mut Scene),
    ) -> (Vec<Vec<u8>>, Vec<f64>) {
        let (w, h) = (
            (base.bounds.w * scale) as u32,
            (base.bounds.h * scale) as u32,
        );
        let (mut bytes, mut damage) = (
            vec![7u8; (w * h * 4) as usize],
            crate::damage::FrameDamage::default(),
        );
        let (mut shown, mut times) = (Vec::new(), Vec::new());
        for step in 1..=frames {
            let p = f32::from(step) / f32::from(frames + 1);
            let mut scene = base.clone();
            edit(step, &mut scene);
            scene.panel_offset(if open { p } else { 1. - p }, open);
            renderer.prepare_on_ui(&scene, scale).unwrap();
            let frame = renderer.prepared_frame().unwrap();
            let started = std::time::Instant::now();
            for region in damage.update(&frame, scene.offset, 1., w, h).unwrap() {
                renderer.whole = full;
                renderer.repair_scratch.old_guard = full;
                let target = ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale,
                    format: PixelFormat::Bgra,
                };
                renderer.render(&scene, target, region).unwrap();
            }
            times.push(started.elapsed().as_secs_f64() * 1000.);
            shown.push(bytes.clone());
        }
        (shown, times)
    }
    #[test]
    fn slide_frames_over_flat_art_copy_last_frame_and_equal_a_full_compose() {
        let card = |scene: &mut Scene| {
            if let Primitive::Rounded { fill, .. } = &mut scene.primitives[3] {
                *fill = [90, 200, 120, 255];
            }
        };
        for (edge, scale, open) in [
            (bead_core::Edge::Bottom, 1., true),
            (bead_core::Edge::Bottom, 1.5, false),
            (bead_core::Edge::Right, 1.5, true),
            (bead_core::Edge::Right, 1., false),
        ] {
            let base = art_slide(edge, (560., 300.), true, scale);
            let case = (open, scale, 12);
            let mut renderer = TreeCpuRenderer::default();
            // A content edit from frame 7 on re-keys the layer: that frame composes fully. The
            // first frames (the body under 2 × 48 px) have no flat region.
            let edit = |step: u16, scene: &mut Scene| {
                if step >= 7 {
                    card(scene)
                }
            };
            let (copied, _) = draw_art_slide(&mut renderer, &base, case, false, edit);
            let (full, _) =
                draw_art_slide(&mut TreeCpuRenderer::default(), &base, case, true, edit);
            for (step, (a, b)) in copied.iter().zip(&full).enumerate() {
                assert!(
                    a == b,
                    "{edge:?} s{scale} open={open} frame {}: differs from a full compose",
                    step + 1
                );
            }
            let [copy, whole, unproven] = renderer.slide_steps;
            assert!(
                copy >= 5 && unproven == 0,
                "{edge:?} s{scale} open={open}: copy={copy} full={whole} unproven={unproven}"
            );
            // The first flat frame has no copy, the content edit re-keys once, the rest copy.
            let [first, key, colour, ..] = renderer.slide_why;
            assert_eq!(
                (first, key, colour),
                (1, 1, 0),
                "{edge:?} s{scale} open={open}: {:?}",
                renderer.slide_why
            );
            // A close ends with the body too small for a flat region, which drops the copy.
            assert!(!open || renderer.slide_copy.is_some() && renderer.flat_under.is_some());
            // The slide ends: the copy, the flatness check and the counts go.
            let mut rest = base.clone();
            rest.panel_offset(1., true);
            renderer.prepare_on_ui(&rest, scale).unwrap();
            let (w, h) = (
                (rest.bounds.w * scale) as u32,
                (rest.bounds.h * scale) as u32,
            );
            let target = ShmTarget {
                bytes: &mut vec![0; (w * h * 4) as usize],
                width: w,
                height: h,
                scale,
                format: PixelFormat::Bgra,
            };
            renderer.render(&rest, target, Damage::full(w, h)).unwrap();
            assert!(renderer.slide_copy.is_none() && renderer.flat_under.is_none());
            assert_eq!(renderer.slide_steps, [0; 3]);
        }
    }
    #[test]
    fn a_later_smaller_damage_rect_keeps_the_larger_slide_copy() {
        for scale in [1., 1.5] {
            let base = art_slide(bead_core::Edge::Bottom, (560., 300.), true, scale);
            let (w, h) = (
                (base.bounds.w * scale) as u32,
                (base.bounds.h * scale) as u32,
            );
            // Each frame: the whole surface, then a small rect inside the flat body.
            let small = Damage {
                x: w / 2,
                y: h / 2,
                w: 40,
                h: 40,
            };
            let run = |full: bool| {
                let mut renderer = TreeCpuRenderer::default();
                let mut bytes = vec![7u8; (w * h * 4) as usize];
                let mut shown = Vec::new();
                for step in 1..=12u16 {
                    let mut scene = base.clone();
                    scene.panel_offset(f32::from(step) / 13., true);
                    renderer.prepare_on_ui(&scene, scale).unwrap();
                    for region in [Damage::full(w, h), small] {
                        renderer.whole = full;
                        renderer.repair_scratch.old_guard = full;
                        let target = ShmTarget {
                            bytes: &mut bytes,
                            width: w,
                            height: h,
                            scale,
                            format: PixelFormat::Bgra,
                        };
                        renderer.render(&scene, target, region).unwrap();
                    }
                    shown.push(bytes.clone());
                }
                (renderer, shown)
            };
            let (renderer, copied) = run(false);
            assert!(
                copied == run(true).1,
                "s{scale}: differs from a full compose"
            );
            let rect = renderer.slide_copy.as_ref().unwrap().rect;
            assert!(rect.w * rect.h > 100 * 100, "s{scale}: kept {rect:?}");
        }
    }
    #[test]
    fn slide_frames_over_striped_art_compose_fully() {
        for scale in [1., 1.5] {
            let base = art_slide(bead_core::Edge::Bottom, (560., 300.), false, scale);
            let mut renderer = TreeCpuRenderer::default();
            let (copied, _) =
                draw_art_slide(&mut renderer, &base, (true, scale, 8), false, |_, _| {});
            let (full, _) = draw_art_slide(
                &mut TreeCpuRenderer::default(),
                &base,
                (true, scale, 8),
                true,
                |_, _| {},
            );
            assert!(copied == full, "s{scale}");
            assert_eq!(renderer.slide_steps[0], 0, "s{scale}: nothing is copied");
            assert!(renderer.slide_steps[2] > 0, "s{scale}: the art is unproven");
        }
    }
    /// B0544: a panel grown out of its frame as one shape: a fill reaching its radius behind the
    /// joined edge, clipped 1 px behind it, with fillet parts outside its joined corners; its
    /// content (`art_slide`'s) slides the body's whole depth, its far side riding the growing edge.
    fn fill_slide(
        edge: bead_core::Edge,
        (w, h): (f32, f32),
        scale: f32,
        border: Option<([u8; 4], f32)>,
    ) -> Scene {
        use bead_core::Edge::{Bottom, Left, Right, Top};
        let (radius, f) = (16., 12.);
        let behind = |d: f32| match edge {
            Top => Rect::new(0., -d, w, h + d),
            Bottom => Rect::new(0., 0., w, h + d),
            Left => Rect::new(-d, 0., w + d, h),
            Right => Rect::new(0., 0., w + d, h),
        };
        let fillets = match edge {
            Top => [(-f, 0.), (w, 0.)],
            Bottom => [(-f, h - f), (w, h - f)],
            Left => [(0., -f), (0., h)],
            Right => [(w - f, -f), (w - f, h)],
        };
        let mut scene = art_slide(edge, (w, h), true, scale);
        let fill = [30, 30, 40, 255];
        scene.primitives[0] = Primitive::Rounded {
            rect: behind(radius),
            radius,
            fill,
            border,
            radial: None,
        };
        let parts = fillets.map(|(x, y)| Primitive::Polyline {
            rect: Rect::new(x, y, f, f),
            points: vec![[0., 0.], [1., 0.], [1., 1.]],
            closed: true,
            stroke_width: 0.,
            color: [0; 4],
            round_caps: false,
            fill: Some(fill),
        });
        scene.primitives.splice(1..1, parts);
        scene.clips = BTreeMap::from([(0, behind(1.))]);
        (scene.asset_data, scene.prepared) = Default::default();
        let motion = scene.motion.as_mut().unwrap();
        motion.art = None;
        motion.parts = (0..3).map(|i| (i, scene.primitives[i].clone())).collect();
        let mut worker = TreeCache::default();
        worker.prepare(&scene, scale).unwrap();
        scene
            .prepared
            .insert(scale.to_bits(), worker.frame.unwrap());
        scene
    }
    #[test]
    fn a_full_depth_fill_slide_copies_after_its_first_frame_and_equals_a_full_compose() {
        use bead_core::Edge::{Bottom, Left, Right, Top};
        // An opening that turns back after frame 7 (`turn`), and a fill with a border.
        let (open, close, turn, border) = ((true, false), (false, false), (true, true), true);
        for (edge, scale, (open, turn), border) in [
            (Top, 1.5, open, false),
            (Top, 1., close, false),
            (Right, 1.5, open, false),
            (Right, 1.25, close, false),
            (Bottom, 1.75, open, false),
            (Bottom, 1.5, close, false),
            (Left, 1., open, false),
            (Left, 1.75, close, false),
            (Top, 1.25, turn, false),
            (Right, 1.75, turn, false),
            (Bottom, 1.25, open, border),
            (Left, 1.5, close, border),
        ] {
            let border = border.then_some(([90, 90, 110, 255], 2.));
            let base = fill_slide(edge, (560., 400.), scale, border);
            let (w, h) = (
                (base.bounds.w * scale) as u32,
                (base.bounds.h * scale) as u32,
            );
            // Each frame owes its damage and the last frame's (a buffer back), as presented. The
            // reference composes each damage rect whole, with the guard before B0548 (`old`).
            let run = |(full, old): (bool, bool)| {
                let (mut renderer, mut damage) = (
                    TreeCpuRenderer::default(),
                    crate::damage::FrameDamage::default(),
                );
                let (mut bytes, mut last) = (vec![7u8; (w * h * 4) as usize], Vec::new());
                let (mut shown, mut served) = (Vec::new(), Vec::new());
                for step in 1..=12u16 {
                    let (opening, p) = match (open, turn && step > 7) {
                        (_, true) => (false, f32::from(14 - step) / 13.),
                        (true, _) => (true, f32::from(step) / 13.),
                        (false, _) => (false, 1. - f32::from(step) / 13.),
                    };
                    let mut scene = base.clone();
                    scene.panel_offset(p, opening);
                    renderer.prepare_on_ui(&scene, scale).unwrap();
                    let frame = renderer.prepared_frame().unwrap();
                    let regions = damage.update(&frame, scene.offset, 1., w, h).unwrap();
                    let before = (renderer.slide_steps[0], renderer.slide_why[3]);
                    for &region in regions.iter().chain(&last) {
                        renderer.whole = full;
                        renderer.repair_scratch.old_guard = old;
                        let target = ShmTarget {
                            bytes: &mut bytes,
                            width: w,
                            height: h,
                            scale,
                            format: PixelFormat::Bgra,
                        };
                        renderer.render(&scene, target, region).unwrap();
                    }
                    // Copied, or the damage missed the flat region (`why_off`): none of it composed.
                    served.push((renderer.slide_steps[0], renderer.slide_why[3]) != before);
                    shown.push(bytes.clone());
                    last = regions;
                }
                (renderer, shown, served)
            };
            let (renderer, shown, served) = run((false, false));
            let case = format!("{edge:?} s{scale} open={open} turn={turn} {border:?}");
            for (step, (a, b)) in shown.iter().zip(&run((true, true)).1).enumerate() {
                assert!(
                    a == b,
                    "{case} frame {}: differs from a full compose",
                    step + 1
                );
            }
            assert_eq!(renderer.slide_steps[2], 0, "{case}: the fill is flat");
            // The first frame has no copy yet; every later one (31 px deep or more) copies the flat
            // region it repaints.
            assert_eq!(renderer.slide_why[0], 1, "{case}: {:?}", renderer.slide_why);
            assert_eq!(served[1..], [true; 11], "{case}: {served:?}");
            // B0548: the same pieces with the old guard (radius × scale + 4 px on every side) took
            // over twice the scratch: an edge band takes in only the corner boxes it reaches. A
            // bordered fill keeps the old guard.
            let old = run((false, true)).0.repair_scratch.obtained;
            let new = renderer.repair_scratch.obtained;
            if border.is_some() {
                assert_eq!(new, old, "{case}: a bordered fill keeps the guard");
            } else {
                assert!(new * 2 < old, "{case}: {new} vs {old} scratch px");
            }
        }
    }
    /// B0584: slide frames (open and close, a border, fractional scales) paint the pixels from
    /// before every B0584 fix and B0592's split (`B0584_OFF`); a slide call draws its fillets
    /// outside the scratch.
    #[test]
    fn slide_frames_paint_the_pixels_from_before_b0584() {
        use bead_core::Edge::{Bottom, Left, Right, Top};
        for (edge, scale, open, border) in [
            (Right, 1.5, true, None),
            (Left, 1.25, false, None),
            (Bottom, 1., true, Some(([90, 90, 110, 255], 2.))),
            (Top, 2., false, None),
        ] {
            let base = fill_slide(edge, (560., 400.), scale, border);
            let run = |off: u8| {
                let mut renderer = TreeCpuRenderer::default();
                B0584_OFF.set(off);
                let case = (open, scale, 12);
                let (shown, _) = draw_art_slide(&mut renderer, &base, case, false, |_, _| {});
                B0584_OFF.set(0);
                (shown, renderer.repair_scratch.obtained)
            };
            let (new, old, lines) = (run(0), run(0x1f), run(4));
            let case = format!("{edge:?} s{scale} open={open} {border:?}");
            assert!(new.0 == old.0, "{case}: not the pixels from before");
            let (px, more) = (new.1, lines.1);
            assert!(px < more, "{case}: {px} vs {more} scratch px");
        }
    }
    /// B0592: a control-centre-sized slide (732 × 1206 px at 1.5) of a fill joined on its right:
    /// its side strip is wider than its leading corners' boxes, which only lengthen it, and it
    /// splits at their rows anyway, so its straight part takes the B0584 crop and row copy, with
    /// the pixels from before (`B0584_OFF`).
    #[test]
    fn a_control_slide_side_strip_takes_the_crop_and_the_row_copy() {
        let base = fill_slide(bead_core::Edge::Right, (424., 740.), 1.5, None);
        for open in [true, false] {
            let run = |off: u8| {
                let mut renderer = TreeCpuRenderer::default();
                B0584_OFF.set(off);
                let case = (open, 1.5, 6);
                let (shown, _) = draw_art_slide(&mut renderer, &base, case, false, |_, _| {});
                B0584_OFF.set(0);
                (shown, renderer.repair_scratch.obtained)
            };
            let new = run(0);
            assert!(
                new.0 == run(0x1f).0,
                "open={open}: not the pixels from before"
            );
            if open {
                // Scratch px (the opening, as profiled) with both fixes and without the row copy,
                // under this split and the one from before (16): the crop alone, and the row copy
                // on top of it, save more (the layer's own px count in all four).
                let px = [new.1, run(2).1, run(16).1, run(18).1];
                assert!(px[1] < px[3], "no crop {px:?}");
                assert!(px[3] - px[2] < px[1] - px[0], "no row copy {px:?}");
            }
        }
    }
    #[test]
    fn an_open_slide_saves_each_flat_pixel_once() {
        // B0569: the copy lives in layer space, so a frame saves only the band it composed and a
        // slide that turns back after frame 7 finds its pixels already there.
        for (edge, scale) in [(bead_core::Edge::Top, 1.), (bead_core::Edge::Right, 1.5)] {
            let base = fill_slide(edge, (560., 400.), scale, None);
            let (w, h) = (
                (base.bounds.w * scale) as u32,
                (base.bounds.h * scale) as u32,
            );
            let run = |full: bool| {
                let mut renderer = TreeCpuRenderer::default();
                let mut bytes = vec![7u8; (w * h * 4) as usize];
                let (mut shown, mut saved, mut kept) = (Vec::new(), Vec::new(), 0);
                for step in 1..=12u16 {
                    let (opening, p) = if step > 7 {
                        (false, f32::from(14 - step) / 13.)
                    } else {
                        (true, f32::from(step) / 13.)
                    };
                    let mut scene = base.clone();
                    scene.panel_offset(p, opening);
                    renderer.prepare_on_ui(&scene, scale).unwrap();
                    renderer.whole = full;
                    let target = ShmTarget {
                        bytes: &mut bytes,
                        width: w,
                        height: h,
                        scale,
                        format: PixelFormat::Bgra,
                    };
                    renderer.render(&scene, target, Damage::full(w, h)).unwrap();
                    shown.push(bytes.clone());
                    saved.push(renderer.slide_px[1]);
                    if let Some(copy) = &renderer.slide_copy {
                        kept = kept.max(u64::from(copy.rect.w) * u64::from(copy.rect.h));
                    }
                }
                (renderer, shown, saved, kept)
            };
            let (renderer, shown, saved, kept) = run(false);
            assert!(
                shown == run(true).1,
                "{edge:?}: differs from a full compose"
            );
            assert!(
                saved[11] > 0 && saved[11] <= kept * 2,
                "{edge:?}: saved {saved:?} px for a copy of {kept}"
            );
            assert!(
                saved[11] - saved[6] <= kept / 2,
                "{edge:?}: the way back saved {saved:?} of {kept}"
            );
            assert_eq!(
                renderer.slide_why[4], 0,
                "{edge:?}: {:?}",
                renderer.slide_why
            );
        }
    }
    #[test]
    #[ignore = "timing, in release: the B0442 night checks print it"]
    fn cpu_slide_step_paint_time() {
        for (name, edge, size) in [
            ("launcher", bead_core::Edge::Bottom, (1100., 590.)),
            ("control", bead_core::Edge::Right, (440., 1016.)),
        ] {
            for scale in [1., 1.5] {
                let base = art_slide(edge, size, true, scale);
                for full in [false, true] {
                    let mut renderer = TreeCpuRenderer::default();
                    let (_, mut times) =
                        draw_art_slide(&mut renderer, &base, (true, scale, 36), full, |_, _| {});
                    times.remove(0);
                    times.sort_by(f64::total_cmp);
                    let at = |q: usize| times[(times.len() * q / 100).min(times.len() - 1)];
                    let [copy, whole, unproven] = renderer.slide_steps;
                    println!(
                        "CPU_SLIDE_STEP case={name} scale={scale} surface={}x{} path={} frames={} p50_ms={:.3} p95_ms={:.3} max_ms={:.3} copy={copy} full={whole} unproven={unproven}",
                        (base.bounds.w * scale) as u32,
                        (base.bounds.h * scale) as u32,
                        if full { "full" } else { "copy" },
                        times.len(),
                        at(50),
                        at(95),
                        at(100)
                    );
                }
            }
        }
    }
    /// B0451: a host chat panel's shape: the joined-frame art is the reveal part, with a clip of its
    /// own (the host leaves the frame strips to them), over an overflowing scroll list (icons, texts,
    /// radial dots) and a scrollbar thumb last. Its worker frame is baked at `baked`.
    fn host_panel(baked: f32) -> Scene {
        let (w, h) = (360., 480.);
        let body = Rect::new(0., 0., w, h);
        let draw: Arc<dyn Fn(Rect, Option<Rect>) -> crate::RevealFrame + Send + Sync> = Arc::new(
            move |rev, crop| {
                let r =
                    crop.unwrap_or(Rect::new(rev.x - 32., rev.y - 2., rev.w + 64., rev.h + 34.));
                let svg = format!(
                    "<svg xmlns='http://www.w3.org/2000/svg' width='{}' height='{}' viewBox='{} {} {} {}'>\
                     <rect x='{}' y='{}' width='{}' height='{}' rx='12' fill='#1e1e28'/></svg>",
                    r.w, r.h, r.x, r.y, r.w, r.h, rev.x, rev.y, rev.w, rev.h
                );
                (r, Arc::from(svg.into_bytes()))
            },
        );
        let (open_rect, open_svg) = draw(body, None);
        let icon = "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'>\
                    <circle cx='8' cy='8' r='6' fill='#80c0f0'/></svg>";
        let text = |rect, text: String| Primitive::Text {
            rect,
            text,
            family: "IBM Plex Sans".into(),
            size: 11.,
            color: [230, 230, 240, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        };
        let mut primitives = vec![
            Primitive::image(open_rect, "open.svg"),
            text(Rect::new(16., 20., 200., 20.), "Chats".into()),
        ];
        let clip = Rect::new(16., 80., w - 32., 320.);
        let offset = 120.5;
        for i in 0..16_u8 {
            let y = clip.y + 48. * f32::from(i) - offset;
            primitives.push(Primitive::image(
                Rect::new(20., y + 12., 16., 16.),
                "icon.svg",
            ));
            primitives.push(text(Rect::new(44., y + 6., 220., 16.), format!("Chat {i}")));
            primitives.push(text(
                Rect::new(44., y + 24., 220., 14.),
                format!("{i} min ago"),
            ));
            primitives.push(Primitive::Rounded {
                rect: Rect::new(w - 44., y + 18., 12., 12.),
                radius: 6.,
                fill: [0; 4],
                border: None,
                radial: Some(Arc::from(vec![layer(0.5, 0.5, 0.5, 0.5, RED, RED_CLEAR)])),
            });
        }
        let end = primitives.len();
        let thumb = Rect::new(w - 22., clip.y + 40., 4., 120.);
        primitives.push(Primitive::rounded(thumb, 2., [200, 200, 210, 160]));
        let mut scene = Scene::empty(w + 64., h + 64.);
        (scene.bounds, scene.offset, scene.width) =
            (Rect::new(-32., -32., w + 64., h + 64.), (32., 32.), w);
        scene.font_files = vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        scene.asset_data = BTreeMap::from([
            ("open.svg".into(), open_svg),
            ("icon.svg".into(), Arc::from(icon.as_bytes())),
        ]);
        scene.resource_revision = 1;
        scene.clips = (2..=end).map(|index| (index, clip)).collect();
        scene.clips.insert(0, Rect::new(2., 2., 4000., 4000.));
        let plane = crate::ScrollPlane {
            offset,
            limit: 48. * 16. - clip.h,
            clip,
            interest: clip,
            ready: (offset, offset + clip.h),
        };
        let scene_layer =
            |id: &str, parent: Option<&str>, own, subtree_end, bounds, scroll| crate::SceneLayer {
                id: id.into(),
                parent: parent.map(Into::into),
                own,
                subtree_end,
                bounds,
                scroll,
            };
        let content = Rect::new(clip.x, clip.y - offset, clip.w, 48. * 16.);
        scene.layers = vec![
            scene_layer("panel", None, 0..2, 2, body, None),
            scene_layer("list", None, 2..2, end, clip, Some(plane)),
            scene_layer("rows", Some("list"), 2..end, end, content, None),
            scene_layer("@scrollbar:list", None, end..end + 1, end + 1, thumb, None),
        ];
        scene.primitives = primitives;
        scene.motion = Some(crate::Motion {
            id: "chat".into(),
            open: true,
            duration: 0.24,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Left,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![(0, scene.primitives[0].clone())],
            art: Some(crate::RevealArt {
                body,
                index: 0,
                contour: None,
                draw,
            }),
            body: Some(body),
            origin: None,
        });
        scene.reveal(1.);
        let mut worker = TreeCache::default();
        worker.prepare(&scene, baked).unwrap();
        scene
            .prepared
            .insert(baked.to_bits(), worker.frame.unwrap());
        scene
    }
    /// B0451: `host_panel` staged on main at rest, then 12 opening poses posed in place as the
    /// presenter poses them; main's raster builds per pose.
    fn host_slide(scale: f32, baked: f32) -> Vec<usize> {
        let mut renderer = TreeCpuRenderer::default();
        let mut posed = host_panel(baked);
        // Without a frame at this scale the staging waits for an off-main CPU preparation.
        let _ = renderer.prepare_on_ui(&posed, scale);
        (1..=12_u16)
            .map(|step| {
                let builds = renderer.raster_builds();
                posed.panel_offset(f32::from(step) / 13., true);
                renderer.prepare_on_ui(&posed, scale).unwrap();
                renderer.raster_builds().saturating_sub(builds)
            })
            .collect()
    }
    #[test]
    fn a_host_art_slide_builds_on_main_only_without_a_worker_frame_at_its_scale() {
        for (scale, other) in [(1_f32, 1.5), (1.5, 1.)] {
            let builds = host_slide(scale, scale);
            assert_eq!(
                builds, [0; 12],
                "s{scale}: the worker frame serves every pose"
            );
            // A scene baked at another scale (B0451: a reopening panel's, at 1): main prepares each
            // pose itself, and the art drawn for that pose is a new raster every frame.
            let builds = host_slide(scale, other);
            assert!(builds[1..].iter().all(|b| *b >= 1), "s{scale}: {builds:?}");
        }
    }
    #[test]
    fn a_scene_changing_mid_slide_repairs_only_its_changed_content_in_the_layer() {
        let (w, h) = (396u32, 246 + 120);
        let draw = |renderer: &mut TreeCpuRenderer, scene: &Scene| {
            let mut bytes = vec![7u8; (w * h * 4) as usize];
            renderer.prepare_on_ui(scene, 1.5).unwrap();
            renderer
                .render(
                    scene,
                    ShmTarget {
                        bytes: &mut bytes,
                        width: w,
                        height: h,
                        scale: 1.5,
                        format: PixelFormat::Rgba,
                    },
                    Damage::full(w, h),
                )
                .unwrap();
            bytes
        };
        for open in [true, false] {
            let mut renderer = TreeCpuRenderer::default();
            draw(&mut renderer, &sliding_panel(open, 0.25));
            let mut changed = sliding_panel(open, 0.5);
            changed.primitives[3] = Primitive::Rounded {
                rect: Rect::new(30., 30., 90., 40.),
                radius: 6.,
                fill: [20, 160, 90, 255],
                border: None,
                radial: None,
            };
            let repaired = draw(&mut renderer, &changed);
            assert_eq!(renderer.slide_layer_builds, 1, "open={open}");
            assert_eq!(renderer.slide_layer_repairs, 1, "open={open}");
            let fresh = draw(&mut TreeCpuRenderer::default(), &changed);
            assert!(
                repaired == fresh,
                "open={open}: repaired layer differs from a fresh flatten"
            );
        }
    }
    #[test]
    fn an_opening_settles_from_its_background_paint_pixel_for_pixel() {
        let (w, h) = (396u32, 246 + 120);
        let draw = |renderer: &mut TreeCpuRenderer, scene: &Scene, damage: Damage| {
            let mut bytes = vec![7u8; (w * h * 4) as usize];
            renderer.prepare_on_ui(scene, 1.5).unwrap();
            renderer
                .render(
                    scene,
                    ShmTarget {
                        bytes: &mut bytes,
                        width: w,
                        height: h,
                        scale: 1.5,
                        format: PixelFormat::Rgba,
                    },
                    damage,
                )
                .unwrap();
            bytes
        };
        let base = sliding_panel(true, 0.25);
        let pose = |progress: f32| {
            let mut scene = base.clone();
            scene.panel_offset(progress, true);
            scene
        };
        let mut renderer = TreeCpuRenderer::default();
        for progress in [0.25, 0.5, 0.75] {
            draw(&mut renderer, &pose(progress), Damage::full(w, h));
        }
        assert_eq!(
            renderer.settled_builds, 1,
            "one background paint per opening"
        );
        while !renderer
            .settled
            .as_ref()
            .and_then(|settled| settled.job.as_ref())
            .is_some_and(|job| job.is_finished())
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let settled = pose(1.);
        for damage in [
            Damage::full(w, h),
            Damage {
                x: 13,
                y: 21,
                w: 200,
                h: 90,
            },
        ] {
            let served = draw(&mut renderer, &settled, damage);
            let direct = draw(&mut TreeCpuRenderer::default(), &settled, damage);
            assert!(
                served == direct,
                "{damage:?}: settled paint differs from direct paint"
            );
        }
        assert_eq!(renderer.settled_repairs, 2);
    }
    /// B0511: every pose here is a freshly prepared, identical scene (a re-install mid-slide), so the rest frame is
    /// a different frame object with the same content; it is still served from the opening's background paint.
    #[test]
    fn an_identical_scene_installed_mid_slide_still_settles_from_its_background_paint() {
        let (w, h) = (396u32, 246 + 120);
        let draw = |renderer: &mut TreeCpuRenderer, scene: &Scene| {
            let mut bytes = vec![7u8; (w * h * 4) as usize];
            renderer.prepare_on_ui(scene, 1.5).unwrap();
            let target = ShmTarget {
                bytes: &mut bytes,
                width: w,
                height: h,
                scale: 1.5,
                format: PixelFormat::Rgba,
            };
            renderer.render(scene, target, Damage::full(w, h)).unwrap();
            bytes
        };
        let mut renderer = TreeCpuRenderer::default();
        for progress in [0.25, 0.5, 0.75] {
            draw(&mut renderer, &sliding_panel(true, progress));
        }
        assert_eq!(
            renderer.settled_builds, 1,
            "one background paint per opening"
        );
        while !renderer
            .settled
            .as_ref()
            .and_then(|settled| settled.job.as_ref())
            .is_some_and(|job| job.is_finished())
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let settled = sliding_panel(true, 1.);
        let painted = &renderer.settled.as_ref().unwrap().frame;
        assert!(
            !Arc::ptr_eq(painted, &settled.prepared[&1.5f32.to_bits()]),
            "a new frame"
        );
        let served = draw(&mut renderer, &settled);
        let direct = draw(&mut TreeCpuRenderer::default(), &settled);
        assert!(served == direct, "settled paint differs from direct paint");
        assert_eq!(
            renderer.settled_repairs, 1,
            "served from the background paint"
        );
    }
    #[test]
    fn compact_svg_upload_reconstructs_exact_dense_pixels() {
        let mut scene = scene();
        scene.asset_data.clear();
        scene.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="256"><defs><linearGradient id="rim"><stop stop-color="#123456"/><stop offset="1" stop-color="#abcdef"/></linearGradient></defs><path fill="url(#rim)" fill-rule="evenodd" d="M0 0H512V256H0Z M32 32V224H480V32Z"/></svg>"##[..]));
        scene.primitives[0] = Primitive::Image {
            opacity: 1.,
            rect: Rect::new(2., 2., 512., 256.),
            path: "proof.svg".into(),
            blur: 0.,
            fit: crate::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        };
        let mut dense = TreeCache::default();
        dense.prepare(&scene, 1.5).unwrap();
        let expected = &dense.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap()
            .pixels;
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.5).unwrap();
        let payload = worker.frame.as_ref().unwrap().items[0]
            .image
            .as_ref()
            .unwrap();
        let upload = payload.take_upload().unwrap();
        let compact = payload.compact.lock().unwrap();
        let layout = compact.as_ref().expect("large uniform SVG compacts");
        let mut rebuilt = Pixmap::new(payload.width, payload.height).unwrap();
        for fill in &layout.fills {
            for y in fill.rect.y..fill.rect.y + fill.rect.h {
                for x in fill.rect.x..fill.rect.x + fill.rect.w {
                    let at = ((y * payload.width + x) * 4) as usize;
                    rebuilt.data_mut()[at..at + 4].copy_from_slice(&fill.color);
                }
            }
        }
        for region in &layout.regions {
            for y in 0..region.source.h {
                let source =
                    (((region.atlas.y + y) * upload.pixels.width() + region.atlas.x) * 4) as usize;
                let dest = (((region.source.y + y) * payload.width + region.source.x) * 4) as usize;
                let len = region.source.w as usize * 4;
                rebuilt.data_mut()[dest..dest + len]
                    .copy_from_slice(&upload.pixels.data()[source..source + len]);
            }
        }
        assert_eq!(rebuilt.data(), expected.data());
        assert!(upload.pixels.data().len() < expected.data().len());
    }
    #[test]
    fn upload_policy_keeps_reshaped_reveal_art_on_the_exact_dense_path() {
        let mut scene = scene();
        scene.motion = Some(crate::Motion {
            id: "test".into(),
            open: true,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![(0, scene.primitives[0].clone())],
            art: None,
            body: None,
            origin: None,
        });
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.).unwrap();
        let item = &worker.frame.as_ref().unwrap().items[0];
        assert!(item.raster.is_some());
        assert!(item.image.is_none());
    }
    #[test]
    fn deferred_upload_prepares_recipes_without_decoded_pixels() {
        let mut cache = TreeCache::default().with_image_policy(ImagePolicy::DeferredUpload);
        cache.prepare(&scene(), 1.).unwrap();
        let frame = cache.frame.as_ref().unwrap();
        let payload = frame.items[0].image.as_ref().unwrap();
        assert!(payload.pending());
        assert!(frame.items[0].raster.is_none());
        assert!(payload.upload.lock().unwrap().is_none());
        payload.prepare().unwrap();
        assert!(!payload.pending());
    }
    #[test]
    fn compact_replacement_uses_bounded_scratch_while_active_gpu_is_held() {
        let _serial = LARGE_RASTER_TESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut scene = scene();
        scene.asset_data.clear();
        scene.primitives[0] = Primitive::Image {
            opacity: 1.,
            rect: Rect::new(0., 0., 2300., 2200.),
            path: "proof.svg".into(),
            blur: 0.,
            fit: crate::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        };
        scene.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="2300" height="2200"><rect width="2300" height="2200" fill="#123456"/></svg>"##[..]));
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.).unwrap();
        let old = worker.frame.clone().unwrap();
        let payload = old.items[0].image.as_ref().unwrap();
        drop(payload.take_upload().unwrap());
        let gpu = payload.budget.reserve(28 * bead_core::cache::MIB).unwrap();
        let scratch = payload.scratch_budget.clone();
        let retained = payload.budget.clone();
        scene.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="2300" height="2200"><rect width="2300" height="2200" fill="#654321"/></svg>"##[..]));
        worker
            .prepare(&scene, 1.)
            .expect("large SVG target scratch must not consume retained headroom");
        let accepted = worker.frame.clone().unwrap();
        let upload = accepted.items[0]
            .image
            .as_ref()
            .unwrap()
            .upload
            .lock()
            .unwrap();
        assert!(upload.as_ref().unwrap().pixels.data().len() < 2 * bead_core::cache::MIB);
        drop(upload);
        assert_eq!(scratch.used(), 0);
        assert!(retained.used() <= 40 * bead_core::cache::MIB);
        // Every tile of this gradient is nonuniform, so retaining the dense
        // candidate would exceed the view ceiling beside the active textures.
        scene.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="2300" height="2200"><defs><linearGradient id="g"><stop stop-color="#123456"/><stop offset="1" stop-color="#abcdef"/></linearGradient></defs><rect width="2300" height="2200" fill="url(#g)"/></svg>"##[..]));
        assert!(worker.prepare(&scene, 1.).is_err());
        assert!(Arc::ptr_eq(&accepted, worker.frame.as_ref().unwrap()));
        assert_eq!(scratch.used(), 0);
        assert!(retained.used() <= 40 * bead_core::cache::MIB);
        drop(gpu);
    }
    #[test]
    fn encoded_assets_are_charged_once_and_follow_held_frames_including_unused_assets() {
        let mut scene = scene();
        let encoded = scene.asset_data.values().next().unwrap().clone();
        scene
            .asset_data
            .insert("unused-alias.png".into(), encoded.clone());
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::DeferredUpload);
        worker.prepare(&scene, 1.).unwrap();
        let first = worker.frame.clone().unwrap();
        assert_eq!(first._assets.len(), 2);
        assert!(Arc::ptr_eq(&first._assets[0], &first._assets[1]));
        assert!(Arc::ptr_eq(
            &first._assets[0],
            &first.items[0].image.as_ref().unwrap().encoded
        ));
        assert_eq!(
            first._assets[0]._charge.bytes(),
            encoded.len() + std::mem::size_of::<AssetLease>()
        );
        worker.prepare(&scene, 1.).unwrap();
        let second = worker.frame.clone().unwrap();
        assert!(Arc::ptr_eq(&first._assets[0], &second._assets[0]));
        let retained = worker.resource_budget.as_ref().unwrap().clone();
        let before = retained.used();
        scene.asset_data.insert(
            "unused-alias.png".into(),
            Arc::from(vec![0u8; bead_core::cache::MIB]),
        );
        worker.prepare(&scene, 1.).unwrap();
        let third = worker.frame.clone().unwrap();
        assert!(retained.used() >= before + bead_core::cache::MIB);
        let previous = worker.frame.clone().unwrap();
        scene.asset_data.insert(
            "unused-alias.png".into(),
            Arc::from(vec![0u8; 40 * bead_core::cache::MIB]),
        );
        assert!(worker.prepare(&scene, 1.).is_err());
        assert!(Arc::ptr_eq(&previous, worker.frame.as_ref().unwrap()));
        drop(previous);
        drop(worker);
        assert!(
            retained.used() >= bead_core::cache::MIB,
            "unused encoded asset remains charged through its held frame"
        );
        drop(first);
        drop(second);
        drop(third);
        assert_eq!(retained.used(), 0);
    }
    #[test]
    fn native_view_budget_is_shared_with_held_frames() {
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene(), 1.).unwrap();
        let frame = worker.frame.clone().unwrap();
        let payload = frame.items[0].image.clone().unwrap();
        let budget = payload.budget.clone();
        let available = 40 * bead_core::cache::MIB - budget.used();
        let gpu = payload.budget.reserve(available).unwrap();
        assert!(payload.budget.reserve(1).is_err());
        assert!(
            frame
                ._accounting
                .as_ref()
                .unwrap()
                .reserve_related(1)
                .is_err()
        );
        drop(worker);
        assert!(budget.used() > gpu.bytes(), "held frame remains admitted");
        drop(payload);
        drop(frame);
        assert_eq!(budget.used(), gpu.bytes());
        drop(gpu);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn upload_payload_consumption_reuse_and_worker_rehydration() {
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        let scene = scene();
        worker.prepare(&scene, 1.5).unwrap();
        let frame = worker.frame.clone().unwrap();
        assert!(frame.items[0].raster.is_none());
        let payload = frame.items[0].image.clone().unwrap();
        let pixels = payload.take_upload().unwrap();
        let expected = pixels.pixels.data().to_vec();
        let budget = payload.budget.clone();
        let nonpixel_bytes = budget.used() - expected.len();
        drop(pixels);
        assert_eq!(budget.used(), nonpixel_bytes);
        assert!(payload.pending());
        worker.prepare(&scene, 1.5).unwrap();
        assert!(Arc::ptr_eq(
            &payload,
            worker.frame.as_ref().unwrap().items[0]
                .image
                .as_ref()
                .unwrap()
        ));
        assert!(
            payload.pending(),
            "normal prepare must not decode a consumed GPU hit"
        );
        let nonpixel_bytes = budget.used();
        std::thread::scope(|scope| {
            scope.spawn(|| payload.prepare().unwrap()).join().unwrap();
        });
        assert_eq!(payload.take_upload().unwrap().pixels.data(), expected);
        assert_eq!(budget.used(), nonpixel_bytes);
        payload.prepare().unwrap();
        drop(worker);
        assert!(
            budget.used() > expected.len(),
            "held frame owns upload pixels and metadata"
        );
        drop(payload);
        drop(frame);
        assert_eq!(budget.used(), 0);
    }
    /// B0276: `radius` clips the baked image on the dense (CPU) and the upload (GPU) paths alike.
    #[test]
    fn image_radius_clips_corners_on_dense_and_upload_paths() {
        let plain = scene();
        let mut round = scene();
        if let Primitive::Image { radius, .. } = &mut round.primitives[0] {
            *radius = 3.;
        }
        let corner_and_centre = |pix: &Pixmap| {
            let (w, h) = (pix.width(), pix.height());
            let at = |x: u32, y: u32| pix.pixel(x, y).unwrap();
            (at(0, 0), at(w / 2, h / 2), at(w / 2, 0))
        };
        let mut dense = TreeCache::default();
        dense.prepare(&plain, 1.).unwrap();
        let flat = corner_and_centre(
            &dense.frame.as_ref().unwrap().items[0]
                .raster
                .as_ref()
                .unwrap()
                .pixels,
        );
        dense.prepare(&round, 1.).unwrap();
        let cpu = corner_and_centre(
            &dense.frame.as_ref().unwrap().items[0]
                .raster
                .as_ref()
                .unwrap()
                .pixels,
        );
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&round, 1.).unwrap();
        let payload = worker.frame.as_ref().unwrap().items[0]
            .image
            .as_ref()
            .unwrap();
        payload.prepare().unwrap();
        let gpu = corner_and_centre(&payload.take_upload().unwrap().pixels);
        assert!(cpu.0.alpha() < 96, "corner pixel is outside the radius");
        assert_ne!(flat.0.alpha(), 0, "unclipped image keeps its corner");
        assert_eq!(cpu.1, flat.1, "interior unchanged");
        assert_eq!(cpu.2, flat.2, "straight edge midpoint unchanged");
        assert_eq!(gpu, cpu, "upload and dense paths clip identically");
    }
    #[test]
    fn upload_frames_materialize_for_cpu_and_invalid_assets_draw_nothing() {
        let mut scene = scene();
        if let Primitive::Image { clip_polygon, .. } = &mut scene.primitives[0] {
            *clip_polygon = Some(vec![[0., 0.], [1., 0.], [0.5, 1.]]);
        }
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.5).unwrap();
        let previous = worker.frame.clone().unwrap();
        let expected = previous.items[0]
            .image
            .as_ref()
            .unwrap()
            .take_upload()
            .unwrap()
            .pixels;
        scene.prepared.insert(1.5_f32.to_bits(), previous.clone());
        let mut cpu = TreeCache::default();
        cpu.prepare(&scene, 1.5).unwrap();
        let dense = cpu.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap();
        assert_eq!(dense.pixels.data(), expected.data());
        scene.prepared.clear();
        scene
            .asset_data
            .insert("proof.png".into(), Arc::from(&b"invalid image"[..]));
        // B0545: the bake goes on and the invalid image draws nothing; it kept the old frame before.
        worker.prepare(&scene, 1.5).unwrap();
        let item = &worker.frame.as_ref().unwrap().items[0];
        assert!(item.image.as_ref().unwrap().failure().is_some());
    }
    #[test]
    fn prepared_frame_keeps_raster_charge_after_lookup_drop() {
        let mut cache = TreeCache::default();
        cache.prepare(&scene(), 1.).unwrap();
        let budget = cache.raster_budget.as_ref().unwrap().clone();
        let held = cache.frame.as_ref().unwrap().clone();
        let bytes = budget.used();
        assert!(bytes > 0);
        drop(cache);
        assert_eq!(budget.used(), bytes);
        drop(held);
        assert_eq!(budget.used(), 0);
    }
    #[test]
    fn scale_retirement_releases_old_rasters_after_the_presented_frame() {
        let mut cache = TreeCache::default();
        let scene = scene();
        cache.prepare(&scene, 1.5).unwrap();
        let held = cache.frame.as_ref().unwrap().clone();
        let raster = held.items[0].raster.as_ref().unwrap();
        let old = Arc::downgrade(raster);
        let pixels = raster.pixels.data().to_vec();
        cache.retain_scales(&[1.25]);
        cache.prepare(&scene, 1.25).unwrap();
        assert_eq!(cache.frame.as_ref().unwrap().scale, 1.25);
        assert!(
            old.upgrade().is_some(),
            "presented frame still owns its raster"
        );
        drop(held);
        assert!(old.upgrade().is_none(), "retired scale is no longer cached");
        cache.retain_scales(&[1.5]);
        cache.prepare(&scene, 1.5).unwrap();
        assert_eq!(
            cache.frame.as_ref().unwrap().items[0]
                .raster
                .as_ref()
                .unwrap()
                .pixels
                .data(),
            pixels.as_slice(),
            "returning to the original scale preserves pixels"
        );
    }
    #[test]
    fn imported_frame_releases_obsolete_local_fallback_caches() {
        let mut display = TreeCache::default();
        display.prepare(&scene(), 1.5).unwrap();
        let old = Arc::downgrade(
            display.frame.as_ref().unwrap().items[0]
                .raster
                .as_ref()
                .unwrap(),
        );
        let mut worker = TreeCache::default();
        let mut ready = scene();
        worker.prepare(&ready, 1.5).unwrap();
        let imported = worker.frame.as_ref().unwrap().clone();
        ready.prepared.insert(1.5_f32.to_bits(), imported.clone());
        display.prepare(&ready, 1.5).unwrap();
        assert!(
            old.upgrade().is_none(),
            "startup fallback is no longer retained"
        );
        assert!(Arc::ptr_eq(display.frame.as_ref().unwrap(), &imported));
        assert_eq!(display.raster_budget.as_ref().unwrap().used(), 0);
        assert_eq!(display.node_budget.as_ref().unwrap().used(), 0);
    }
    // These tests share the process-wide admission cap.
    static LARGE_RASTER_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn large_imported_frame(budget: &bead_core::cache::Budget, count: usize) -> Arc<Frame> {
        let items = (0..count)
            .map(|index| {
                let pixels = Arc::new(Pixmap::new(3000, 3000).unwrap());
                let charge = budget.reserve(pixels.data().len()).unwrap();
                Item {
                    image: None,
                    id: format!("large-{index}"),
                    primitive: Primitive::Rounded {
                        rect: Rect::new(0., 0., 3000., 3000.),
                        radius: 0.,
                        fill: [0; 4],
                        border: None,
                        radial: None,
                    },
                    clip: None,
                    raster: Some(Arc::new(Raster {
                        changed: Damage::full(3000, 3000),
                        pixels,
                        origin: (0, 0),
                        key: index as u64,
                        base_key: None,
                        stretch: None,
                        _charge: charge,
                    })),
                }
            })
            .collect();
        Arc::new(Frame {
            native_resource_budget: None,
            _assets: Vec::new(),
            items,
            scale: 1.5,
            key: count as u64,
            layer_count: count,
            layers: Vec::new(),
            edges: Vec::new(),
            _accounting: None,
        })
    }
    #[test]
    fn imported_replacement_allows_live_overlap_and_retires_charge_after_last_frame() {
        let _serial = LARGE_RASTER_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        let budget = bead_core::cache::Budget::new("test-raster-overlap", LIVE_RASTER_LIMIT);
        let old = large_imported_frame(&budget, 1);
        let old_bytes = budget.used();
        let mut cache = TreeCache {
            raster_budget: Some(budget.clone()),
            frame: Some(old.clone()),
            ..TreeCache::default()
        };
        let candidate = large_imported_frame(&budget, 1);
        let mut scene = scene();
        scene.prepared.insert(1.5_f32.to_bits(), candidate.clone());
        cache.prepare(&scene, 1.5).unwrap();
        assert!(Arc::ptr_eq(cache.frame.as_ref().unwrap(), &candidate));
        assert!(budget.used() > STEADY_RASTER_LIMIT);
        assert!(budget.used() > old_bytes);
        assert!(budget.used() <= LIVE_RASTER_LIMIT);
        drop(old);
        assert_eq!(budget.used(), old_bytes);
    }
    #[test]
    fn normal_bake_replacement_allows_live_overlap_and_reuses_candidate_pixels() {
        let _serial = LARGE_RASTER_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        let mut scene = scene();
        scene.asset_data.clear();
        scene.width = 2000.;
        scene.bounds = Rect::new(0., 0., 2000., 2000.);
        // A raster box (B0331): a CPU shadow this size is one small template (B0428). The plain
        // box after it keeps it out of the fill-tail path, which rebuilds trailing boxes as fills.
        scene.primitives = vec![
            Primitive::Rounded {
                rect: Rect::new(0., 0., 2000., 2000.),
                radius: 35.,
                fill: [30, 40, 50, 200],
                border: None,
                radial: Some(Arc::from(Vec::new())),
            },
            Primitive::rounded(Rect::new(0., 0., 1., 1.), 0., [0; 4]),
        ];
        scene.layers = vec![crate::SceneLayer {
            id: "large-shadow".into(),
            parent: None,
            own: 0..1,
            subtree_end: 1,
            bounds: scene.bounds,
            scroll: None,
        }];
        let mut cache = TreeCache::default();
        cache.prepare(&scene, 1.5).unwrap();
        let old_frame = cache.frame.as_ref().unwrap().clone();
        let old_raster = old_frame.items[0].raster.as_ref().unwrap().clone();
        let old_raster_weak = Arc::downgrade(&old_raster);
        let old_pixels = old_raster.pixels.data().to_vec();
        let mut replacement = scene.clone();
        let Primitive::Rounded { radius, .. } = &mut replacement.primitives[0] else {
            unreachable!();
        };
        *radius = 37.;
        cache.prepare(&replacement, 1.5).unwrap();
        let new_frame = cache.frame.as_ref().unwrap().clone();
        let new_raster = new_frame.items[0].raster.as_ref().unwrap().clone();
        let budget = cache.raster_budget.as_ref().unwrap().clone();
        assert!(!Arc::ptr_eq(&old_raster, &new_raster));
        assert_ne!(old_pixels, new_raster.pixels.data());
        let overlap_bytes = budget.used();
        assert!(overlap_bytes > STEADY_RASTER_LIMIT);
        assert!(overlap_bytes <= LIVE_RASTER_LIMIT);

        drop(old_frame);
        drop(old_raster);
        assert!(old_raster_weak.upgrade().is_none());
        assert!(budget.used() < overlap_bytes);
        let before_reuse = new_raster.clone();
        cache.prepare(&replacement, 1.5).unwrap();
        assert!(Arc::ptr_eq(
            &before_reuse,
            cache.frame.as_ref().unwrap().items[0]
                .raster
                .as_ref()
                .unwrap()
        ));
    }
    #[test]
    fn entry_cap_failure_keeps_the_previous_frame() {
        let mut cache = TreeCache::default();
        let previous_scene = scene();
        cache.prepare(&previous_scene, 1.).unwrap();
        let previous = cache.frame.as_ref().unwrap().clone();
        let previous_pixels = frame_pixels(&previous, &previous_scene, 1.);

        let mut replacement = scene();
        let Primitive::Image { rect, .. } = &replacement.primitives[0] else {
            unreachable!();
        };
        let image = Primitive::Image {
            opacity: 1.,
            rect: *rect,
            path: "proof.png".into(),
            blur: 0.,
            fit: crate::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        };
        replacement.primitives = (0..1025)
            .map(|index| {
                let mut primitive = image.clone();
                if let Primitive::Image { rect, .. } = &mut primitive {
                    rect.x = index as f32 * 8.;
                }
                primitive
            })
            .collect();
        replacement.layers = (0..1025)
            .map(|index| crate::SceneLayer {
                id: format!("row-{index}").into(),
                parent: None,
                own: index..index + 1,
                subtree_end: index + 1,
                bounds: Rect::new(index as f32 * 8., 0., 8., 8.),
                scroll: None,
            })
            .collect();

        assert!(cache.prepare(&replacement, 1.).is_err());
        assert!(Arc::ptr_eq(cache.frame.as_ref().unwrap(), &previous));
        assert_eq!(
            frame_pixels(cache.frame.as_ref().unwrap(), &previous_scene, 1.),
            previous_pixels,
            "failed replacement keeps the last accepted pixels"
        );
    }
    #[test]
    fn oversized_imported_replacement_keeps_previous_frame() {
        let _serial = LARGE_RASTER_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        let budget = bead_core::cache::Budget::new("test-raster-oversize", LIVE_RASTER_LIMIT);
        let old = large_imported_frame(&budget, 1);
        let mut cache = TreeCache {
            raster_budget: Some(budget.clone()),
            frame: Some(old.clone()),
            ..TreeCache::default()
        };
        let previous = cache.frame.as_ref().unwrap().clone();
        let candidate = large_imported_frame(&budget, 2);
        let mut scene = scene();
        scene.prepared.insert(1.5_f32.to_bits(), candidate);
        assert!(cache.prepare(&scene, 1.5).is_err());
        assert!(Arc::ptr_eq(cache.frame.as_ref().unwrap(), &previous));
        assert!(Arc::ptr_eq(&old, &previous));
    }
    #[test]
    fn content_keys_change_with_one_field_and_one_font_file() {
        // B0570: the shared fixed-seed hasher still keys each hashed field.
        let mut view = scene();
        view.layers.clear();
        view.font_files = vec!["a.ttf".into(), "b.ttf".into()];
        view.primitives = vec![Primitive::Text {
            rect: Rect::new(0., 0., 64., 24.),
            text: "same".into(),
            family: "IBM Plex Sans".into(),
            size: 14.,
            color: [255, 255, 255, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        }];
        let keys = |view: &Scene| {
            let raster = signature(view, &view.primitives[0], 1., &mut BTreeMap::new());
            (raster, SnapshotFingerprint::content_hash(view, 1.))
        };
        let base = keys(&view);
        assert_eq!(keys(&view.clone()), base, "deterministic");
        let mut field = view.clone();
        if let Primitive::Text { weight, .. } = &mut field.primitives[0] {
            *weight = 401;
        }
        let mut font = view.clone();
        font.font_files[1] = "c.ttf".into();
        for (what, changed) in [("one field", field), ("one font file", font)] {
            let (raster, content) = keys(&changed);
            assert_ne!(raster, base.0, "{what}: raster key");
            assert_ne!(content, base.1, "{what}: content hash");
        }
    }
    #[test]
    fn duplicate_text_shares_immutable_pixels_and_keeps_its_own_delta() {
        let mut view = scene();
        view.layers.clear();
        view.font_files = vec![
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        let text = Primitive::Text {
            rect: Rect::new(0., 0., 64., 24.),
            text: "same".into(),
            family: "IBM Plex Sans".into(),
            size: 14.,
            color: [255, 255, 255, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        };
        let mut other = text.clone();
        if let Primitive::Text { rect, .. } = &mut other {
            rect.x = 80.;
        }
        view.primitives = vec![text, other];
        let mut cache = TreeCache::default();
        cache.prepare(&view, 1.).unwrap();
        let before = cache.frame.as_ref().unwrap().clone();
        let first = before.items[0].raster.as_ref().unwrap();
        let second = before.items[1].raster.as_ref().unwrap();
        assert_eq!(cache.builds, 1);
        assert!(!Arc::ptr_eq(first, second));
        assert!(Arc::ptr_eq(&first.pixels, &second.pixels));
        let original = first.pixels.data().to_vec();
        if let Primitive::Text { text, .. } = &mut view.primitives[0] {
            *text = "other".into();
        }
        cache.prepare(&view, 1.).unwrap();
        let after = cache.frame.as_ref().unwrap();
        assert_eq!(cache.builds, 2);
        assert_eq!(first.pixels.data(), original);
        assert!(Arc::ptr_eq(
            &after.items[1].raster.as_ref().unwrap().pixels,
            &second.pixels
        ));
        assert_eq!(
            after.items[0].raster.as_ref().unwrap().base_key,
            Some(first.key)
        );
        assert_eq!(after.items[1].raster.as_ref().unwrap().base_key, None);
    }

    #[test]
    fn text_flip_back_reuses_the_previous_raster() {
        let mut view = scene();
        view.layers.clear();
        view.font_files = vec![
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        view.primitives = vec![Primitive::Text {
            rect: Rect::new(0., 0., 64., 24.),
            text: "a".into(),
            family: "IBM Plex Sans".into(),
            size: 14.,
            color: [255, 255, 255, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        }];
        let mut cache = TreeCache::default();
        for (text, builds) in [("a", 1), ("b", 2), ("a", 2)] {
            if let Primitive::Text { text: t, .. } = &mut view.primitives[0] {
                *t = text.into();
            }
            cache.prepare(&view, 1.).unwrap();
            assert_eq!(cache.builds, builds, "after {text}");
        }
        cache.trim_idle();
        assert!(cache.entries.values().all(|entry| entry.previous.is_none()));
    }

    fn layer(cx: f32, cy: f32, rx: f32, ry: f32, from: [u8; 4], to: [u8; 4]) -> crate::RadialLayer {
        crate::RadialLayer {
            cx,
            cy,
            rx,
            ry,
            stops: vec![(0., from), (1., to)],
        }
    }
    fn pixel(pix: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let p = pix.pixel(x, y).unwrap().demultiply();
        [p.red(), p.green(), p.blue(), p.alpha()]
    }
    const RED: [u8; 4] = [255, 0, 0, 255];
    const RED_CLEAR: [u8; 4] = [255, 0, 0, 0];
    fn radial(rect: Rect, radius: f32, layers: &[crate::RadialLayer]) -> Pixmap {
        crate::radial_raster(rect, radius, [0; 4], None, layers, 1.).unwrap()
    }
    #[test]
    fn a_radial_layer_fades_from_its_centre_and_is_clipped_to_the_radius() {
        // 41 px: the centre is a pixel centre, so its pixel is exactly the first stop.
        let rect = Rect::new(0., 0., 41., 41.);
        let pix = radial(rect, 0., &[layer(0.5, 0.5, 0.5, 0.5, RED, RED_CLEAR)]);
        let centre = pixel(&pix, 20, 20);
        assert!(
            centre[0] >= 254 && centre[1] <= 1 && centre[3] >= 254,
            "{centre:?}"
        );
        assert!(pixel(&pix, 0, 20)[3] <= 8 && pixel(&pix, 40, 40)[3] == 0);
        // The corner pixel of a rounded box is outside the shape even for a layer that covers it.
        let solid = layer(0.5, 0.5, 4., 4., RED, RED);
        let round = radial(rect, 12., std::slice::from_ref(&solid));
        assert_eq!(pixel(&round, 0, 0)[3], 0);
        assert_eq!(pixel(&round, 20, 20), RED);
        assert_eq!(pixel(&radial(rect, 0., &[solid]), 0, 0), RED);
    }
    #[test]
    fn an_elliptical_radial_layer_is_wider_than_tall_and_later_layers_paint_over_earlier_ones() {
        let rect = Rect::new(0., 0., 60., 60.);
        let pix = radial(rect, 0., &[layer(0.5, 0.5, 0.5, 0.2, RED, RED_CLEAR)]);
        // 20 px from the centre: inside the 30 px horizontal radius, outside the 12 px vertical one.
        assert!(pixel(&pix, 50, 30)[3] > 40);
        assert!(pixel(&pix, 30, 50)[3] == 0);
        let blue = [0, 0, 255, 255];
        let both = radial(
            rect,
            0.,
            &[
                layer(0.5, 0.5, 4., 4., RED, RED),
                layer(0.5, 0.5, 4., 4., blue, blue),
            ],
        );
        assert_eq!(pixel(&both, 30, 30), blue);
        let swapped = radial(
            rect,
            0.,
            &[
                layer(0.5, 0.5, 4., 4., blue, blue),
                layer(0.5, 0.5, 4., 4., RED, RED),
            ],
        );
        assert_eq!(pixel(&swapped, 30, 30), RED);
        // A layer is drawn over the solid fill.
        let filled = crate::radial_raster(
            rect,
            0.,
            [0, 255, 0, 255],
            None,
            &[layer(0.5, 0.5, 0.2, 0.2, RED, RED_CLEAR)],
            1.,
        )
        .unwrap();
        assert_eq!(pixel(&filled, 0, 0), [0, 255, 0, 255]);
        assert!(pixel(&filled, 30, 30)[0] > 230);
    }
    #[test]
    fn a_pearl_sized_radial_raster_is_cheap() {
        let rect = Rect::new(0., 0., 48., 48.);
        let stops = |a: u8| {
            vec![
                (0., [255, 255, 255, a]),
                (0.6, [200, 180, 220, a / 2]),
                (1., [0, 0, 0, 0]),
            ]
        };
        let layers: Vec<_> = (0..4)
            .map(|i| crate::RadialLayer {
                cx: 0.3 + 0.1 * i as f32,
                cy: 0.3,
                rx: 0.6,
                ry: 0.5,
                stops: stops(200 - 30 * i),
            })
            .collect();
        let started = std::time::Instant::now();
        for _ in 0..50 {
            crate::radial_raster(
                rect,
                24.,
                [20, 20, 30, 255],
                Some(([255; 4], 1.)),
                &layers,
                1.,
            )
            .unwrap();
        }
        let each = started.elapsed().as_secs_f64() * 1000. / 50.;
        eprintln!("RADIAL_RASTER_MS 48px 4 layers: {each:.3}");
        assert!(each < 20., "{each} ms");
    }
    #[test]
    fn radial_boxes_are_raster_items_keyed_by_stop_colour_and_identical_boxes_share_one() {
        let mut view = scene();
        view.layers.clear();
        let make = |x: f32, to: [u8; 4]| Primitive::Rounded {
            rect: Rect::new(x, 0., 20., 20.),
            radius: 10.,
            fill: [0; 4],
            border: None,
            radial: Some(Arc::from(vec![layer(0.5, 0.5, 0.5, 0.5, RED, to)])),
        };
        let plain = Primitive::rounded(Rect::new(0., 24., 20., 20.), 4., [1, 2, 3, 255]);
        view.primitives = vec![make(0., RED_CLEAR), make(30., RED_CLEAR), plain];
        let mut cache = TreeCache::default();
        cache.prepare(&view, 1.).unwrap();
        let frame = cache.frame.as_ref().unwrap().clone();
        let (a, b) = (
            frame.items[0].raster.as_ref().unwrap(),
            frame.items[1].raster.as_ref().unwrap(),
        );
        assert_eq!(cache.builds, 1);
        assert!(Arc::ptr_eq(&a.pixels, &b.pixels));
        assert_eq!(a.key, b.key);
        assert!(
            frame.items[2].raster.is_none(),
            "a plain box stays a direct fill"
        );
        view.primitives[1] = make(30., [255, 0, 0, 128]);
        cache.prepare(&view, 1.).unwrap();
        let after = cache.frame.as_ref().unwrap();
        let (a2, b2) = (
            after.items[0].raster.as_ref().unwrap(),
            after.items[1].raster.as_ref().unwrap(),
        );
        assert_ne!(a2.key, b2.key);
        assert!(!Arc::ptr_eq(&a2.pixels, &b2.pixels));
        assert_eq!(a2.key, a.key);
    }
    #[test]
    fn scroll_plane_settle_drops_overscan_rasters_on_the_thumb_path() {
        // B0419: a plane with a text in its clip and one below it, then a scrollbar thumb.
        let plane = |moving: bool, thumb: u8| {
            let mut scene = scene();
            scene.bounds = Rect::new(0., 0., 24., 40.);
            scene.font_files = vec![
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../bead-test/fonts/IBMPlexSans.ttf"),
            ];
            let text = |y: f32, text: &str| Primitive::Text {
                rect: Rect::new(2., y, 16., 6.),
                text: text.into(),
                family: "IBM Plex Sans".into(),
                size: 5.,
                color: [255, 255, 255, 255],
                weight: 400,
                align: None,
                shadow: None,
                features: Vec::new(),
            };
            let clip = Rect::new(0., 0., 24., 20.);
            let thumb_rect = Rect::new(20., 2., 3., 9.);
            scene.primitives = vec![
                text(2., "Near"),
                text(30., "Far"),
                Primitive::Rounded {
                    rect: thumb_rect,
                    radius: 1.5,
                    fill: [200, 200, 200, thumb],
                    border: None,
                    radial: None,
                },
            ];
            scene.clips = (0..3).map(|index| (index, clip)).collect();
            let interest = if moving {
                Rect::new(0., 0., 24., 40.)
            } else {
                clip
            };
            let layer = |id: &str, parent: Option<&str>, own, subtree_end, bounds, scroll| {
                crate::SceneLayer {
                    id: id.into(),
                    parent: parent.map(Into::into),
                    own,
                    subtree_end,
                    bounds,
                    scroll,
                }
            };
            let scroll = crate::ScrollPlane {
                offset: 0.,
                limit: 20.,
                clip,
                interest,
                ready: (0., interest.h),
            };
            scene.layers = vec![
                layer("list", None, 0..0, 2, clip, Some(scroll)),
                layer(
                    "rows",
                    Some("list"),
                    0..2,
                    2,
                    Rect::new(2., 2., 16., 34.),
                    None,
                ),
                layer("@scrollbar:list", None, 2..3, 3, thumb_rect, None),
            ];
            scene
        };
        let far = |cache: &TreeCache| cache.frame.as_ref().unwrap().items[1].raster.is_some();
        let mut cache = TreeCache::default();
        cache.prepare(&plane(true, 200), 1.).unwrap();
        assert!(far(&cache), "moving: the text below the clip rasters");
        let hits = FILL_TAIL_HITS.get();
        cache.prepare(&plane(false, 200), 1.).unwrap();
        assert_eq!(FILL_TAIL_HITS.get(), hits, "the settle is a full prepare");
        assert!(!far(&cache), "at rest its raster is gone");
        cache.prepare(&plane(false, 120), 1.).unwrap();
        assert_eq!(
            FILL_TAIL_HITS.get(),
            hits + 1,
            "a thumb fade at rest still reuses the content"
        );
        assert!(!far(&cache));
    }
    /// B0419 U3: the list plane's viewport.
    fn list_clip() -> Rect {
        Rect::new(0., 10., 60., 80.)
    }
    /// B0419 U3: a 60x100 panel (a background and a header) over a plane clipped to y 10..90:
    /// 30 rows (a fill, then a label in the gap below it, pitch 20) from content y 0 at
    /// `10 - offset`, moving, so labels raster one viewport past the clip.
    fn shifted_list(offset: f32) -> Scene {
        let mut scene = scene();
        scene.bounds = Rect::new(0., 0., 60., 100.);
        scene.width = 60.;
        scene.font_files = vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        let fill = |rect, fill| Primitive::Rounded {
            rect,
            radius: 0.,
            fill,
            border: None,
            radial: None,
        };
        let mut primitives = vec![
            fill(Rect::new(-4., -4., 68., 108.), [20, 20, 30, 255]),
            fill(Rect::new(-4., -4., 68., 14.), [90, 30, 30, 255]),
        ];
        for i in 0..30_u8 {
            let y = 10. + 20. * f32::from(i) - offset;
            let color = [40 + 6 * i, 120, 200 - 5 * i, 255];
            primitives.push(fill(Rect::new(-4., y, 68., 10.), color));
            primitives.push(Primitive::Text {
                rect: Rect::new(4., y + 11., 50., 8.),
                text: format!("Row {i}"),
                family: "IBM Plex Sans".into(),
                size: 6.,
                color: [240, 240, 240, 255],
                weight: 400,
                align: None,
                shadow: None,
                features: Vec::new(),
            });
        }
        let end = primitives.len();
        scene.clips = (2..end).map(|index| (index, list_clip())).collect();
        let plane = crate::ScrollPlane {
            offset,
            limit: 520.,
            clip: list_clip(),
            interest: Rect::new(0., -70., 60., 240.),
            ready: (offset - 80., offset + 160.),
        };
        let layer =
            |id: &str, parent: Option<&str>, own, subtree_end, bounds, scroll| crate::SceneLayer {
                id: id.into(),
                parent: parent.map(Into::into),
                own,
                subtree_end,
                bounds,
                scroll,
            };
        scene.layers = vec![
            layer("panel", None, 0..2, 2, scene.bounds, None),
            layer("list", None, 2..2, end, list_clip(), Some(plane)),
            layer(
                "rows",
                Some("list"),
                2..end,
                end,
                Rect::new(-4., 10. - offset, 68., 600.),
                None,
            ),
        ];
        scene.primitives = primitives;
        scene
    }
    #[test]
    fn a_plane_baked_at_100_drawn_shifted_up_50_equals_it_baked_at_150() {
        let shift = [(2..62, list_clip(), (0., -50.))];
        for scale in [1_f32, 1.5] {
            let at_100 = shifted_list(100.);
            let mut renderer = TreeCpuRenderer::default();
            render_cpu_frame(&mut renderer, &at_100, scale, PixelFormat::Rgba);
            assert!(
                renderer.scroll_shifts(&shift),
                "a plain CPU renderer composites"
            );
            let moved = render_cpu_frame(&mut renderer, &at_100, scale, PixelFormat::Rgba);
            let baked = render_cpu_frame(
                &mut TreeCpuRenderer::default(),
                &shifted_list(150.),
                scale,
                PixelFormat::Rgba,
            );
            assert!(
                moved == baked,
                "scale {scale}: the shifted plane differs from its bake"
            );
            assert!(renderer.scroll_shifts(&[]));
            let rest = render_cpu_frame(&mut renderer, &at_100, scale, PixelFormat::Rgba);
            assert!(
                rest == render_cpu_frame(
                    &mut TreeCpuRenderer::default(),
                    &at_100,
                    scale,
                    PixelFormat::Rgba
                ),
                "scale {scale}: an empty set paints as baked"
            );
        }
    }
    #[test]
    fn nested_plane_shifts_compose_an_inner_clip_moves_and_items_off_the_clip_are_culled() {
        // A background; an outer plane 1..5 (clip y 10..40, shift -10) holding an inner one 2..4
        // (shift -5): A in the outer only, B in both, C in both under its own inner clip, D
        // unclipped in the outer only, shifted off the plane clip.
        let plane = Rect::new(0., 10., 40., 30.);
        let build = |rects: [Rect; 4], inner: Rect, d_alpha: u8| {
            let mut scene = scene();
            scene.bounds = Rect::new(0., 0., 40., 40.);
            scene.width = 40.;
            let colors = [
                [200, 40, 40, 255],
                [40, 200, 40, 255],
                [40, 40, 200, 255],
                [220, 220, 0, d_alpha],
            ];
            scene.primitives = std::iter::once((Rect::new(-4., -4., 48., 48.), [20, 20, 30, 255]))
                .chain(rects.into_iter().zip(colors))
                .map(|(rect, fill)| Primitive::Rounded {
                    rect,
                    radius: 0.,
                    fill,
                    border: None,
                    radial: None,
                })
                .collect();
            scene.clips = BTreeMap::from([(1, plane), (2, plane), (3, inner)]);
            scene.layers = vec![crate::SceneLayer {
                id: "root".into(),
                parent: None,
                own: 0..5,
                subtree_end: 5,
                bounds: scene.bounds,
                scroll: None,
            }];
            scene
        };
        let baked = build(
            [
                Rect::new(0., 20., 40., 5.),
                Rect::new(0., 30., 20., 4.),
                Rect::new(20., 30., 20., 4.),
                Rect::new(0., 12., 40., 4.),
            ],
            Rect::new(20., 28., 10., 8.),
            255,
        );
        let expected = build(
            [
                Rect::new(0., 10., 40., 5.),
                Rect::new(0., 15., 20., 4.),
                Rect::new(20., 15., 20., 4.),
                Rect::new(0., 2., 40., 4.),
            ],
            Rect::new(20., 13., 10., 8.),
            0,
        );
        let shifts = [(1..5, plane, (0., -10.)), (2..4, plane, (0., -5.))];
        let mut renderer = TreeCpuRenderer::default();
        render_cpu_frame(&mut renderer, &baked, 1., PixelFormat::Rgba);
        assert!(renderer.scroll_shifts(&shifts));
        let moved = render_cpu_frame(&mut renderer, &baked, 1., PixelFormat::Rgba);
        let reference = render_cpu_frame(
            &mut TreeCpuRenderer::default(),
            &expected,
            1.,
            PixelFormat::Rgba,
        );
        let at = |x: usize, y: usize| moved[(y * 40 + x) * 4..(y * 40 + x) * 4 + 4].to_vec();
        assert_eq!(at(25, 16), [40, 40, 200, 255], "C moved by both shifts");
        assert_eq!(
            at(35, 16),
            [20, 20, 30, 255],
            "C is cut by its moved inner clip"
        );
        assert_eq!(
            at(5, 3),
            [20, 20, 30, 255],
            "D off the plane clip is not painted"
        );
        assert!(moved == reference);
    }
    #[test]
    fn the_probe_composites_only_after_a_direct_paint_of_one_item_per_primitive() {
        let probe = [(0..0, Rect::new(0., 0., 0., 0.), (0., 0.))];
        let shift = [(2..62, list_clip(), (0., -50.))];
        let scene = shifted_list(100.);
        let mut plain = TreeCpuRenderer::default();
        assert!(
            plain.scroll_shifts(&[]),
            "an empty set always paints as baked"
        );
        assert!(!plain.scroll_shifts(&probe), "nothing painted yet");
        render_cpu_frame(&mut plain, &scene, 1., PixelFormat::Rgba);
        assert!(
            plain.scroll_shifts(&probe),
            "a plain CPU renderer composites"
        );

        let mut frozen = TreeCpuRenderer::snapshot(&scene, 1.).unwrap();
        render_cpu_frame(&mut frozen, &scene, 1., PixelFormat::Rgba);
        assert!(
            !frozen.scroll_shifts(&probe),
            "a frozen snapshot only moves its group"
        );

        // An imported frame with an item more than the scene's primitives.
        let mut extra = scene.clone();
        extra.primitives.push(Primitive::Rounded {
            rect: Rect::new(0., 0., 4., 4.),
            radius: 0.,
            fill: [0, 0, 0, 0],
            border: None,
            radial: None,
        });
        let mut cache = TreeCache::default();
        cache.prepare(&extra, 1.).unwrap();
        let mut imported = scene.clone();
        imported
            .prepared
            .insert(1_f32.to_bits(), cache.frame.clone().unwrap());
        let mut posed = TreeCpuRenderer::default();
        let unshifted = render_cpu_frame(&mut posed, &imported, 1., PixelFormat::Rgba);
        let items = posed.prepared_frame().unwrap().items.len();
        assert_eq!(
            items,
            imported.primitives.len() + 1,
            "the import is not 1:1"
        );
        assert!(
            !posed.scroll_shifts(&probe),
            "a frame not one item per primitive"
        );
        assert!(!posed.scroll_shifts(&shift));
        let painted = render_cpu_frame(&mut posed, &imported, 1., PixelFormat::Rgba);
        assert!(painted == unshifted, "and its paint ignores the set");
    }
    #[test]
    fn a_shift_change_repaints_the_plane_clip_only_and_leaves_no_stale_rows() {
        let shift = [(2..62, list_clip(), (0., -50.))];
        let sentinel = [17_u8, 29, 41, 233];
        for scale in [1_f32, 1.5] {
            let (w, h) = ((60. * scale) as u32, (100. * scale) as u32);
            let at_100 = shifted_list(100.);
            let baked = render_cpu_frame(
                &mut TreeCpuRenderer::default(),
                &shifted_list(150.),
                scale,
                PixelFormat::Rgba,
            );
            let mut renderer = TreeCpuRenderer::default();
            render_cpu_frame(&mut renderer, &at_100, scale, PixelFormat::Rgba);
            // A main-only step keeps the frame: no item damage, only the draw hook's plane clip.
            let frame = renderer.prepared_frame().unwrap();
            let mut tracker = crate::damage::FrameDamage::default();
            tracker.update(&frame, at_100.offset, 1., w, h).unwrap();
            let items = tracker.update(&frame, at_100.offset, 1., w, h).unwrap();
            assert!(items.is_empty(), "scale {scale}: {items:?}");
            assert!(renderer.scroll_shifts(&shift));
            // The clip, and a band an unshifted row 6 covers but the shifted rows leave in a gap.
            let band = Rect::new(0., 32., 60., 6.).pixels(scale, w, h);
            assert_eq!(
                opaque_start(&frame.items, (0., 0.), scale, band, w, h, &[]),
                Some(2 + 2 * 6)
            );
            assert_eq!(
                opaque_start(&frame.items, (0., 0.), scale, band, w, h, &shift),
                Some(0)
            );
            for damage in [list_clip().pixels(scale, w, h), band] {
                let mut bytes = sentinel.repeat(w as usize * h as usize);
                renderer
                    .render(
                        &at_100,
                        ShmTarget {
                            bytes: &mut bytes,
                            width: w,
                            height: h,
                            scale,
                            format: PixelFormat::Rgba,
                        },
                        damage,
                    )
                    .unwrap();
                for (i, pixel) in bytes.as_chunks::<4>().0.iter().enumerate() {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    let inside = (damage.x..damage.x + damage.w).contains(&x)
                        && (damage.y..damage.y + damage.h).contains(&y);
                    let want = if inside {
                        &baked[i * 4..i * 4 + 4]
                    } else {
                        &sentinel[..]
                    };
                    assert_eq!(
                        &pixel[..],
                        want,
                        "scale {scale} damage {damage:?} at {x},{y}"
                    );
                }
            }
        }
    }
    /// B0419 U3b: `shifted_list` with a scrollbar thumb drawn over the clip (its own layer).
    fn thumbed_list(offset: f32, thumb: f32) -> Scene {
        let mut scene = shifted_list(offset);
        let at = scene.primitives.len();
        scene.primitives.push(Primitive::Rounded {
            rect: Rect::new(54., thumb, 4., 16.),
            radius: 2.,
            fill: [200, 200, 200, 255],
            border: None,
            radial: None,
        });
        scene.layers.push(crate::SceneLayer {
            id: "@scrollbar:list".into(),
            parent: None,
            own: at..at + 1,
            subtree_end: at + 1,
            bounds: Rect::new(54., thumb, 4., 16.),
            scroll: None,
        });
        scene
    }
    /// B0419 U3b: `scene` drawn with the plane `shift` onto a sentinel BGRA buffer, the plane clip
    /// only (or the whole surface).
    fn clip_step(
        renderer: &mut TreeCpuRenderer,
        scene: &Scene,
        shift: f32,
        scale: f32,
        whole: bool,
    ) -> Vec<u8> {
        let (w, h) = ((60. * scale) as u32, (100. * scale) as u32);
        renderer.prepare(scene, scale).unwrap();
        renderer.scroll_shifts(&[(2..62, list_clip(), (0., shift))]);
        let mut bytes = [17_u8, 29, 41, 233].repeat(w as usize * h as usize);
        let damage = if whole {
            Damage::full(w, h)
        } else {
            list_clip().pixels(scale, w, h)
        };
        let target = ShmTarget {
            bytes: &mut bytes,
            width: w,
            height: h,
            scale,
            format: PixelFormat::Bgra,
        };
        renderer.render(scene, target, damage).unwrap();
        bytes
    }
    #[test]
    fn plane_band_steps_equal_a_full_clip_paint_in_both_directions_with_a_thumb() {
        // (bake offset, thumb y, shift): down, a re-bake at the new offset that main's shift
        // compensates (no move), the thumb moving, then up.
        let steps = [
            (100., 20., -10.),
            (100., 20., -24.),
            (100., 20., -40.),
            (130., 30., -10.),
            (130., 30., -2.),
            (130., 30., 8.),
            (130., 24., 20.),
            (130., 24., 6.),
        ];
        for scale in [1_f32, 1.5] {
            let mut renderer = TreeCpuRenderer::default();
            for (n, (offset, thumb, shift)) in steps.into_iter().enumerate() {
                let scene = thumbed_list(offset, thumb);
                let band = clip_step(&mut renderer, &scene, shift, scale, false);
                let fresh = &mut TreeCpuRenderer::default();
                let full = clip_step(fresh, &scene, shift, scale, false);
                assert!(
                    band == full,
                    "scale {scale} step {n}: the band path differs"
                );
            }
            assert_eq!(
                renderer.plane_steps.counts[0] as usize,
                steps.len() - 1,
                "scale {scale}: every step after the first moved the copy"
            );
        }
    }
    /// B0445: `scene` stepped through down shifts at both scales; the band steps equal full paints.
    fn band_steps_equal_full_paints(scene: &Scene, bands: u32) {
        for scale in [1_f32, 1.5] {
            let mut renderer = TreeCpuRenderer::default();
            for shift in [-10., -24., -40.] {
                let band = clip_step(&mut renderer, scene, shift, scale, false);
                let full = clip_step(&mut TreeCpuRenderer::default(), scene, shift, scale, false);
                assert!(band == full, "scale {scale} shift {shift}");
            }
            assert_eq!(renderer.plane_steps.counts[0], bands, "scale {scale}");
        }
    }
    #[test]
    fn a_plane_over_a_rounded_fill_or_flat_art_or_a_wrapper_layer_takes_the_band_path() {
        let rounded = |radius| Primitive::Rounded {
            rect: Rect::new(-4., -4., 68., 108.),
            radius,
            fill: [20, 20, 30, 255],
            border: None,
            radial: None,
        };
        // The clip (0..60 x 10..90) lies inside the corners' arcs of a radius 14 fill, though
        // neither its columns nor its rows clear the corner squares.
        let mut scene = thumbed_list(100., 20.);
        scene.primitives[0] = rounded(14.);
        band_steps_equal_full_paints(&scene, 2);
        let mut art = thumbed_list(100., 20.);
        art.primitives[0] = Primitive::image(Rect::new(-4., -4., 68., 108.), "art.svg");
        art.asset_data = BTreeMap::from([(
            "art.svg".into(),
            Arc::from(
                b"<svg xmlns='http://www.w3.org/2000/svg' width='68' height='108'><rect width='68' height='108' fill='#14141e'/></svg>"
                    .to_vec(),
            ),
        )]);
        art.resource_revision = 1;
        band_steps_equal_full_paints(&art, 2);
        // A layer spanning the plane's own range (the launcher's shape) is not the plane.
        let mut wrapped = thumbed_list(100., 20.);
        let end = wrapped.layers[1].subtree_end;
        wrapped.layers.insert(
            1,
            crate::SceneLayer {
                id: "wrapper".into(),
                parent: None,
                own: 2..2,
                subtree_end: end,
                bounds: wrapped.bounds,
                scroll: None,
            },
        );
        band_steps_equal_full_paints(&wrapped, 2);
        // A radius that puts the clip's corners outside the arcs still paints whole.
        let mut tight = thumbed_list(100., 20.);
        tight.primitives[0] = rounded(40.);
        let mut renderer = TreeCpuRenderer::default();
        for shift in [-10., -24.] {
            clip_step(&mut renderer, &tight, shift, 1., false);
        }
        assert_eq!(renderer.plane_steps.counts[0], 0);
    }
    /// B0447: an item before the plane whose own clip lies off the plane's clip paints nothing
    /// there, so the flat fill under it still decides; one that reaches the clip still falls back.
    #[test]
    fn a_plane_over_an_item_clipped_away_takes_the_band_path_and_one_in_the_clip_falls_back() {
        let label = |rect| Primitive::Text {
            rect,
            text: "Header".into(),
            family: "IBM Plex Sans".into(),
            size: 6.,
            color: [240, 240, 240, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        };
        // The label's box lies over the plane's clip; its own clip is the strip above it.
        let mut away = thumbed_list(100., 20.);
        away.primitives[1] = label(Rect::new(4., 20., 50., 8.));
        away.clips.insert(1, Rect::new(0., 0., 60., 10.));
        band_steps_equal_full_paints(&away, 2);
        let mut over = away.clone();
        over.clips.remove(&1);
        let mut renderer = TreeCpuRenderer::default();
        for shift in [-10., -24., -40.] {
            clip_step(&mut renderer, &over, shift, 1., false);
        }
        assert_eq!(
            renderer.plane_steps.counts[0], 0,
            "a label in the clip paints whole"
        );
        assert_eq!(
            renderer.end_plane_steps().unwrap().rsplit("under=").next(),
            Some("text")
        );
    }
    #[test]
    fn plane_copy_fallbacks_paint_the_whole_clip() {
        let scale = 1.5;
        let base = thumbed_list(100., 20.);
        let mut translucent = base.clone();
        if let Primitive::Rounded { fill, .. } = &mut translucent.primitives[0] {
            fill[3] = 200;
        }
        let mut changed = base.clone();
        if let Primitive::Rounded { fill, .. } = &mut changed.primitives[2 + 2 * 6] {
            fill[0] = 1;
        }
        // (case, first step, second step, its shift, whole-surface damage)
        let cases = [
            (
                "non-solid background",
                &translucent,
                &translucent,
                -20.,
                false,
            ),
            ("fractional delta", &base, &base, -10.5, false),
            ("damage beyond the clip", &base, &base, -20., true),
            ("content change in the clip", &base, &changed, -20., false),
        ];
        for (case, first, second, shift, whole) in cases {
            let mut renderer = TreeCpuRenderer::default();
            clip_step(&mut renderer, first, -10., scale, false);
            let painted = clip_step(&mut renderer, second, shift, scale, whole);
            let fresh = &mut TreeCpuRenderer::default();
            assert!(
                painted == clip_step(fresh, second, shift, scale, whole),
                "{case}"
            );
            assert_eq!(renderer.plane_steps.counts[0], 0, "{case}: no band step");
            assert_eq!(
                renderer.plane_copy.is_some(),
                !std::ptr::eq(first, &translucent),
                "{case}"
            );
        }
    }
    #[test]
    fn the_plane_copy_is_dropped_on_an_empty_set_and_a_render_without_shifts() {
        let scene = thumbed_list(100., 20.);
        let mut renderer = TreeCpuRenderer::default();
        clip_step(&mut renderer, &scene, -10., 1., false);
        assert!(
            renderer.plane_copy.is_some(),
            "a shifted clip keeps its copy"
        );
        assert!(renderer.scroll_shifts(&[]));
        assert!(renderer.plane_copy.is_none(), "an empty set drops it");
        clip_step(&mut renderer, &scene, -10., 1., false);
        // A newer frame than the shifts were placed against paints as baked and drops it.
        let moved = thumbed_list(100., 40.);
        render_cpu_frame(&mut renderer, &moved, 1., PixelFormat::Bgra);
        assert!(
            renderer.plane_copy.is_none(),
            "a render without shifts drops it"
        );
    }
    #[test]
    fn a_shifted_sequence_logs_its_steps_by_path_once_when_it_ends() {
        let scene = thumbed_list(100., 20.);
        let mut renderer = TreeCpuRenderer::default();
        // The first step builds the copy (other), three band steps, then a fractional delta.
        for shift in [-10., -14., -18., -22., -22.5] {
            clip_step(&mut renderer, &scene, shift, 1., false);
        }
        assert_eq!(
            renderer.end_plane_steps().as_deref(),
            Some(
                "CPU_PLANE_STEPS clip=60x80 scale=1 steps=5 band=3 fallback=2 fb_background=0 fb_fraction=1 fb_damage=0 fb_content=0 fb_other=1 under="
            )
        );
        assert!(renderer.plane_copy.is_none());
        assert_eq!(
            renderer.end_plane_steps(),
            None,
            "a sequence of no steps logs nothing"
        );
        clip_step(&mut renderer, &scene, -10., 1., false);
        assert!(renderer.scroll_shifts(&[]));
        assert_eq!(renderer.plane_steps.line(), None, "the empty set ended it");
    }
    /// B0419 U3: a list plane at `clip` on a 1920x1080 surface: 88 rows (a rounded card, an icon,
    /// a title and a body line, pitch 64) from content y 0 at `clip.y - offset`, moving (one
    /// viewport of interest past each side of the clip).
    fn timing_list(clip: Rect, offset: f32) -> Scene {
        let mut scene = scene();
        scene.bounds = Rect::new(0., 0., 1920., 1080.);
        scene.width = 1920.;
        scene.font_files = vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        let fill = |rect, radius, fill| Primitive::Rounded {
            rect,
            radius,
            fill,
            border: None,
            radial: None,
        };
        let text = |rect, text: String, size| Primitive::Text {
            rect,
            text,
            family: "IBM Plex Sans".into(),
            size,
            color: [235, 235, 240, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        };
        let mut primitives = vec![fill(
            Rect::new(-4., -4., 1928., 1088.),
            0.,
            [18, 18, 24, 255],
        )];
        for i in 0..88_u16 {
            let (x, y) = (clip.x + 10., clip.y + 64. * f32::from(i) - offset);
            let card = Rect::new(x, y + 4., clip.w - 20., 56.);
            primitives.push(fill(card, 8., [40, 44, 56, 255]));
            let icon = Rect::new(x + 12., y + 20., 24., 24.);
            primitives.push(fill(icon, 12., [90, 140, 220, 255]));
            let title = Rect::new(x + 48., y + 12., clip.w - 90., 18.);
            primitives.push(text(title, format!("Notification {i}"), 14.));
            let body = Rect::new(x + 48., y + 34., clip.w - 90., 16.);
            primitives.push(text(
                body,
                format!("A body line for row {i}, a few words"),
                12.,
            ));
        }
        let end = primitives.len();
        scene.clips = (1..end).map(|index| (index, clip)).collect();
        let plane = crate::ScrollPlane {
            offset,
            limit: 64. * 88. - clip.h,
            clip,
            interest: Rect::new(clip.x, clip.y - clip.h, clip.w, clip.h * 3.),
            ready: (offset - clip.h, offset + 2. * clip.h),
        };
        let layer = |id: &str, parent: Option<&str>, own, bounds, scroll| crate::SceneLayer {
            id: id.into(),
            parent: parent.map(Into::into),
            own,
            subtree_end: if id == "back" { 1 } else { end },
            bounds,
            scroll,
        };
        scene.layers = vec![
            layer("back", None, 0..1, scene.bounds, None),
            layer("list", None, 1..1, clip, Some(plane)),
            layer(
                "rows",
                Some("list"),
                1..end,
                Rect::new(clip.x, clip.y - offset, clip.w, 64. * 88.),
                None,
            ),
        ];
        scene.primitives = primitives;
        scene
    }
    #[test]
    #[ignore = "timing, in release: the B0419 U3 night checks print it"]
    fn cpu_plane_step_paint_time_at_1920x1080() {
        for (scale, clip) in [
            (1_f32, Rect::new(680., 60., 560., 960.)),
            (1., Rect::new(0., 0., 1920., 1080.)),
            (1.5, Rect::new(680., 60., 560., 960.)),
        ] {
            let scene = timing_list(clip, 1200.);
            let (w, h) = ((1920. * scale) as u32, (1080. * scale) as u32);
            let mut bytes = vec![0; w as usize * h as usize * 4];
            let mut renderer = TreeCpuRenderer::default();
            renderer.prepare(&scene, scale).unwrap();
            renderer
                .render(
                    &scene,
                    ShmTarget {
                        bytes: &mut bytes,
                        width: w,
                        height: h,
                        scale,
                        format: PixelFormat::Bgra,
                    },
                    Damage::full(w, h),
                )
                .unwrap();
            let damage = clip.pixels(scale, w, h);
            // The band path (the first step builds the copy), then the whole-clip fallback.
            for fallback in [false, true] {
                let mut times = Vec::new();
                for step in 1..=120_u16 {
                    let shift = [(1..scene.primitives.len(), clip, (0., -4. * f32::from(step)))];
                    assert!(renderer.scroll_shifts(&shift));
                    if fallback {
                        renderer.plane_copy = None;
                    }
                    let started = std::time::Instant::now();
                    renderer
                        .render(
                            &scene,
                            ShmTarget {
                                bytes: &mut bytes,
                                width: w,
                                height: h,
                                scale,
                                format: PixelFormat::Bgra,
                            },
                            damage,
                        )
                        .unwrap();
                    times.push(started.elapsed().as_secs_f64() * 1000.);
                }
                times.sort_by(f64::total_cmp);
                let at = |q: usize| times[(times.len() * q / 100).min(times.len() - 1)];
                println!(
                    "CPU_PLANE_STEP surface={w}x{h} scale={scale} clip={}x{} path={} steps={} p50_ms={:.3} p95_ms={:.3} max_ms={:.3}",
                    damage.w,
                    damage.h,
                    if fallback { "fallback" } else { "band" },
                    times.len(),
                    at(50),
                    at(95),
                    at(100)
                );
            }
            assert_eq!(
                renderer.plane_steps.counts[0], 119,
                "every band step after the first"
            );
        }
    }
    #[test]
    fn scroll_thumb_frames_reuse_the_content_and_equal_a_full_prepare() {
        // Content: an image row, an unowned fill, a clipped child text; then one thumb layer.
        let content = |text: &str, thumb: Option<u8>| {
            let mut scene = scene();
            scene.primitives.push(Primitive::Text {
                rect: Rect::new(2., 16., 16., 6.),
                text: text.into(),
                family: "IBM Plex Sans".into(),
                size: 5.,
                color: [255, 255, 255, 255],
                weight: 400,
                align: None,
                shadow: None,
                features: Vec::new(),
            });
            scene.clips.insert(2, Rect::new(0., 0., 24., 20.));
            scene.layers[0].subtree_end = 3;
            scene.layers.push(crate::SceneLayer {
                id: "label".into(),
                parent: Some("row".into()),
                own: 2..3,
                subtree_end: 3,
                bounds: Rect::new(2., 16., 16., 6.),
                scroll: None,
            });
            if let Some(alpha) = thumb {
                scene.primitives.push(Primitive::Rounded {
                    rect: Rect::new(20., 2., 3., 9.),
                    radius: 1.5,
                    fill: [200, 200, 200, alpha],
                    border: None,
                    radial: None,
                });
                scene.clips.insert(3, Rect::new(0., 0., 24., 20.));
                scene.layers.push(crate::SceneLayer {
                    id: "@scrollbar:list".into(),
                    parent: None,
                    own: 3..4,
                    subtree_end: 4,
                    bounds: Rect::new(20., 2., 3., 9.),
                    scroll: None,
                });
            }
            scene
        };
        type Described = (
            u64,
            usize,
            Vec<(
                String,
                Option<Rect>,
                u64,
                Option<(u64, (u32, u32), Vec<u8>)>,
            )>,
            Vec<(String, Option<String>, Vec<String>, Vec<String>, u64, Rect)>,
        );
        let describe = |frame: &Frame| -> Described {
            let items = frame
                .items
                .iter()
                .map(|item| {
                    let mut hash = KEYS.build_hasher();
                    hash_primitive(&item.primitive, false, &mut hash);
                    let raster = item
                        .raster
                        .as_ref()
                        .map(|r| (r.key, r.origin, r.pixels.data().to_vec()));
                    assert!(item.image.is_none());
                    (item.id.clone(), item.clip, hash.finish(), raster)
                })
                .collect();
            let layers = frame
                .layers
                .iter()
                .map(|pose| {
                    let l = &pose.layer;
                    let (own, children) = (l.own.clone(), l.children.clone());
                    (
                        l.id.clone(),
                        l.parent.clone(),
                        own,
                        children,
                        l.key,
                        pose.bounds,
                    )
                })
                .collect();
            (frame.key, frame.layer_count, items, layers)
        };
        let mut bounds_changed = content("Row", Some(30));
        bounds_changed.bounds.h += 1.;
        let steps = [
            (content("Row", Some(255)), false),
            (content("Row", Some(200)), true),
            (content("Row", Some(90)), true),
            (content("Row", None), true),
            (content("Row", Some(40)), true),
            (content("Changed", Some(40)), false),
            (content("Changed", Some(30)), true),
            (bounds_changed, false),
        ];
        let mut cache = TreeCache::default();
        for (step, (scene, reused)) in steps.iter().enumerate() {
            let hits = FILL_TAIL_HITS.get();
            cache.prepare(scene, 1.).unwrap();
            assert_eq!(
                FILL_TAIL_HITS.get() - hits,
                usize::from(*reused),
                "step {step}"
            );
            let mut full = TreeCache::default();
            full.prepare(scene, 1.).unwrap();
            assert_eq!(
                describe(cache.frame.as_ref().unwrap()),
                describe(full.frame.as_ref().unwrap()),
                "step {step}"
            );
        }
    }

    #[test]
    fn an_unchanged_image_asset_is_hashed_once_across_prepares() {
        let mut view = scene();
        view.layers.clear();
        view.font_files = vec![
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        view.primitives.truncate(1);
        view.primitives.push(Primitive::Text {
            rect: Rect::new(0., 12., 64., 24.),
            text: "one".into(),
            family: "IBM Plex Sans".into(),
            size: 14.,
            color: [255, 255, 255, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        });
        let (hashed, mut cache) = (ASSET_HASH_COUNT.get(), TreeCache::default());
        cache.prepare(&view, 1.).unwrap();
        assert_eq!(ASSET_HASH_COUNT.get(), hashed + 1);
        let builds = cache.builds;
        if let Primitive::Text { text, .. } = &mut view.primitives[1] {
            *text = "two".into();
        }
        cache.prepare(&view, 1.).unwrap();
        assert_eq!(
            ASSET_HASH_COUNT.get(),
            hashed + 1,
            "same Arc: not hashed again"
        );
        assert_eq!(cache.builds, builds + 1, "only the text rebuilt");
        let mut other = Pixmap::new(8, 8).unwrap();
        other.fill(tiny_skia::Color::from_rgba8(200, 10, 10, 255));
        view.asset_data
            .insert("proof.png".into(), Arc::from(other.encode_png().unwrap()));
        cache.prepare(&view, 1.).unwrap();
        assert_eq!(ASSET_HASH_COUNT.get(), hashed + 2, "a new Arc is hashed");
        assert_eq!(cache.builds, builds + 2, "the image rebuilt");
    }

    #[test]
    fn retained_nodes_keep_their_layer_identity_when_layers_reorder_or_rename() {
        let mut before = scene();
        before.layers = vec![
            crate::SceneLayer {
                id: "first".into(),
                parent: None,
                own: 0..1,
                subtree_end: 2,
                bounds: Rect::new(2., 2., 8., 8.),
                scroll: None,
            },
            crate::SceneLayer {
                id: "second".into(),
                parent: None,
                own: 1..2,
                subtree_end: 2,
                bounds: Rect::new(2., 12., 8., 3.),
                scroll: None,
            },
        ];
        let mut cache = TreeCache::default();
        cache.prepare(&before, 1.).unwrap();
        let updates = cache.node_updates;

        let mut after = before.clone();
        after.layers[0].id = "renamed".into();
        after.layers.swap(0, 1);
        cache.prepare(&after, 1.).unwrap();
        let layers = &cache.frame.as_ref().unwrap().layers;
        assert_eq!(layers[0].layer.id, "second");
        assert_eq!(layers[1].layer.id, "renamed");
        assert_eq!(cache.node_updates, updates + 1);

        // Empty layer IDs historically share the unowned-primitive fallback.
        after.layers[0].id = "".into();
        cache.prepare(&after, 1.).unwrap();
        assert_eq!(
            cache.frame.as_ref().unwrap().items[1].id,
            "primitive-1/fill/0"
        );
    }

    /// B0574: an unchanged prepare makes no `(id, scale)` key: a raster's lookup moves its item's
    /// id, a node's refills one key, and a layer's key hashes its ids without a list. Before, each
    /// raster item and each layer cloned its id for the lookup (7 + 7 here, every prepare).
    #[test]
    fn an_unchanged_prepare_makes_no_cache_keys() {
        let mut scene = scene();
        let (image, fill) = (scene.primitives[0].clone(), scene.primitives[1].clone());
        let shadow = Primitive::Shadow {
            rect: Rect::new(2., 2., 20., 16.),
            radius: 4.,
            blur: 3.,
            spread: 0.,
            dy: 1.,
            alpha: 0.5,
        };
        scene.primitives = vec![shadow, fill.clone()];
        let layer = |id: String, parent: Option<&str>, at: usize, end: usize| crate::SceneLayer {
            id: id.into(),
            parent: parent.map(Into::into),
            own: at..at + 2,
            subtree_end: end,
            bounds: Rect::new(2., 2., 20., 16.),
            scroll: None,
        };
        scene.layers = vec![layer("card".into(), None, 0, 14)];
        for row in 0..6 {
            let at = scene.primitives.len();
            let moved = image.translated(0., row as f32);
            let id = format!("card.row{row}");
            scene.primitives.extend([moved, fill.clone()]);
            scene.layers.push(layer(id, Some("card"), at, at + 2));
        }
        let (mut cache, made) = (TreeCache::default(), KEY_ALLOCS.get());
        cache.prepare(&scene, 1.5).unwrap();
        let first = cache.frame.clone().unwrap();
        let (inserted, updates, builds) = (KEY_ALLOCS.get(), cache.node_updates, cache.builds);
        cache.prepare(&scene, 1.5).unwrap();
        // One per raster and per layer on the first prepare; none on the unchanged second.
        let keys = (inserted - made, KEY_ALLOCS.get() - inserted);
        assert_eq!(keys, (7 + 7, 0), "first prepare, unchanged one");
        assert_eq!((cache.node_updates, cache.builds), (updates, builds));
        let second = cache.frame.as_ref().unwrap();
        assert_eq!(second.key, first.key);
        let raster = |item: &Item| item.raster.as_ref().map(Arc::as_ptr);
        for (a, b) in first.items.iter().zip(&second.items) {
            assert_eq!((&a.id, raster(a)), (&b.id, raster(b)));
        }
        for (a, b) in first.layers.iter().zip(&second.layers) {
            assert!(Arc::ptr_eq(&a.layer, &b.layer), "{}", a.layer.id);
        }
        let own = &first.layers[1].layer.own;
        assert_eq!(*own, ["card.row0/image/0", "card.row0/fill/0"]);
    }

    #[test]
    fn a_moved_paint_slot_does_not_compare_unusable_pixels() {
        let before = scene();
        let mut after = before.clone();
        after.layers[0].id = "moved-row".into();
        after.layers[0].bounds.x += 8.;
        if let Primitive::Image { rect, .. } = &mut after.primitives[0] {
            rect.x += 8.;
        }
        let mut image =
            Pixmap::decode_png(&before.asset_data[std::path::Path::new("proof.png")]).unwrap();
        image.pixels_mut()[0] =
            tiny_skia::PremultipliedColorU8::from_rgba(200, 10, 20, 255).unwrap();
        after
            .asset_data
            .insert("proof.png".into(), Arc::from(image.encode_png().unwrap()));
        let mut cache = TreeCache::default();
        cache.prepare(&before, 1.).unwrap();
        cache.prepare(&after, 1.).unwrap();
        let raster = cache.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap();
        assert_eq!(raster.base_key, None);
        assert_eq!(raster.changed, Damage::full(8, 8));
    }
    /// B0605: `pixel_difference` (rows as slices) finds the damage of the texel scan from before
    /// (`B0584_OFF` 128): anti-aliased bodies of several sizes at sub-pixel shifts, random ink in
    /// equal and unequal sizes with transparent or inked tails, and one changed texel first, in
    /// the middle and last. Every pair is compared both ways.
    #[test]
    fn pixel_difference_by_rows_finds_the_damage_of_the_texel_scan() {
        fn check(before: &Pixmap, after: &Pixmap, case: &str) -> Damage {
            for (a, b) in [(before, after), (after, before)] {
                B0584_OFF.set(128);
                let want = pixel_difference(a, b);
                B0584_OFF.set(0);
                assert_eq!(pixel_difference(a, b), want, "{case}");
            }
            pixel_difference(before, after)
        }
        // A translucent oval: anti-aliased rims, as a shadow's or a glyph's.
        let shaded = |w: u32, h: u32, phase: f32| {
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let mut paint = Paint::default();
            paint.set_color_rgba8(200, 120, 40, 180);
            let (ow, oh) = (w as f32 - 1.5, h as f32 - 1.);
            let oval = tiny_skia::Rect::from_xywh(phase, phase * 0.5, ow, oh).unwrap();
            let path = PathBuilder::from_oval(oval).unwrap();
            let identity = Transform::identity();
            pixmap.fill_path(&path, &paint, FillRule::Winding, identity, None);
            pixmap
        };
        let phases = [0., 0.3, 0.5, 0.77];
        for (w, h) in [(4, 4), (9, 7), (31, 26), (64, 7)] {
            for (i, &phase) in phases.iter().enumerate() {
                let before = shaded(w, h, phase);
                for (dw, dh) in [(0, 0), (1, 0), (0, 1), (2, 1), (-1, -2), (3, -1)] {
                    let (w2, h2) = ((w as i32 + dw).max(4) as u32, (h as i32 + dh).max(4) as u32);
                    for shift in [phase, phases[(i + 1) % 4]] {
                        let case = format!("{w}x{h} at {phase} -> {w2}x{h2} at {shift}");
                        check(&before, &shaded(w2, h2, shift), &case);
                    }
                }
            }
        }
        // Random ink in blocks; the rest is transparent.
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % u64::from(n)) as u32
        };
        fn ink(next: &mut dyn FnMut(u32) -> u32) -> [u8; 4] {
            let alpha = 1 + next(255) as u8;
            [next(256) as u8, next(256) as u8, next(256) as u8, alpha]
        }
        for case in 0..600 {
            let (w, h) = (1 + next(48), 1 + next(24));
            let (w2, h2) = if case % 3 == 0 {
                (w, h)
            } else {
                (1 + next(48), 1 + next(24))
            };
            let mut before = Pixmap::new(w, h).unwrap();
            let mut after = Pixmap::new(w2, h2).unwrap();
            for _ in 0..next(4) {
                let (x, y, color) = (next(w), next(h), ink(&mut next));
                let texels = before.data_mut().as_chunks_mut::<4>().0;
                for (i, texel) in texels.iter_mut().enumerate() {
                    let (tx, ty) = (i as u32 % w, i as u32 / w);
                    if tx >= x && ty >= y && tx < x + 9 && ty < y + 5 {
                        *texel = color;
                    }
                }
            }
            // The same texels where both have them, ink in its tail every other case, and a few
            // changed texels.
            let texels = after.data_mut().as_chunks_mut::<4>().0;
            for (i, texel) in texels.iter_mut().enumerate() {
                let (x, y) = (i as u32 % w2, i as u32 / w2);
                if x < w && y < h {
                    *texel = before.data().as_chunks::<4>().0[(y * w + x) as usize];
                } else if case % 2 == 0 && next(6) == 0 {
                    *texel = ink(&mut next);
                }
            }
            for _ in 0..next(4) {
                let at = next(w2 * h2) as usize;
                after.data_mut().as_chunks_mut::<4>().0[at] = ink(&mut next);
            }
            check(
                &before,
                &after,
                &format!("case {case}: {w}x{h} -> {w2}x{h2}"),
            );
        }
        // One changed texel, first, in the middle and last: in place, and as the ink of a raster
        // one texel wider and taller (its last texel).
        for (w, h) in [(1, 1), (3, 1), (1, 4), (5, 3), (17, 9), (64, 7)] {
            let crop = tiny_skia::IntRect::from_xywh(2, 2, w, h).unwrap();
            let base = shaded(w + 4, h + 4, 0.3).clone_rect(crop).unwrap();
            for at in [0, w * h / 2, w * h - 1] {
                let mut changed = base.clone();
                changed.data_mut()[at as usize * 4 + 1] ^= 1;
                let (x, y) = (at % w, at / w);
                let case = format!("{w}x{h}, texel {at}");
                assert_eq!(check(&base, &changed, &case), Damage { x, y, w: 1, h: 1 });
            }
            let mut wider = Pixmap::new(w + 1, h + 1).unwrap();
            for y in 0..h as usize {
                let (row, stride) = (y * w as usize * 4, (w as usize + 1) * 4);
                wider.data_mut()[y * stride..][..w as usize * 4]
                    .copy_from_slice(&base.data()[row..][..w as usize * 4]);
            }
            let last = wider.data().len() - 4;
            wider.data_mut()[last..].copy_from_slice(&[9, 9, 9, 9]);
            let case = format!("{w}x{h} -> one wider and taller");
            let damage = Damage {
                x: w,
                y: h,
                w: 1,
                h: 1,
            };
            assert_eq!(check(&base, &wider, &case), damage);
        }
    }

    #[test]
    fn replacement_raster_delta_uses_previous_paint_slot_and_repairs_exactly() {
        for scale in [1., 1.5] {
            for crop in [false, true] {
                let before = scene();
                let mut after = before.clone();
                after.layers[0].id = "replacement-row".into();
                after.resource_revision += 1;
                let mut image =
                    Pixmap::decode_png(&before.asset_data[std::path::Path::new("proof.png")])
                        .unwrap();
                if crop {
                    image = image
                        .clone_rect(tiny_skia::IntRect::from_xywh(0, 0, 6, 8).unwrap())
                        .unwrap();
                    if let Primitive::Image { rect, .. } = &mut after.primitives[0] {
                        rect.w = 6.;
                    }
                } else {
                    image.pixels_mut()[3 * 8 + 2] =
                        tiny_skia::PremultipliedColorU8::from_rgba(200, 10, 20, 255).unwrap();
                }
                after
                    .asset_data
                    .insert("proof.png".into(), Arc::from(image.encode_png().unwrap()));
                let mut cache = TreeCache::default();
                cache.prepare(&before, scale).unwrap();
                let old = cache.frame.as_ref().unwrap().clone();
                cache.trim_idle();
                cache.prepare(&after, scale).unwrap();
                let new = cache.frame.as_ref().unwrap().clone();
                assert_ne!(old.items[0].id, new.items[0].id);
                let old_raster = old.items[0].raster.as_ref().unwrap();
                let new_raster = new.items[0].raster.as_ref().unwrap();
                assert_eq!(new_raster.base_key, Some(old_raster.key));
                assert!(
                    new_raster.changed.w > 0 && new_raster.changed.w < new_raster.pixels.width()
                );
                let builds = cache.builds;
                cache.prepare(&before, scale).unwrap();
                let reverted = cache.frame.as_ref().unwrap().clone();
                assert_eq!(
                    cache.builds, builds,
                    "cached pixels must not be baked again"
                );
                assert_eq!(
                    reverted.items[0].raster.as_ref().unwrap().base_key,
                    Some(new_raster.key)
                );
                for (old, new) in [(&old, &new), (&new, &reverted)] {
                    for offset in [(0., 0.), (0.3333, -0.5)] {
                        let mut tracker = crate::damage::FrameDamage::default();
                        tracker.update(old, offset, 1., 40, 40).unwrap();
                        let damage = tracker
                            .update(new, offset, 1., 40, 40)
                            .unwrap()
                            .into_iter()
                            .fold(Damage::full(0, 0), Damage::union);
                        for format in [crate::PixelFormat::Rgba, crate::PixelFormat::Bgra] {
                            let mut repaired = vec![0; 40 * 40 * 4];
                            let mut expected = repaired.clone();
                            for (frame, bytes, damage) in [
                                (old.as_ref(), repaired.as_mut_slice(), Damage::full(40, 40)),
                                (new.as_ref(), expected.as_mut_slice(), Damage::full(40, 40)),
                            ] {
                                paint(
                                    frame,
                                    offset,
                                    ShmTarget {
                                        bytes,
                                        width: 40,
                                        height: 40,
                                        scale,
                                        format,
                                    },
                                    damage,
                                )
                                .unwrap();
                            }
                            paint(
                                new.as_ref(),
                                offset,
                                ShmTarget {
                                    bytes: &mut repaired,
                                    width: 40,
                                    height: 40,
                                    scale,
                                    format,
                                },
                                damage,
                            )
                            .unwrap();
                            assert!(
                                repaired == expected,
                                "replacement raster repair at scale{scale}, offset{offset:?}"
                            );
                        }
                    }
                }
            }
        }
    }
    fn scene() -> Scene {
        let mut image = Pixmap::new(8, 8).unwrap();
        image.fill(tiny_skia::Color::from_rgba8(20, 40, 80, 255));
        Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 1,
            asset_data: BTreeMap::from([(
                "proof.png".into(),
                Arc::from(image.encode_png().unwrap()),
            )]),
            clips: BTreeMap::new(),
            layers: vec![crate::SceneLayer {
                id: "row".into(),
                parent: None,
                own: 0..1,
                subtree_end: 1,
                bounds: Rect::new(2., 2., 8., 8.),
                scroll: None,
            }],
            prepared: Default::default(),
            font_files: vec![],
            width: 24.,
            slide: None,
            primitives: vec![
                Primitive::Image {
                    opacity: 1.,
                    blur: 0.,
                    fit: crate::ImageFit::Fill,
                    clip_polygon: None,
                    bake_size: None,
                    radius: 0.,
                    tint: None,
                    rect: Rect::new(2., 2., 8., 8.),
                    path: "proof.png".into(),
                },
                Primitive::Rounded {
                    rect: Rect::new(2., 12., 8., 3.),
                    radius: 0.,
                    fill: [40, 100, 30, 255],
                    border: None,
                    radial: None,
                },
            ],
            offset: (0., 0.),
            bounds: Rect::new(0., 0., 24., 20.),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        }
    }

    /// B0462: images that each need a real bake: (kind, px, count); distinct bytes per `seed`.
    fn bake_scene(specs: &[(&'static str, u32, usize)], seed: u32) -> (Scene, Vec<&'static str>) {
        let mut scene = scene();
        scene.width = 4000.;
        scene.bounds = Rect::new(0., 0., 4000., 4000.);
        scene.layers.clear();
        scene.asset_data.clear();
        scene.primitives.clear();
        let disc: Vec<[f32; 2]> = (0..32)
            .map(|i| {
                let a = i as f32 / 32. * std::f32::consts::TAU;
                [0.5 + 0.5 * a.cos(), 0.5 + 0.5 * a.sin()]
            })
            .collect();
        let mut kinds = Vec::new();
        for &(kind, px, count) in specs {
            for _ in 0..count {
                let n = kinds.len() as u32;
                kinds.push(kind);
                let svg = kind.starts_with("svg");
                let path = PathBuf::from(format!(
                    "bake-{seed}-{n}.{}",
                    if svg { "svg" } else { "jpg" }
                ));
                let bytes: Vec<u8> = if svg {
                    let c = seed.wrapping_mul(2654435761).wrapping_add(n) & 0xffffff;
                    let shape = if kind.contains("tint") {
                        format!(
                            "<filter id='b'><feGaussianBlur stdDeviation='20'/></filter><circle cx='{0}' cy='{0}' r='{1}' fill='#{c:06x}' filter='url(#b)'/>",
                            px / 2,
                            px / 3
                        )
                    } else {
                        format!(
                            "<defs><radialGradient id='g'><stop offset='0' stop-color='#{c:06x}'/><stop offset='1' stop-color='#102030'/></radialGradient></defs><rect width='{px}' height='{px}' fill='url(#g)'/>"
                        )
                    };
                    format!("<svg xmlns='http://www.w3.org/2000/svg' width='{px}' height='{px}'>{shape}</svg>").into_bytes()
                } else {
                    let mut state = seed.wrapping_mul(7919).wrapping_add(n) | 1;
                    let rgb: Vec<u8> = (0..640 * 400 * 3)
                        .map(|i| {
                            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                            ((i / 3 % 640) as u32 / 3 + (state >> 27)) as u8
                        })
                        .collect();
                    let mut jpeg = Vec::new();
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
                        .encode(&rgb, 640, 400, image::ExtendedColorType::Rgb8)
                        .unwrap();
                    jpeg
                };
                scene.asset_data.insert(path.clone(), Arc::from(bytes));
                scene.primitives.push(Primitive::Image {
                    opacity: 1.,
                    rect: Rect::new(
                        (n % 8) as f32 * 600.,
                        (n / 8) as f32 * 600.,
                        px as f32,
                        px as f32,
                    ),
                    path,
                    fit: crate::ImageFit::Cover,
                    blur: 0.,
                    clip_polygon: (!svg).then(|| disc.clone()),
                    bake_size: None,
                    radius: 0.,
                    tint: kind.contains("tint").then_some([200, 120, 40, 255]),
                });
            }
        }
        (scene, kinds)
    }
    /// The payloads a cache that bakes nothing itself prepared for `scene`, in primitive order.
    fn unbaked(scene: &Scene) -> Vec<Arc<ImagePayload>> {
        let mut cache = TreeCache::default().with_image_policy(ImagePolicy::DeferredUpload);
        cache.prepare(scene, 1.).unwrap();
        let frame = cache.frame.as_ref().unwrap();
        frame
            .items
            .iter()
            .map(|i| i.image.clone().unwrap())
            .collect()
    }
    const SMALL_STAGE: [(&str, u32, usize); 2] = [("cover_disc_555", 555, 6), ("svg_555", 555, 2)];
    #[test]
    fn a_bake_of_several_new_images_runs_on_scoped_threads() {
        let (scene, _) = bake_scene(&SMALL_STAGE, 0x100);
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&scene, 1.).unwrap();
        let items = &worker.frame.as_ref().unwrap().items;
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        // Not `bake_threads()`: the red check changes its cap and this must see it.
        let expected = items.len().min((cores / 2).clamp(1, 4));
        let bakers = BAKERS.lock().unwrap();
        let threads: std::collections::HashSet<_> = items
            .iter()
            .map(|item| {
                let payload = item.image.as_ref().unwrap();
                assert!(payload.hydrated.load(std::sync::atomic::Ordering::Acquire));
                bakers[&payload.key]
            })
            .collect();
        println!(
            "BAKE_THREADS bake_threads={} expected={expected} distinct={}",
            bake_threads(),
            threads.len()
        );
        assert_eq!(threads.len(), expected);
    }
    #[test]
    fn a_parallel_bake_matches_the_serial_bake_byte_for_byte() {
        let (scene, _) = bake_scene(&SMALL_STAGE, 0x200);
        let (serial, parallel) = (unbaked(&scene), unbaked(&scene));
        serial.iter().for_each(|p| p.prepare().unwrap());
        prepare_images(&parallel).unwrap();
        for (a, b) in serial.iter().zip(&parallel) {
            let (a, b) = (a.take_upload().unwrap(), b.take_upload().unwrap());
            assert!(a.pixels.data() == b.pixels.data());
        }
    }
    #[test]
    fn a_bake_with_an_undecodable_image_among_valid_ones_fails_only_that_image() {
        let (mut scene, _) = bake_scene(&SMALL_STAGE, 0x300);
        let Some(Primitive::Image { path, .. }) = scene.primitives.get(3) else {
            unreachable!()
        };
        scene
            .asset_data
            .insert(path.clone(), Arc::from(&b"not an image"[..]));
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        // B0545: it draws nothing; before, it failed the frame (and so the view).
        worker.prepare(&scene, 1.).unwrap();
        let frame = worker.frame.as_ref().unwrap();
        let images: Vec<_> = frame
            .items
            .iter()
            .filter_map(|i| i.image.as_ref())
            .collect();
        assert!(images.iter().all(|p| p.failure().is_some() == p.pending()));
        assert_eq!(images.iter().filter(|p| p.pending()).count(), 1);
    }
    #[test]
    #[ignore = "timing, in release: the B0462 night checks print it"]
    fn stage_bake_time() {
        let stage = [
            ("cover_disc_555", 555, 5),
            ("svg_555", 555, 2),
            ("svg_688_tint", 688, 1),
            ("cover_disc_167", 167, 6),
        ];
        let best = |parallel: bool, specs: &[(&'static str, u32, usize)]| {
            let mut wall = f64::MAX;
            let mut per_kind = BTreeMap::<&str, f64>::new();
            for run in 0..5 {
                let (scene, kinds) = bake_scene(specs, 0x1000 + run + 100 * parallel as u32);
                let payloads = unbaked(&scene);
                let start = std::time::Instant::now();
                if parallel {
                    prepare_images(&payloads).unwrap();
                } else {
                    let mut sum = BTreeMap::<&str, (f64, f64)>::new();
                    for (p, kind) in payloads.iter().zip(&kinds) {
                        let one = std::time::Instant::now();
                        p.prepare().unwrap();
                        let e = sum.entry(kind).or_default();
                        (e.0, e.1) = (e.0 + one.elapsed().as_secs_f64() * 1e3, e.1 + 1.);
                    }
                    for (kind, (ms, n)) in sum {
                        let slot = per_kind.entry(kind).or_insert(f64::MAX);
                        *slot = slot.min(ms / n);
                    }
                }
                wall = wall.min(start.elapsed().as_secs_f64() * 1e3);
            }
            (wall, per_kind)
        };
        let (serial, per_kind) = best(false, &stage);
        println!("STAGE_BAKE mode=serial threads=1 wall_ms={serial:.2}");
        let (parallel, _) = best(true, &stage);
        println!(
            "STAGE_BAKE mode=parallel threads={} wall_ms={parallel:.2}",
            bake_threads()
        );
        let (_, at_400) = best(false, &[("cover_disc_400", 400, 5)]);
        for (kind, ms) in per_kind.into_iter().chain(at_400) {
            println!("BAKE_KIND kind={kind} ms={ms:.2}");
        }
    }
    #[test]
    fn picker_snapshot_opens_with_twenty_four_4k_image_entries_at_scale_1_5() {
        let _serial = LARGE_RASTER_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        let mut source = Pixmap::new(3840, 2160).unwrap();
        source.fill(tiny_skia::Color::from_rgba8(24, 48, 72, 255));
        let encoded: Arc<[u8]> = Arc::from(source.encode_png().unwrap());
        drop(source);

        let mut picker = scene();
        picker.width = 2880.;
        picker.bounds = Rect::new(0., 0., 2880., 1800.);
        picker.layers.clear();
        picker.asset_data.clear();
        picker.primitives.clear();
        for index in 0..24 {
            let path = PathBuf::from(format!("wallpaper-{index}.png"));
            picker.asset_data.insert(path.clone(), encoded.clone());
            let col = index % 6;
            let row = index / 6;
            picker.primitives.push(Primitive::Image {
                opacity: 1.,
                rect: Rect::new(col as f32 * 480., row as f32 * 420., 460., 380.),
                path,
                fit: crate::ImageFit::Cover,
                blur: 0.,
                clip_polygon: None,
                bake_size: None,
                radius: 0.,
                tint: None,
            });
        }

        let mut image_cache = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        image_cache
            .prepare(&picker, 1.5)
            .expect("the 24-card visible set fits its 40 MiB owner budget");
        let budget = image_cache.resource_budget.as_ref().unwrap().clone();
        assert!(budget.used() <= 40 * bead_core::cache::MIB);
        picker
            .prepared
            .insert(1.5f32.to_bits(), image_cache.frame.clone().unwrap());

        // Each visible thumbnail is 690×570 RGBA at the real 1.5 effective
        // scale (~1.50 MiB); 24 entries total about 36 MiB, within the picker
        // owner's 40 MiB retained budget. The 4K source files are decoded to
        // their card extents before retention, leaving roughly 4 MiB for
        // encoded thumbnails and metadata.
        let snapshot = TreeCpuRenderer::prepare_snapshot(&picker, 1.5)
            .expect("cache pressure must not reject a picker-sized image set");
        let mut renderer = snapshot.accept().expect("snapshot stays admitted");
        assert_eq!(picker.primitives.len(), 24);
        assert!(
            renderer.flattened.is_some() || renderer.cache.frame.is_some(),
            "the flattened snapshot or retained CPU frame is ready"
        );
        let mut output = Pixmap::new(4320, 2700).unwrap();
        renderer
            .render(
                &picker,
                ShmTarget {
                    bytes: output.data_mut(),
                    width: 4320,
                    height: 2700,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                },
                Damage::full(4320, 2700),
            )
            .unwrap();
        assert!(output.data().iter().any(|byte| *byte != 0));
    }

    fn clipped_wallpaper_scene(count: usize, first_x: f32) -> Scene {
        let mut scene = scene();
        scene.width = 32.;
        scene.bounds = Rect::new(0., 0., 32., 24.);
        scene.primitives.clear();
        scene.clips.clear();
        scene.font_files = vec![
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        for row in 0..count {
            let x = if row == 0 {
                first_x
            } else {
                100. + row as f32 * 20.
            };
            scene.primitives.push(Primitive::Image {
                opacity: 1.,
                blur: 0.,
                fit: crate::ImageFit::Fill,
                clip_polygon: None,
                bake_size: None,
                radius: 0.,
                tint: None,
                rect: Rect::new(x, 2., 512., 512.),
                path: "proof.png".into(),
            });
            scene.clips.insert(row, Rect::new(0., 0., 24., 24.));
        }
        scene.primitives.push(Primitive::Text {
            rect: Rect::new(first_x, 16., 16., 6.),
            text: "Wallpaper 0".into(),
            family: "IBM Plex Sans".into(),
            size: 5.,
            color: [255, 255, 255, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        });
        scene.clips.insert(count, Rect::new(0., 0., 24., 24.));
        let length = scene.primitives.len();
        scene.layers = vec![crate::SceneLayer {
            id: "viewport".into(),
            parent: None,
            own: 0..length,
            subtree_end: length,
            bounds: Rect::new(0., 0., 24., 24.),
            scroll: None,
        }];
        scene.prepared.clear();
        scene
    }

    fn set_primitive_x(primitive: &mut Primitive, x: f32) {
        match primitive {
            Primitive::Image { rect, .. } | Primitive::Text { rect, .. } => rect.x = x,
            _ => unreachable!(),
        }
    }

    fn frame_raster_bytes(frame: &Frame) -> usize {
        frame
            .items
            .iter()
            .filter_map(|item| item.raster.as_ref())
            .map(|raster| raster.pixels.data().len())
            .sum()
    }

    fn frame_raster_charge(frame: &Frame) -> usize {
        frame
            .items
            .iter()
            .filter_map(|item| item.raster.as_ref())
            .map(|raster| raster._charge.bytes())
            .sum()
    }

    fn cache_frame_raster_charge(cache: &TreeCache, frame: &Frame) -> usize {
        let mut seen = std::collections::BTreeSet::new();
        let mut bytes = 0;
        for raster in cache
            .entries
            .values()
            .flat_map(|entry| std::iter::once(&entry.raster).chain(entry.previous.iter()))
            .chain(frame.items.iter().filter_map(|item| item.raster.as_ref()))
        {
            if seen.insert(Arc::as_ptr(raster) as usize) {
                bytes += raster._charge.bytes();
            }
        }
        bytes
    }

    fn frame_pixels(frame: &Frame, scene: &Scene, scale: f32) -> Vec<u8> {
        let width = (scene.bounds.w * scale).ceil() as u32;
        let height = (scene.bounds.h * scale).ceil() as u32;
        let mut bytes = vec![0; width as usize * height as usize * 4];
        paint(
            frame,
            scene.offset,
            ShmTarget {
                bytes: &mut bytes,
                width,
                height,
                scale,
                format: PixelFormat::Rgba,
            },
            Damage::full(width, height),
        )
        .unwrap();
        bytes
    }

    fn render_cpu_frame(
        renderer: &mut TreeCpuRenderer,
        scene: &Scene,
        scale: f32,
        format: PixelFormat,
    ) -> Vec<u8> {
        let width = (scene.bounds.w * scale).ceil() as u32;
        let height = (scene.bounds.h * scale).ceil() as u32;
        let mut bytes = vec![0; width as usize * height as usize * 4];
        renderer
            .prepare(scene, scale)
            .and_then(|()| {
                renderer.render(
                    scene,
                    ShmTarget {
                        bytes: &mut bytes,
                        width,
                        height,
                        scale,
                        format,
                    },
                    Damage::full(width, height),
                )
            })
            .unwrap();
        bytes
    }

    fn assert_snapshot_pixels_match_reference(
        snapshot: &mut TreeCpuRenderer,
        scene: &Scene,
        scale: f32,
    ) {
        for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
            let actual = render_cpu_frame(snapshot, scene, scale, format);
            let mut reference = TreeCpuRenderer::with_opaque_composition(OpaqueComposition::Cached);
            let expected = render_cpu_frame(&mut reference, scene, scale, format);
            assert_eq!(
                actual, expected,
                "snapshot pixels at scale={scale} format={format:?}"
            );
        }
    }

    fn scrolling_wallpaper_window(total: usize, first: usize) -> Scene {
        let mut scene = scene();
        scene.width = 32.;
        scene.bounds = Rect::new(0., 0., 32., 24.);
        scene.primitives.clear();
        scene.clips.clear();
        scene.layers.clear();
        scene.prepared.clear();
        for row in first..(first + 3).min(total) {
            let index = scene.primitives.len();
            let y = (row - first) as f32 * 8.;
            scene.primitives.push(Primitive::Image {
                opacity: 1.,
                blur: 0.,
                fit: crate::ImageFit::Fill,
                clip_polygon: None,
                bake_size: None,
                radius: 0.,
                tint: None,
                rect: Rect::new(2., y, 12., 6.),
                path: "proof.png".into(),
            });
            scene.clips.insert(index, Rect::new(0., 0., 32., 24.));
            scene.layers.push(crate::SceneLayer {
                id: format!("wallpaper-{row}").into(),
                parent: None,
                own: index..index + 1,
                subtree_end: index + 1,
                bounds: Rect::new(0., y, 24., 8.),
                scroll: None,
            });
        }
        scene
    }

    fn image_scene_at(opacity: f32) -> Scene {
        let mut scene = scene();
        scene.primitives.truncate(1);
        if let Primitive::Image { opacity: o, .. } = &mut scene.primitives[0] {
            *o = opacity;
        }
        scene
    }
    fn render_image(cache: &mut TreeCache, scene: &Scene) -> Vec<u8> {
        cache.prepare(scene, 1.).unwrap();
        let mut bytes = vec![0; 24 * 24 * 4];
        paint(
            cache.frame.as_ref().unwrap(),
            (0., 0.),
            ShmTarget {
                bytes: &mut bytes,
                width: 24,
                height: 24,
                scale: 1.,
                format: crate::PixelFormat::Rgba,
            },
            Damage::full(24, 24),
        )
        .unwrap();
        bytes
    }
    #[test]
    fn an_image_that_cannot_load_draws_nothing_and_never_fails_the_view() {
        // B0545: a launcher row's icon no host supplied and a corrupt cover, beside an image and a
        // fill that load: every policy still prepares the view, and the CPU draws the rest.
        let mut scene = scene();
        for (path, fit) in [
            ("@icon:no-such-app", crate::ImageFit::Fill),
            ("broken.png", crate::ImageFit::Cover),
        ] {
            scene.primitives.push(Primitive::Image {
                opacity: 1.,
                blur: 0.,
                fit,
                clip_polygon: None,
                bake_size: None,
                radius: 0.,
                tint: None,
                rect: Rect::new(12., 2., 8., 8.),
                path: path.into(),
            });
        }
        scene.asset_data.insert(
            "broken.png".into(),
            Arc::from(&b"\x89PNG\r\n\x1a\nnot a png"[..]),
        );
        for policy in [ImagePolicy::UploadOnly, ImagePolicy::DeferredUpload] {
            let mut cache = TreeCache::default().with_image_policy(policy);
            cache.prepare(&scene, 1.).unwrap();
        }
        let pixels = render_image(&mut TreeCache::default(), &scene);
        let alpha = |x: usize, y: usize| pixels[(y * 24 + x) * 4 + 3];
        assert_eq!([alpha(4, 4), alpha(4, 13), alpha(14, 4)], [255, 255, 0]);
    }
    #[test]
    fn a_file_that_failed_to_load_shows_once_it_is_written_and_retries_are_paced() {
        // B0545: the blank is not kept under the file's key. A new revision reads the file again at
        // once; within one revision a prepare 2 s after the failure does, and none sooner.
        let dir = std::env::temp_dir().join(format!("bead-b0545-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("late.png");
        let _ = std::fs::remove_file(&path);
        let mut scene = scene();
        scene.asset_data.clear();
        if let Primitive::Image { path: image, .. } = &mut scene.primitives[0] {
            *image = path.clone();
        }
        let mut image = Pixmap::new(8, 8).unwrap();
        image.fill(tiny_skia::Color::from_rgba8(20, 40, 80, 255));
        let png = image.encode_png().unwrap();
        let mut cache = TreeCache::default();
        let mut alpha = |revision: u64| {
            scene.resource_revision = revision;
            render_image(&mut cache, &scene)[(4 * 24 + 4) * 4 + 3]
        };
        assert_eq!(alpha(1), 0);
        std::fs::write(&path, &png).unwrap();
        assert_eq!(alpha(1), 0, "paced: not read again yet");
        assert_eq!(alpha(2), 255, "a new revision reads it at once");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(alpha(3), 0);
        std::fs::write(&path, &png).unwrap();
        for (known, _, at) in crate::failed_images().iter_mut() {
            if *known == path {
                *at -= std::time::Duration::from_secs(3);
            }
        }
        assert_eq!(alpha(3), 255, "2 s on, the same revision reads it");
        assert!(!crate::image_failed(&path));
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn an_image_over_its_whole_budget_fails_for_good_and_a_refusal_passes() {
        // B0545: a 2560x1440 fill at scale 2 (56 MiB) can never fit the 40 MiB view budget.
        let budget = bead_core::cache::Budget::new("b0545-image-test", 100);
        let held = reserve_image(&budget, 60).unwrap();
        let later = reserve_image(&budget, 50).err().unwrap().to_string();
        let never = reserve_image(&budget, 101).err().unwrap().to_string();
        assert!(refused(&later) && !refused(&never), "{never}");
        drop(held);
    }
    #[test]
    fn a_zero_opacity_image_waits_in_prefetch_and_never_holds_its_frame() {
        // B0377: a far pick's ~24 new pearls start at opacity 0, and baking them held frame 0.
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&image_scene_at(0.), 1.).unwrap();
        let hidden = &worker.frame.as_ref().unwrap().items[0];
        assert!(
            hidden.image.is_none() && hidden.raster.is_none(),
            "not baked, not gating"
        );
        let payload = worker.next_prefetch().expect("left to the worker");
        assert!(payload.pending());
        // The presenter takes the worker's frame as prepared.
        let mut scene = image_scene_at(0.);
        scene
            .prepared
            .insert(1f32.to_bits(), worker.frame.clone().unwrap());
        let mut ui = TreeCache::default().with_image_policy(ImagePolicy::DeferredUpload);
        ui.prepare(&scene, 1.).unwrap();
        assert!(Arc::ptr_eq(
            ui.frame.as_ref().unwrap(),
            worker.frame.as_ref().unwrap()
        ));
        // Hydrated behind the frame, it shows as the same payload with nothing left to bake.
        payload.prepare().unwrap();
        assert!(worker.next_prefetch().is_none());
        worker.prepare(&image_scene_at(1.), 1.).unwrap();
        let shown = worker.frame.as_ref().unwrap().items[0]
            .image
            .clone()
            .unwrap();
        assert!(Arc::ptr_eq(&shown, &payload) && !shown.pending());
        // The upload takes its pixels. Faded out and back in, it keeps its item (so the GL keeps
        // its texture active) and nothing bakes it again.
        drop(payload.take_upload().unwrap());
        for opacity in [0., 1.] {
            worker.prepare(&image_scene_at(opacity), 1.).unwrap();
            let kept = worker.frame.as_ref().unwrap().items[0].image.clone();
            let kept = kept.is_some_and(|p| Arc::ptr_eq(&p, &payload) && p.pending());
            assert!(kept, "opacity {opacity}");
        }
        assert!(worker.next_prefetch().is_none());
    }
    #[test]
    fn bake_size_reuses_one_payload_while_only_the_rect_resizes() {
        let sized = |w: f32, bake: Option<(f32, f32)>| {
            let mut scene = scene();
            scene.primitives.truncate(1);
            if let Primitive::Image {
                rect, bake_size, ..
            } = &mut scene.primitives[0]
            {
                (rect.w, rect.h, *bake_size) = (w, w, bake);
            }
            scene
        };
        let payloads = |bake: Option<(f32, f32)>| {
            let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
            (8..12)
                .map(|w| {
                    worker.prepare(&sized(w as f32, bake), 1.5).unwrap();
                    worker.frame.as_ref().unwrap().items[0]
                        .image
                        .clone()
                        .unwrap()
                })
                .collect::<Vec<_>>()
        };
        let baked = payloads(Some((16., 16.)));
        assert!(baked.iter().all(|p| p.key == baked[0].key));
        assert!(baked.iter().all(|p| Arc::ptr_eq(p, &baked[0])), "one build");
        assert_eq!(
            (baked[0].width, baked[0].height),
            (24, 24),
            "bake_size x scale"
        );
        let plain = payloads(None);
        let keys: std::collections::BTreeSet<_> = plain.iter().map(|p| p.key).collect();
        assert!(keys.len() > 1, "without bake_size every size builds");
        // B0428: the Dense (CPU) path bakes at bake_size too, and paint stretches it.
        let mut dense = TreeCache::default();
        dense.prepare(&sized(10., Some((16., 16.))), 1.).unwrap();
        let raster = dense.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap();
        assert_eq!((raster.pixels.width(), raster.pixels.height()), (16, 16));
        assert_eq!(raster.extent(Rect::new(0., 0., 10., 10.), 1.), (10, 10));
    }
    /// B0428: a widening island's shadow (radius 17, blur 4) over an optional opaque backdrop.
    fn island_shadow(w: f32, h: f32, backdrop: bool) -> Scene {
        let mut scene = Scene::empty(320., 140.);
        if backdrop {
            let fill = [30, 40, 50, 255];
            scene.primitives = vec![Primitive::rounded(scene.bounds, 0., fill)];
        }
        scene.primitives.push(Primitive::Shadow {
            rect: Rect::new(4., 6., w, h),
            radius: 17.,
            blur: 4.,
            spread: 0.,
            dy: 0.,
            alpha: 1.,
        });
        scene
    }
    fn paint_damage(
        frame: &Frame,
        scale: f32,
        (width, height): (u32, u32),
        damage: Damage,
    ) -> Vec<u8> {
        let mut bytes = vec![0; width as usize * height as usize * 4];
        let format = PixelFormat::Rgba;
        let target = ShmTarget {
            bytes: &mut bytes,
            width,
            height,
            scale,
            format,
        };
        paint(frame, (0., 0.), target, damage).unwrap();
        bytes
    }
    #[test]
    fn a_resizing_cpu_shadow_bakes_one_template_and_paints_its_own_raster_bit_for_bit() {
        let (scale, size) = (1.5, (480, 210));
        let band = Damage {
            x: 100,
            y: 20,
            w: 300,
            h: 60,
        };
        for (h, template) in [(58., (126, 87)), (100., (126, 126))] {
            for backdrop in [false, true] {
                let mut cache = TreeCache::default();
                for step in 0..11 {
                    let scene = island_shadow(100. + 20. * step as f32, h, backdrop);
                    cache.prepare(&scene, scale).unwrap();
                    // The per-size raster: what an upload-policy cache (and the CPU before) bakes.
                    let mut own = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
                    own.prepare(&scene, scale).unwrap();
                    let (frame, own) = (cache.frame.as_ref().unwrap(), own.frame.as_ref().unwrap());
                    for damage in [Damage::full(size.0, size.1), band] {
                        assert!(
                            paint_damage(frame, scale, size, damage)
                                == paint_damage(own, scale, size, damage),
                            "h {h} backdrop {backdrop} step {step} damage {damage:?}"
                        );
                    }
                }
                assert_eq!(cache.builds, 1, "h {h}: one template for 11 widths");
                let frame = cache.frame.as_ref().unwrap();
                let raster = frame.items.last().unwrap().raster.as_ref().unwrap();
                assert_eq!((raster.pixels.width(), raster.pixels.height()), template);
            }
        }
    }
    /// B0428: a gradient bar (a volume fill) at `w` x 4 whose width follows its value.
    fn bar_scene(w: f32, bake_size: Option<(f32, f32)>) -> Scene {
        let mut bar = Pixmap::new(16, 4).unwrap();
        for (i, pixel) in bar.pixels_mut().iter_mut().enumerate() {
            let i = i as u8;
            *pixel =
                tiny_skia::PremultipliedColorU8::from_rgba(i * 4, 255 - i * 3, 90, 255).unwrap();
        }
        let mut scene = Scene::empty(220., 4.);
        let png = Arc::from(bar.encode_png().unwrap());
        scene.asset_data.insert("bar.png".into(), png);
        scene.primitives = vec![Primitive::Image {
            opacity: 1.,
            blur: 0.,
            fit: crate::ImageFit::Fill,
            clip_polygon: None,
            bake_size,
            radius: 0.,
            tint: None,
            rect: Rect::new(0., 0., w, 4.),
            path: "bar.png".into(),
        }];
        scene
    }
    #[test]
    fn a_cpu_bake_size_image_bakes_once_and_draws_its_bake_stretched() {
        let bake = Some((100., 4.));
        let mut cache = TreeCache::default();
        for step in 0..10 {
            let w = 50. + 150. * step as f32 / 9.;
            cache.prepare(&bar_scene(w, bake), 1.).unwrap();
        }
        assert_eq!(cache.builds, 1, "one bake for 10 widths");
        // At its bake size it is the per-rect raster, pixel for pixel.
        let pixels = |cache: &mut TreeCache, scene: &Scene| {
            cache.prepare(scene, 1.).unwrap();
            let frame = cache.frame.as_ref().unwrap();
            paint_damage(frame, 1., (220, 4), Damage::full(220, 4))
        };
        let baked = pixels(&mut cache, &bar_scene(100., bake));
        assert!(baked == pixels(&mut TreeCache::default(), &bar_scene(100., None)));
        // At twice the bake each texel is drawn twice, and nothing past the rect.
        let wide = pixels(&mut cache, &bar_scene(200., bake));
        for (y, x) in (0..4).flat_map(|y| (0..220).map(move |x| (y, x))) {
            let at = |bytes: &[u8], x: usize| bytes[(y * 220 + x) * 4..][..4].to_vec();
            let want = if x < 200 {
                at(&baked, x / 2)
            } else {
                vec![0; 4]
            };
            assert_eq!(at(&wide, x), want, "x {x} y {y}");
        }
        assert_eq!(cache.builds, 1);
    }
    #[test]
    fn a_cpu_bake_size_image_with_corners_a_clip_or_a_crop_keeps_its_per_rect_raster() {
        // B0428b: a stretched bake would squash rounded corners (a host's rounded veil ramp).
        let shaped = |w: f32, bake, shape: u8| {
            let mut scene = bar_scene(w, bake);
            if let Primitive::Image {
                radius,
                clip_polygon,
                fit,
                ..
            } = &mut scene.primitives[0]
            {
                match shape {
                    0 => *radius = 2.,
                    1 => *clip_polygon = Some(vec![[0., 0.], [1., 0.], [0., 1.]]),
                    _ => *fit = crate::ImageFit::Cover,
                }
            }
            scene
        };
        let pixels = |scene: &Scene| {
            let mut cache = TreeCache::default();
            cache.prepare(scene, 1.).unwrap();
            let frame = cache.frame.as_ref().unwrap();
            let raster = frame.items[0].raster.as_ref().unwrap();
            assert!(raster.stretch.is_none(), "not stretched");
            paint_damage(frame, 1., (220, 4), Damage::full(220, 4))
        };
        for shape in 0..3 {
            let baked = pixels(&shaped(200., Some((100., 4.)), shape));
            assert!(baked == pixels(&shaped(200., None, shape)), "shape {shape}");
        }
    }
    #[test]
    fn an_upload_cache_never_draws_a_dense_frame_with_a_stretched_shadow() {
        // B0428: GL draws rasters 1:1, and a Dense frame can reach it (a B0336 CPU-to-GL handoff).
        let (scale, mut scene) = (1.5, island_shadow(200., 58., false));
        let stretched = |frame: &Frame| frame.items[0].raster.as_ref().unwrap().stretch.is_some();
        let mut cache = TreeCache::default();
        cache.prepare(&scene, scale).unwrap();
        let dense = cache.frame.clone().unwrap();
        assert!(stretched(&dense));
        // The worker's cache back on its upload policy re-keys to the per-size raster.
        cache.set_image_policy(ImagePolicy::UploadOnly);
        cache.prepare(&scene, scale).unwrap();
        let own = cache.frame.clone().unwrap();
        let raster = own.items[0].raster.as_ref().unwrap();
        let shape = (
            raster.pixels.width(),
            raster.pixels.height(),
            raster.stretch,
        );
        assert_eq!(shape, (300, 87, None));
        // A GL presenter's cache handed the Dense frame prepares its own instead.
        scene.prepared.insert(scale.to_bits(), dense.clone());
        let mut gl = TreeCache::default().with_image_policy(ImagePolicy::DeferredUpload);
        gl.prepare(&scene, scale).unwrap();
        let drawn = gl.frame.clone().unwrap();
        assert!(!Arc::ptr_eq(&drawn, &dense) && !stretched(&drawn));
        scene.prepared.insert(scale.to_bits(), own.clone());
        gl.prepare(&scene, scale).unwrap();
        assert!(
            Arc::ptr_eq(gl.frame.as_ref().unwrap(), &own),
            "a per-size frame is adopted"
        );
        // B0622: nor in the poses it derives from a revealing panel's open state (the slow path).
        let mut panel = edge_shadow_sized((300., 120.), bead_core::Edge::Top);
        let mut worker = TreeCache::default().with_image_policy(ImagePolicy::UploadOnly);
        worker.prepare(&panel, scale).unwrap();
        panel
            .prepared
            .insert(scale.to_bits(), worker.frame.clone().unwrap());
        for progress in [0.9, 0.5, 0.1] {
            panel.panel_offset(progress, false);
            gl.prepare(&panel, scale).unwrap();
            let items = &gl.frame.as_ref().unwrap().items;
            assert!(items.iter().any(|item| item.id.ends_with("/pose")));
            let stretched = items.iter().filter_map(|item| item.raster.as_ref());
            let stretched = stretched.filter(|raster| raster.stretch.is_some()).count();
            assert_eq!(
                stretched, 0,
                "stretched rasters in the GL pose at {progress}"
            );
        }
    }
    /// B0598: a stretched raster painted first copies the texels `blend_over` gathered onto the
    /// cleared damage (`B0584_OFF` 32), byte for byte over sizes, scales and sub-pixel phases.
    #[test]
    fn a_stretched_raster_painted_first_copies_what_it_blended() {
        let cases = [
            (100., 58., 0.),
            (170., 100., 0.3),
            (250., 90., 0.5),
            (300., 120., 0.77),
        ];
        for scale in [1., 1.25, 1.5, 2.] {
            for (w, h, phase) in cases {
                let mut shadow = island_shadow(w, h, false);
                if let Primitive::Shadow { rect, .. } = &mut shadow.primitives[0] {
                    (rect.x, rect.y) = (rect.x + phase, rect.y + phase / 2.);
                }
                for scene in [shadow, bar_scene(w * 0.7, Some((100., 4.)))] {
                    let mut cache = TreeCache::default();
                    cache.prepare(&scene, scale).unwrap();
                    let frame = cache.frame.as_ref().unwrap();
                    assert!(frame.items[0].raster.as_ref().unwrap().stretch.is_some());
                    let (x, y) = (scene.bounds.w * scale, scene.bounds.h * scale);
                    let size = (x.ceil() as u32, y.ceil() as u32);
                    let band = Damage {
                        x: size.0 / 5,
                        y: size.1 / 6,
                        w: size.0 / 2 + 1,
                        h: size.1 / 2 + 1,
                    };
                    for damage in [Damage::full(size.0, size.1), band] {
                        let draw = |off| {
                            B0584_OFF.set(off);
                            let bytes = paint_damage(frame, scale, size, damage);
                            B0584_OFF.set(0);
                            bytes
                        };
                        let case = format!("s{scale} {w}x{h}+{phase} {damage:?}");
                        assert!(draw(0) == draw(32), "{case}: not the blended pixels");
                    }
                }
            }
        }
    }
    /// B0610: the clear and the first-paint copy skip the px a later opaque fill stores, with the
    /// pixels painted without the skip (`B0610_OFF` 1) over garbage, so a missed clear or copy
    /// shows: a stretched shadow, a translucent fill over it, the opaque body (radii 0 to a pill, a
    /// 1.5 px border, a clip cutting it), an arc and a translucent veil on top (B0584's row copy
    /// sees the arc's rows); 4 scales × 4 offsets × full, corner, band, strip, a tall piece across
    /// the arc and the body's clip and 24 small damages × Rgba and Bgra, a layer flatten, a shifted
    /// scroll plane.
    #[test]
    fn a_write_under_a_later_opaque_fill_is_skipped_with_the_pixels_from_before() {
        let item = |primitive, clip| Item {
            id: String::new(),
            primitive,
            clip,
            raster: None,
            image: None,
        };
        let frame = Some(([90, 90, 110, 255], 1.5));
        let cut = Some(Rect::new(30.5, 4., 70.2, 70.));
        // The last: the body and the arc in a shifted scroll plane.
        let cases = [
            (0., None, None, false),
            (4., None, None, false),
            (12., frame, None, false),
            (24., None, cut, false),
            (9999., None, None, false),
            (12., frame, cut, false),
            (12., None, None, true),
        ];
        let mut pieces = vec![
            Rect::new(0., 0., 40., 30.),
            Rect::new(0., 40., 150., 20.),
            Rect::new(120., 0., 30., 100.),
            Rect::new(28., 30., 16., 20.),
        ];
        pieces.extend((0..24).map(|i| {
            let (x, y) = (((i * 17 + 3) % 140) as f32, ((i * 11 + 1) % 90) as f32);
            Rect::new(x, y, 1. + (i % 23) as f32, 1. + (i % 19) as f32)
        }));
        let under = Primitive::rounded(Rect::new(1.3, 2.4, 146.1, 95.2), 6., [10, 200, 90, 120]);
        let arc = Primitive::Arc {
            rect: Rect::new(40.2, 25.6, 50., 40.),
            start_angle: 30.,
            sweep_angle: 270.,
            stroke_width: 3.,
            color: [250, 220, 30, 200],
            round_caps: true,
        };
        let veil = Primitive::rounded(Rect::new(20.3, 15.2, 100.5, 70.4), 4., [200, 200, 255, 60]);
        let (mut skipped, mut flat_skipped) = (0, 0);
        for scale in [1_f32, 1.25, 1.5, 2.] {
            let mut cache = TreeCache::default();
            cache
                .prepare(&island_shadow(130., 90., false), scale)
                .unwrap();
            let shadow = cache.frame.as_ref().unwrap().items[0].clone();
            assert!(shadow.raster.as_ref().unwrap().stretch.is_some());
            let (w, h) = ((150. * scale) as u32, (100. * scale) as u32);
            let back: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
            let damages: Vec<_> = std::iter::once(Damage::full(w, h))
                .chain(pieces.iter().map(|p| p.pixels(scale, w, h)))
                .collect();
            let draw = |items: &[Item], at, format, shifts: &[Shift], d, off| {
                let mut bytes = back.clone();
                let target = ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale,
                    format,
                };
                B0610_OFF.set(off);
                paint_items(items, at, target, d, &mut RepairScratch::default(), shifts).unwrap();
                B0610_OFF.set(0);
                bytes
            };
            let plane = [(2..4, Rect::new(5., 8., 140., 80.), (0.25, -7.5))];
            for (radius, border, clip, shifted) in cases {
                let shifts: &[Shift] = if shifted { &plane } else { &[] };
                let rect = Rect::new(9.6, 10.3, 120.4, 80.7);
                let (fill, radial) = ([40, 70, 100, 255], None);
                let body = Primitive::Rounded {
                    rect,
                    radius,
                    fill,
                    border,
                    radial,
                };
                let items = [
                    shadow.clone(),
                    item(under.clone(), None),
                    item(body, clip),
                    item(arc.clone(), None),
                    item(veil.clone(), None),
                ];
                for at in [(0., 0.), (0.5, -0.25), (-2.25, 1.125), (0.3333, -0.6667)] {
                    for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
                        let case = format!("s{scale} r{radius} {border:?} {clip:?} {at:?}");
                        let case = format!("{case} shifted {shifted} {format:?}");
                        for &d in &damages {
                            let old = draw(&items, at, format, shifts, d, 1);
                            let before = DEAD_PX.get();
                            let new = draw(&items, at, format, shifts, d, 0);
                            skipped += DEAD_PX.get() - before;
                            assert!(old == new, "{case} {d:?}: not the pixels from before");
                        }
                        let flat = |off| {
                            let scratch = &mut RepairScratch::default();
                            B0610_OFF.set(off);
                            let layer = flatten_layer(&items, at, (w, h), scale, format, scratch);
                            B0610_OFF.set(0);
                            layer.unwrap()
                        };
                        let (old, before) = (flat(1), DEAD_PX.get());
                        let new = flat(0);
                        flat_skipped += DEAD_PX.get() - before;
                        assert!(
                            old.data() == new.data(),
                            "{case}: not the layer from before"
                        );
                    }
                }
            }
        }
        assert!(
            skipped > 0 && flat_skipped > 0,
            "skipped {skipped}, in layers {flat_skipped}"
        );
    }
    #[test]
    fn a_stretched_raster_damages_its_drawn_extent() {
        let (scale, (width, height)) = (1.5, (330, 6));
        let mut cache = TreeCache::default();
        let mut tracker = crate::damage::FrameDamage::default();
        for w in [100., 140., 120.] {
            cache
                .prepare(&bar_scene(w, Some((100., 4.))), scale)
                .unwrap();
            let frame = cache.frame.as_ref().unwrap();
            let regions = tracker.update(frame, (0., 0.), 1., width, height).unwrap();
            let drawn = Rect::new(0., 0., w, 4.).pixels(scale, width, height);
            assert!(
                regions.iter().any(|d| intersection(*d, drawn) == drawn),
                "w {w}: {regions:?} misses {drawn:?}"
            );
        }
        assert_eq!(cache.builds, 1);
    }
    #[test]
    fn image_opacity_scales_the_drawn_alpha_and_reuses_the_raster() {
        let mut cache = TreeCache::default();
        let full = render_image(&mut cache, &image_scene_at(1.));
        let at = (5 * 24 + 5) * 4;
        // Opacity 1 is the raster's own pixels, untouched.
        assert_eq!(full[at..at + 4], [20, 40, 80, 255]);
        let raster = cache.frame.as_ref().unwrap().items[0]
            .raster
            .clone()
            .unwrap();
        let half = render_image(&mut cache, &image_scene_at(0.5));
        // Premultiplied: every channel scales with alpha (within 1/255 of the exact half).
        for (got, want) in half[at..at + 4].iter().zip([10., 20., 40., 127.5]) {
            assert!((f32::from(*got) - want).abs() <= 1., "{got} vs {want}");
        }
        assert_eq!(half[0..4], [0, 0, 0, 0]);
        // Same raster, one cache entry, for both opacities.
        assert!(Arc::ptr_eq(
            &raster,
            cache.frame.as_ref().unwrap().items[0]
                .raster
                .as_ref()
                .unwrap()
        ));
        assert_eq!(cache.entries.len(), 1);
        // The frame and damage identity still see the change.
        let mut a = KEYS.build_hasher();
        let mut b = KEYS.build_hasher();
        hash_primitive(&image_scene_at(1.).primitives[0], false, &mut a);
        hash_primitive(&image_scene_at(0.5).primitives[0], false, &mut b);
        assert_ne!(a.finish(), b.finish());
        let key = |opacity| {
            let mut h = KEYS.build_hasher();
            hash_primitive(&image_scene_at(opacity).primitives[0], true, &mut h);
            h.finish()
        };
        assert_eq!(key(1.), key(0.5));
    }
    #[test]
    fn tinted_image_opacity_keeps_the_raster_and_matches_folding_it_into_the_tint() {
        let tinted = |opacity, alpha| {
            let mut scene = image_scene_at(opacity);
            if let Primitive::Image { tint, .. } = &mut scene.primitives[0] {
                *tint = Some([10, 20, 30, alpha]);
            }
            scene
        };
        let key = |opacity| {
            let mut h = KEYS.build_hasher();
            hash_primitive(&tinted(opacity, 200).primitives[0], true, &mut h);
            h.finish()
        };
        assert_eq!(key(1.), key(0.5));
        assert_eq!(key(1.), key(0.2));
        let mut cache = TreeCache::default();
        let drawn = render_image(&mut cache, &tinted(0.5, 200));
        assert_eq!(
            cache.frame.as_ref().unwrap().items[0].primitive.opacity(),
            0.5
        );
        let folded = render_image(&mut TreeCache::default(), &tinted(1., 100));
        for (a, b) in drawn.iter().zip(&folded) {
            assert!(a.abs_diff(*b) <= 1, "{a} vs {b}");
        }
    }
    #[test]
    fn scrolling_retention_tracks_only_the_accepted_visible_window_and_reverses_pixels() {
        for scale in [1., 1.5] {
            for total in [80, 800] {
                let mut cache = TreeCache::default();
                let mut windows: Vec<_> = (0..total).step_by(3).collect();
                let mut reverse: Vec<_> = windows.iter().rev().skip(1).copied().collect();
                windows.append(&mut reverse);
                for first in windows {
                    let scene = scrolling_wallpaper_window(total, first);
                    let previous = cache.frame.clone();
                    cache.prepare(&scene, scale).unwrap();
                    let frame = cache.frame.as_ref().unwrap();
                    let raster_count = frame
                        .items
                        .iter()
                        .filter(|item| item.raster.is_some())
                        .count();
                    assert_eq!(raster_count, scene.primitives.len());
                    assert_eq!(cache.entries.len(), raster_count);
                    assert_eq!(cache.nodes.len(), scene.layers.len());
                    assert!(cache.entries.keys().all(|(id, bits)| {
                        *bits == scale.to_bits()
                            && scene
                                .layers
                                .iter()
                                .any(|layer| id.starts_with(layer.id.as_str()))
                    }));
                    if let Some(previous) = previous {
                        let current_frame_charge = frame._accounting.as_ref().unwrap().bytes();
                        let previous_frame_charge = previous._accounting.as_ref().unwrap().bytes();
                        let current_node_charge: usize = cache
                            .nodes
                            .values()
                            .map(|(layer, _)| layer._charge.bytes())
                            .sum();
                        let previous_node_charge: usize = previous
                            .layers
                            .iter()
                            .map(|pose| pose.layer._charge.bytes())
                            .sum();
                        assert_eq!(
                            cache.raster_budget.as_ref().unwrap().used(),
                            cache_frame_raster_charge(&cache, &previous),
                            "external prior frame charges remain accounted until released"
                        );
                        assert_eq!(
                            cache.frame_budget.as_ref().unwrap().used(),
                            current_frame_charge + previous_frame_charge
                        );
                        assert_eq!(
                            cache.node_budget.as_ref().unwrap().used(),
                            current_node_charge + previous_node_charge
                        );
                        drop(previous);
                        let current = cache.frame.as_ref().unwrap();
                        assert_eq!(
                            cache.raster_budget.as_ref().unwrap().used(),
                            cache_frame_raster_charge(&cache, current),
                            "only current entries and image variants remain charged"
                        );
                        assert_eq!(
                            cache.frame_budget.as_ref().unwrap().used(),
                            current_frame_charge,
                            "retiring the prior frame releases its frame metadata charge"
                        );
                        assert_eq!(
                            cache.node_budget.as_ref().unwrap().used(),
                            current_node_charge,
                            "retiring the prior frame releases its retained node charges"
                        );
                    }

                    let expected_scene = scrolling_wallpaper_window(total, first);
                    let mut expected = TreeCache::default();
                    expected.prepare(&expected_scene, scale).unwrap();
                    assert_eq!(
                        frame_pixels(frame, &scene, scale),
                        frame_pixels(expected.frame.as_ref().unwrap(), &expected_scene, scale),
                        "window first={first}, total={total}, scale={scale}"
                    );
                }
                let previous = cache.frame.as_ref().unwrap().clone();
                let previous_raster_charge = frame_raster_charge(&previous);
                let previous_frame_charge = previous._accounting.as_ref().unwrap().bytes();
                let previous_node_charge: usize = previous
                    .layers
                    .iter()
                    .map(|pose| pose.layer._charge.bytes())
                    .sum();
                let empty = scrolling_wallpaper_window(total, total);
                cache.prepare(&empty, scale).unwrap();
                let current = cache.frame.as_ref().unwrap();
                assert!(cache.entries.is_empty());
                assert!(cache.nodes.is_empty());
                assert_eq!(
                    cache.raster_budget.as_ref().unwrap().used(),
                    previous_raster_charge,
                    "the external frame keeps its raster charges after lookup retirement"
                );
                assert_eq!(
                    cache.frame_budget.as_ref().unwrap().used(),
                    previous_frame_charge + current._accounting.as_ref().unwrap().bytes()
                );
                assert_eq!(
                    cache.node_budget.as_ref().unwrap().used(),
                    previous_node_charge
                );
                drop(previous);
                assert_eq!(cache.raster_budget.as_ref().unwrap().used(), 0);
                assert_eq!(cache.frame_budget.as_ref().unwrap().used(), 0);
                assert_eq!(cache.node_budget.as_ref().unwrap().used(), 0);
            }
        }
    }

    #[test]
    fn clipped_wallpaper_rows_keep_descriptions_but_rasterize_only_visible_image_and_text() {
        for scale in [1., 1.5] {
            for count in [80, 800] {
                let mut scene = clipped_wallpaper_scene(count, 100.);
                const { assert!(80 * 512 * 512 * 4 > STEADY_RASTER_LIMIT) };
                let mut cache = TreeCache::default();
                cache.prepare(&scene, scale).unwrap();
                let hidden = cache.frame.as_ref().unwrap().clone();
                assert_eq!(hidden.items.len(), count + 1);
                assert_eq!(hidden.layers.len(), 1);
                assert!(hidden.items.iter().all(|item| item.raster.is_none()));
                assert_eq!(frame_raster_bytes(&hidden), 0);

                // A supplied prepared frame from the old pose must not hide the
                // raster when this row enters the clip.
                scene.prepared.insert(scale.to_bits(), hidden.clone());
                set_primitive_x(&mut scene.primitives[0], 2.);
                set_primitive_x(&mut scene.primitives[count], 2.);
                cache.prepare(&scene, scale).unwrap();
                let visible = cache.frame.as_ref().unwrap().clone();
                assert_eq!(visible.items.len(), count + 1);
                assert_eq!(visible.layers.len(), 1);
                assert!(visible.items[0].raster.is_some());
                assert!(
                    visible.items[1..count]
                        .iter()
                        .all(|item| item.raster.is_none()),
                    "only the overscan row now inside the clip needs pixels"
                );
                assert!(visible.items[count].raster.is_some());
                assert!(frame_raster_bytes(&visible) < 64 * bead_core::cache::MIB);

                let expected_scene = clipped_wallpaper_scene(1, 2.);
                let mut expected_cache = TreeCache::default();
                expected_cache.prepare(&expected_scene, scale).unwrap();
                assert_eq!(
                    frame_pixels(&visible, &scene, scale),
                    frame_pixels(
                        expected_cache.frame.as_ref().unwrap(),
                        &expected_scene,
                        scale
                    ),
                    "visible row pixels at scale {scale}"
                );

                // A stale prepared visible pose must not keep its raster attached
                // after the row returns outside the persistent scroll clip.
                scene.prepared.insert(scale.to_bits(), visible.clone());
                set_primitive_x(&mut scene.primitives[0], 100.);
                set_primitive_x(&mut scene.primitives[count], 100.);
                cache.prepare(&scene, scale).unwrap();
                let hidden_again = cache.frame.as_ref().unwrap();
                assert_eq!(hidden_again.items.len(), count + 1);
                assert_eq!(hidden_again.layers.len(), 1);
                assert!(hidden_again.items.iter().all(|item| item.raster.is_none()));
                assert_eq!(frame_raster_bytes(hidden_again), 0);
                assert_eq!(
                    frame_pixels(hidden_again, &scene, scale),
                    vec![
                        0;
                        (scene.bounds.w * scale).ceil() as usize
                            * (scene.bounds.h * scale).ceil() as usize
                            * 4
                    ],
                    "hidden rows paint no pixels at scale {scale}"
                );
            }
        }
    }

    #[test]
    fn reveal_window_does_not_discard_a_raster_inside_its_persistent_clip() {
        for scale in [1., 1.5] {
            let mut scene = scene();
            scene.width = 160.;
            scene.bounds = Rect::new(0., 0., 160., 160.);
            scene.primitives.truncate(1);
            scene.layers[0].own = 0..1;
            scene.layers[0].subtree_end = 1;
            scene.layers[0].bounds = scene.bounds;
            scene.clips.insert(0, scene.bounds);
            if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
                *rect = Rect::new(40., 100., 8., 8.);
            }
            scene.motion = Some(crate::Motion {
                id: "reveal".into(),
                open: true,
                duration: 0.3,
                return_duration: None,
                spring: false,
                curve: None,
                return_curve: None,
                auto_open: false,
                edge: bead_core::Edge::Top,
                slide_distance: None,
                scale_from: None,
                fade: false,
                reveal: true,
                progress: 1.,
                parts: Vec::new(),
                art: None,
                body: None,
                origin: None,
            });
            let mut cache = TreeCache::default();
            cache.prepare(&scene, scale).unwrap();
            let side = (160. * scale).ceil() as usize;
            assert!(
                frame_pixels(cache.frame.as_ref().unwrap(), &scene, scale)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[3] != 0)
            );
            let canonical_open = cache.frame.as_ref().unwrap().clone();
            assert!(canonical_open.items[0].raster.is_some());
            scene.prepared.insert(scale.to_bits(), canonical_open);

            scene.reveal(0.);
            cache.prepare(&scene, scale).unwrap();
            let closed = cache.frame.as_ref().unwrap().clone();
            assert!(closed.items[0].raster.is_some());
            assert_eq!(
                frame_pixels(&closed, &scene, scale),
                vec![0; side * side * 4]
            );
            scene.reveal(1.);
            cache.prepare(&scene, scale).unwrap();
            let opened = cache.frame.as_ref().unwrap().clone();
            assert!(opened.items[0].raster.is_some());
            assert_eq!(cache.builds, 1, "opening reused the retained image raster");
            assert!(
                frame_pixels(&opened, &scene, scale)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[3] != 0)
            );
        }
    }

    #[test]
    fn filtered_frame_reuses_kept_rasters_and_unchanged_layers() {
        let mut source = scene();
        source.primitives = vec![
            Primitive::Rounded {
                rect: Rect::new(2., 2., 8., 8.),
                radius: 1.,
                fill: [20, 40, 80, 255],
                border: None,
                radial: None,
            },
            Primitive::Text {
                rect: Rect::new(2., 12., 18., 8.),
                text: "retained café".into(),
                family: "IBM Plex Sans".into(),
                size: 12.,
                color: [240, 230, 210, 255],
                weight: 400,
                align: None,
                shadow: None,
                features: Vec::new(),
            },
            Primitive::Text {
                rect: Rect::new(2., 2., 18., 8.),
                text: "other retained text".into(),
                family: "IBM Plex Sans".into(),
                size: 12.,
                color: [210, 220, 240, 255],
                weight: 400,
                align: None,
                shadow: None,
                features: Vec::new(),
            },
        ];
        source.font_files = vec![
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        source.layers = vec![
            crate::SceneLayer {
                id: "root".into(),
                parent: None,
                own: 0..2,
                subtree_end: 3,
                bounds: source.bounds,
                scroll: None,
            },
            crate::SceneLayer {
                id: "kept".into(),
                parent: Some("root".into()),
                own: 2..3,
                subtree_end: 3,
                bounds: Rect::new(2., 2., 18., 8.),
                scroll: None,
            },
        ];
        let mut fresh_scene = source.clone();
        fresh_scene.primitives.remove(0);
        fresh_scene.layers[0].own = 0..1;
        fresh_scene.layers[0].subtree_end = 2;
        fresh_scene.layers[1].own = 1..2;
        fresh_scene.layers[1].subtree_end = 2;
        for scale in [1., 1.5] {
            let mut cache = TreeCache::default();
            cache.prepare(&source, scale).unwrap();
            let original = cache.frame.as_ref().unwrap().clone();
            let filtered = original.filtered(&[false, true, true]).unwrap();
            let mut fresh_cache = TreeCache::default();
            fresh_cache.prepare(&fresh_scene, scale).unwrap();
            let fresh = fresh_cache.frame.as_ref().unwrap();

            assert_eq!(original.items.len(), 3, "source frame remains unchanged");
            assert_eq!(filtered.items.len(), 2);
            assert!(Arc::ptr_eq(
                filtered.items[0].raster.as_ref().unwrap(),
                original.items[1].raster.as_ref().unwrap(),
            ));
            assert_eq!(
                filtered.items[0].raster.as_ref().unwrap().pixels.data(),
                fresh.items[0].raster.as_ref().unwrap().pixels.data(),
                "filtered text raster matches a fresh bake at scale {scale}"
            );
            assert!(Arc::ptr_eq(
                filtered.items[1].raster.as_ref().unwrap(),
                original.items[2].raster.as_ref().unwrap(),
            ));
            assert_eq!(
                filtered.items[1].raster.as_ref().unwrap().pixels.data(),
                fresh.items[1].raster.as_ref().unwrap().pixels.data(),
                "second filtered text raster matches a fresh bake at scale {scale}"
            );
            assert!(!Arc::ptr_eq(
                &filtered.layers[0].layer,
                &original.layers[0].layer,
            ));
            assert_eq!(filtered.layers[0].layer.own.len(), 1);
            assert!(Arc::ptr_eq(
                &filtered.layers[1].layer,
                &original.layers[1].layer,
            ));
            assert_eq!(filtered.layers[1].layer.own, original.layers[1].layer.own);

            let width = (source.bounds.w * scale).ceil() as u32;
            let height = (source.bounds.h * scale).ceil() as u32;
            let mut filtered_pixels = vec![0; (width * height * 4) as usize];
            let mut fresh_pixels = filtered_pixels.clone();
            let damage = Damage::full(width, height);
            paint(
                &filtered,
                (0., 0.),
                ShmTarget {
                    bytes: &mut filtered_pixels,
                    width,
                    height,
                    scale,
                    format: PixelFormat::Rgba,
                },
                damage,
            )
            .unwrap();
            paint(
                fresh,
                (0., 0.),
                ShmTarget {
                    bytes: &mut fresh_pixels,
                    width,
                    height,
                    scale,
                    format: PixelFormat::Rgba,
                },
                damage,
            )
            .unwrap();
            assert_eq!(
                filtered_pixels, fresh_pixels,
                "masked scene pixels at {scale}"
            );
        }
    }
    #[test]
    fn frozen_cpu_content_survives_hidden_pose_and_reopens_without_repainting() {
        let mut scene = scene();
        let mut frozen = TreeCpuRenderer::snapshot(&scene, 1.).unwrap();
        scene.offset = (3., 4.);
        for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
            for opacity in [0., 0.2, 1.] {
                scene.opacity = opacity;
                let mut reference =
                    TreeCpuRenderer::with_opaque_composition(OpaqueComposition::Cached);
                reference.prepare(&scene, 1.).unwrap();
                let mut expected = vec![255; 40 * 40 * 4];
                let mut actual = expected.clone();
                for (renderer, bytes) in
                    [(&mut reference, &mut expected), (&mut frozen, &mut actual)]
                {
                    renderer
                        .render(
                            &scene,
                            ShmTarget {
                                bytes,
                                width: 40,
                                height: 40,
                                scale: 1.,
                                format,
                            },
                            Damage::full(40, 40),
                        )
                        .unwrap();
                }
                assert_eq!(actual, expected);
            }
        }
        assert_eq!(
            frozen.opacity_builds, 1,
            "hidden and reopened poses reuse the frozen pixels"
        );
        assert!(frozen.cache.frame.is_none());
        assert!(frozen.prepared_frame().is_none());
        assert!(frozen.snapshot_fingerprint.is_some());
    }

    #[test]
    fn a_frozen_slide_damages_only_where_the_group_was_and_is() {
        // A reopened panel paints from its frozen snapshot: each slide frame repairs only the old
        // and new group, and the repaired buffer equals a full repaint.
        const W: u32 = 48;
        const H: u32 = 96;
        fn target(bytes: &mut [u8]) -> ShmTarget<'_> {
            ShmTarget {
                bytes,
                width: W,
                height: H,
                scale: 1.5,
                format: PixelFormat::Bgra,
            }
        }
        let (w, h, scale) = (W, H, 1.5);
        let mut scene = scene();
        let mut frozen = TreeCpuRenderer::snapshot(&scene, scale).unwrap();
        let mut tracker = crate::damage::FrameDamage::default();
        let mut actual = vec![7; w as usize * h as usize * 4];
        for (frame, (y, opacity)) in [(-20., 0.), (-12.3, 0.4), (-5.6, 0.8), (-1.2, 1.), (0., 1.)]
            .into_iter()
            .enumerate()
        {
            scene.offset = (1.7, y);
            scene.opacity = opacity;
            frozen.prepare(&scene, scale).unwrap();
            assert!(frozen.prepared_frame().is_none());
            let regions = tracker.update_group(scene.bounds, scene.offset, scale, w, h);
            let area: u32 = regions.iter().map(|d| d.w * d.h).sum();
            if frame == 0 {
                assert_eq!(regions, vec![Damage::full(w, h)]);
            } else {
                assert!(area < w * h / 2, "frame {frame}: {regions:?}");
            }
            for damage in regions {
                frozen.render(&scene, target(&mut actual), damage).unwrap();
            }
            let mut expected = vec![0; actual.len()];
            frozen
                .render(&scene, target(&mut expected), Damage::full(w, h))
                .unwrap();
            assert_eq!(actual, expected, "frame {frame}");
        }
        // Back on prepared frames, the first update repaints in full.
        let mut direct = TreeCpuRenderer::default();
        direct.prepare(&scene, scale).unwrap();
        let frame = direct.prepared_frame().unwrap();
        assert_eq!(
            tracker.update(&frame, scene.offset, 1., w, h).unwrap(),
            vec![Damage::full(w, h)]
        );
    }

    #[test]
    fn closed_snapshot_drops_full_rasters_and_keeps_the_first_frame_pixels() {
        let mut scene = scene();
        let mut source_cache = TreeCache::default();
        source_cache.prepare(&scene, 1.).unwrap();
        let source_frame = source_cache.frame.as_ref().unwrap().clone();
        let weak_pixels = Arc::downgrade(&source_frame.items[0].raster.as_ref().unwrap().pixels);
        let expected = frame_pixels(&source_frame, &scene, 1.);
        scene.prepared.insert(1_f32.to_bits(), source_frame);

        let mut snapshot = TreeCpuRenderer::snapshot(&scene, 1.).unwrap();
        assert!(snapshot.snapshot_fingerprint.is_some());
        assert!(snapshot.cache.frame.is_none());
        assert!(snapshot.cache.entries.is_empty());
        assert!(snapshot.cache.nodes.is_empty());
        assert!(snapshot.prepared_frame().is_none());

        // The caller adopts the snapshot and drops its prepared-scene owner.
        scene.prepared.clear();
        drop(source_cache);
        assert!(
            weak_pixels.upgrade().is_none(),
            "no full image raster owner remains"
        );

        let mut actual = vec![0; 24 * 20 * 4];
        snapshot.prepare(&scene, 1.).unwrap();
        snapshot
            .render(
                &scene,
                ShmTarget {
                    bytes: &mut actual,
                    width: 24,
                    height: 20,
                    scale: 1.,
                    format: PixelFormat::Rgba,
                },
                Damage::full(24, 20),
            )
            .unwrap();
        assert_eq!(
            actual, expected,
            "flattened pixels preserve the accepted UI"
        );
    }

    #[test]
    fn closed_snapshot_fingerprint_ignores_pose_but_rebuilds_changed_content_and_scale() {
        let mut scene = scene();
        let mut snapshot = TreeCpuRenderer::snapshot(&scene, 1.).unwrap();
        let initial_builds = snapshot.opacity_builds;

        scene.opacity = 0.4;
        scene.offset = (2.25, -1.5);
        snapshot.prepare(&scene, 1.).unwrap();
        assert_eq!(snapshot.opacity_builds, initial_builds);
        assert!(
            snapshot.cache.frame.is_none(),
            "pose alone keeps the sparse snapshot"
        );
        assert_snapshot_pixels_match_reference(&mut snapshot, &scene, 1.);

        let mut changed_asset = scene.clone();
        let mut image =
            Pixmap::decode_png(&changed_asset.asset_data[std::path::Path::new("proof.png")])
                .unwrap();
        image.pixels_mut()[0] =
            tiny_skia::PremultipliedColorU8::from_rgba(200, 10, 20, 255).unwrap();
        changed_asset
            .asset_data
            .insert("proof.png".into(), Arc::from(image.encode_png().unwrap()));
        changed_asset.resource_revision += 1;
        snapshot.prepare(&changed_asset, 1.).unwrap();
        assert!(snapshot.snapshot_fingerprint.is_some());
        assert!(snapshot.cache.frame.is_none());
        assert_eq!(snapshot.opacity_builds, initial_builds + 1);
        let changed_key = snapshot.flattened.as_ref().unwrap().0;
        assert_snapshot_pixels_match_reference(&mut snapshot, &changed_asset, 1.);

        let mut changed_clip = changed_asset.clone();
        changed_clip.clips.insert(0, Rect::new(4., 4., 3., 3.));
        snapshot.prepare(&changed_clip, 1.).unwrap();
        assert!(snapshot.snapshot_fingerprint.is_some());
        assert!(snapshot.cache.frame.is_none());
        assert_eq!(snapshot.opacity_builds, initial_builds + 2);
        let clip_key = snapshot.flattened.as_ref().unwrap().0;
        assert_ne!(changed_key, clip_key, "clip edits rebuild snapshot pixels");
        assert_snapshot_pixels_match_reference(&mut snapshot, &changed_clip, 1.);

        snapshot.prepare(&changed_clip, 1.5).unwrap();
        assert_eq!(snapshot.flattened.as_ref().unwrap().1, 1.5);
        assert_eq!(snapshot.opacity_builds, initial_builds + 3);
        assert!(
            snapshot.cache.frame.is_none(),
            "the new scale is snapshotted then trimmed"
        );
        let scaled_key = snapshot.flattened.as_ref().unwrap().0;
        assert_snapshot_pixels_match_reference(&mut snapshot, &changed_clip, 1.5);

        // B0545: a missing asset draws nothing now, so an empty clip polygon is the failure.
        let mut broken = changed_clip.clone();
        if let Primitive::Image { clip_polygon, .. } = &mut broken.primitives[0] {
            *clip_polygon = Some(Vec::new());
        }
        assert!(snapshot.prepare(&broken, 1.5).is_err());
        assert!(snapshot.snapshot_fingerprint.is_some());
        assert!(snapshot.cache.frame.is_none());
        assert_eq!(snapshot.opacity_builds, initial_builds + 3);
        assert_eq!(snapshot.flattened.as_ref().unwrap().1, 1.5);
        assert_eq!(snapshot.flattened.as_ref().unwrap().0, scaled_key);
        assert_snapshot_pixels_match_reference(&mut snapshot, &changed_clip, 1.5);
    }

    #[test]
    fn snapshot_fingerprint_uses_the_last_duplicate_reveal_part_and_detects_content_edits() {
        let mut pose = scene();
        let first = Primitive::Rounded {
            rect: Rect::new(1., 1., 2., 2.),
            radius: 0.,
            fill: [1, 2, 3, 255],
            border: None,
            radial: None,
        };
        let last = Primitive::Rounded {
            rect: Rect::new(1., 1., 3., 2.),
            radius: 0.,
            fill: [4, 5, 6, 255],
            border: None,
            radial: None,
        };
        pose.motion = Some(crate::Motion {
            id: "fingerprint-reveal".into(),
            open: false,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Bottom,
            slide_distance: None,
            scale_from: None,
            fade: true,
            reveal: true,
            progress: 0.5,
            parts: vec![(1, first), (1, last.clone())],
            art: None,
            body: None,
            origin: None,
        });
        let fingerprint = SnapshotFingerprint::new(&pose, 1.).unwrap();

        let mut expected = scene();
        expected.primitives[1] = last;
        assert!(fingerprint.matches_content(&expected, 1.).unwrap());

        if let Primitive::Rounded { fill, .. } = &mut expected.primitives[1] {
            *fill = [10, 11, 12, 255];
        }
        assert!(!fingerprint.matches_content(&expected, 1.).unwrap());
    }

    #[test]
    fn closed_snapshot_keeps_reveal_frames_on_the_existing_path() {
        let mut scene = scene();
        scene.motion = Some(crate::Motion {
            id: "test-reveal".into(),
            open: false,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Bottom,
            slide_distance: Some(20.),
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 0.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        let snapshot = TreeCpuRenderer::snapshot(&scene, 1.).unwrap();
        assert!(snapshot.snapshot_fingerprint.is_none());
        assert!(snapshot.cache.frame.is_some());
        assert!(!snapshot.cache.entries.is_empty());
    }
    #[test]
    fn rle_snapshot_matches_dense_opacity_blits_and_saves_uniform_margins() {
        let mut scene = scene();
        scene.width = 100.;
        scene.bounds = Rect::new(0., 0., 100., 80.);
        scene.layers.clear();
        scene.primitives.insert(
            0,
            Primitive::Rounded {
                rect: Rect::new(1., 1., 98., 78.),
                radius: 0.,
                fill: [20, 25, 35, 160],
                border: None,
                radial: None,
            },
        );
        scene.offset = (0., 0.);
        let mut sparse = TreeCpuRenderer::snapshot(&scene, 1.).unwrap();
        let mut dense = TreeCpuRenderer::with_opaque_composition(OpaqueComposition::Cached);
        dense.prepare(&scene, 1.).unwrap();
        dense.cache_content(&scene).unwrap();
        let Some((_, _, FlattenedPixels::Sparse(pixels))) = sparse.flattened.as_ref() else {
            panic!("snapshot should RLE-compress its repeated pixels");
        };
        let stored = pixels.bytes();
        assert!(
            stored * 2 < (pixels.width * pixels.height * 4) as usize,
            "stored={stored}, full={}x{}",
            pixels.width,
            pixels.height
        );
        for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
            for opacity in [0., 0.2, 1.] {
                scene.opacity = opacity;
                for offset in [(0., 0.), (-3.25, 4.5), (3.25, -4.5), (-3.25, -4.5)] {
                    scene.offset = offset;
                    for damage in [
                        Damage {
                            x: 0,
                            y: 0,
                            w: 12,
                            h: 20,
                        },
                        Damage {
                            x: 7,
                            y: 9,
                            w: 23,
                            h: 17,
                        },
                        Damage {
                            x: 28,
                            y: 0,
                            w: 12,
                            h: 40,
                        },
                    ] {
                        let mut expected = vec![0x5a; 40 * 40 * 4];
                        let mut actual = expected.clone();
                        for (renderer, bytes) in
                            [(&mut dense, &mut expected), (&mut sparse, &mut actual)]
                        {
                            renderer
                                .render(
                                    &scene,
                                    ShmTarget {
                                        bytes,
                                        width: 40,
                                        height: 40,
                                        scale: 1.,
                                        format,
                                    },
                                    damage,
                                )
                                .unwrap();
                        }
                        assert_eq!(
                            actual, expected,
                            "format={format:?} opacity={opacity} offset={offset:?} damage={damage:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn large_high_entropy_cpu_snapshot_skips_unbounded_compression_work() {
        let _serial = LARGE_RASTER_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        let mut source = Pixmap::new(2, 2).unwrap();
        source.data_mut().copy_from_slice(&[
            0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 255,
        ]);
        let encoded: Arc<[u8]> = Arc::from(source.encode_png().unwrap());
        let mut large = scene();
        large.width = 2880.;
        large.bounds = Rect::new(0., 0., 2880., 1800.);
        large.layers.clear();
        large.asset_data = BTreeMap::from([(PathBuf::from("wallpaper.png"), encoded)]);
        large.primitives = vec![Primitive::Image {
            opacity: 1.,
            rect: large.bounds,
            path: PathBuf::from("wallpaper.png"),
            fit: crate::ImageFit::Fill,
            blur: 0.,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        }];

        let started = std::time::Instant::now();
        let prepared = TreeCpuRenderer::prepare_snapshot(&large, 1.5)
            .expect("large snapshot stays within the bounded dense path");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "large CPU snapshot exceeded its 15-second test bound"
        );
        let renderer = prepared.accept().unwrap();
        let Some((_, _, FlattenedPixels::Dense(pixels))) = renderer.flattened.as_ref() else {
            panic!("large high-entropy snapshot must skip sparse compression");
        };
        assert_eq!((pixels.width(), pixels.height()), (4320, 2700));
        assert!(pixels.data().len() <= 64 * bead_core::cache::MIB);
    }

    #[test]
    fn display_sized_snapshots_compress_with_a_bounded_scan() {
        let mut repeated = Pixmap::new(2500, 2100).unwrap();
        for pixel in repeated.data_mut().as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&[20, 25, 35, 160]);
        }
        assert!(matches!(
            compress_rows(repeated),
            FlattenedPixels::Sparse(_)
        ));

        let above_limit = Pixmap::new(2900, 2900).unwrap();
        assert!(matches!(
            compress_rows(above_limit),
            FlattenedPixels::Dense(_)
        ));
    }

    #[test]
    fn partial_repairs_match_full_pixels_with_opaque_background_corners_clip_and_alpha() {
        let mut scene = scene();
        scene.width = 80.;
        scene.bounds = Rect::new(0., 0., 80., 64.);
        scene.layers.clear();
        scene.asset_data.clear();
        scene.primitives = vec![
            Primitive::Shadow {
                rect: Rect::new(0., 0., 80., 64.),
                radius: 12.,
                blur: 6.,
                spread: 0.,
                dy: 0.,
                alpha: 1.,
            },
            Primitive::Rounded {
                rect: Rect::new(6., 6., 64., 48.),
                radius: 9.,
                fill: [40, 70, 100, 255],
                border: Some(([200, 30, 40, 180], 2.)),
                radial: None,
            },
            Primitive::Rounded {
                rect: Rect::new(30., 20., 20., 16.),
                radius: 4.,
                fill: [80, 20, 140, 100],
                border: None,
                radial: None,
            },
        ];
        for scale in [1_f32, 1.25, 1.5, 2.] {
            for clipped in [false, true] {
                scene.clips = if clipped {
                    BTreeMap::from([(1, Rect::new(14., 10., 48., 32.))])
                } else {
                    BTreeMap::new()
                };
                let mut cache = TreeCache::default();
                cache.prepare(&scene, scale).unwrap();
                let frame = cache.frame.as_ref().unwrap();
                let (width, height) = ((80. * scale).round() as u32, (64. * scale).round() as u32);
                for offset in [(0., 0.), (0.5, -0.25), (-2.25, 1.125), (0.3333, -0.6667)] {
                    for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
                        let mut full = vec![0; width as usize * height as usize * 4];
                        paint(
                            frame,
                            offset,
                            ShmTarget {
                                bytes: &mut full,
                                width,
                                height,
                                scale,
                                format,
                            },
                            Damage::full(width, height),
                        )
                        .unwrap();
                        let mut damages = vec![
                            Rect::new(24., 22., 12., 8.),
                            Rect::new(6., 6., 10., 10.),
                            Rect::new(8., 18., 14., 18.),
                            Rect::new(0., 0., 3., 3.),
                        ];
                        damages.extend((0..96).map(|i| {
                            Rect::new(
                                ((i * 17 + 3) % 77) as f32,
                                ((i * 11 + 1) % 61) as f32,
                                1. + (i % 13) as f32,
                                1. + (i % 9) as f32,
                            )
                        }));
                        for (n, logical) in damages.into_iter().enumerate() {
                            let damage = logical.pixels(scale, width, height);
                            if n == 0 {
                                assert_eq!(
                                    opaque_start(
                                        &frame.items,
                                        offset,
                                        scale,
                                        damage,
                                        width,
                                        height,
                                        &[]
                                    ),
                                    Some(1),
                                    "interior test must exercise coverage skip"
                                );
                            }
                            if n == 3 {
                                assert!(
                                    opaque_start(
                                        &frame.items,
                                        offset,
                                        scale,
                                        damage,
                                        width,
                                        height,
                                        &[]
                                    )
                                    .is_none(),
                                    "canvas corner must retain shadow/clear"
                                );
                            }
                            let before =
                                [17_u8, 29, 41, 233].repeat(width as usize * height as usize);
                            let mut partial = before.clone();
                            paint(
                                frame,
                                offset,
                                ShmTarget {
                                    bytes: &mut partial,
                                    width,
                                    height,
                                    scale,
                                    format,
                                },
                                damage,
                            )
                            .unwrap();
                            for y in 0..height {
                                for x in 0..width {
                                    let i = ((y * width + x) * 4) as usize;
                                    let inside = x >= damage.x
                                        && x < damage.x + damage.w
                                        && y >= damage.y
                                        && y < damage.y + damage.h;
                                    let expected = if inside {
                                        &full[i..i + 4]
                                    } else {
                                        &before[i..i + 4]
                                    };
                                    assert_eq!(
                                        &partial[i..i + 4],
                                        expected,
                                        "partial pixels differ at {scale}/{offset:?}/{format:?}/clip{clipped}/{damage:?}/({x},{y})"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn scrolling_reuses_the_row_packet_and_raster_while_clip_and_pose_change() {
        let mut scene = scene();
        let mut cache = TreeCache::default();
        cache.prepare(&scene, 1.5).unwrap();
        let before = cache.frame.clone().unwrap();
        let builds = cache.builds;
        if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
            rect.y -= 4.;
        }
        scene.layers[0].bounds.y -= 4.;
        scene.clips.insert(0, Rect::new(0., 0., 24., 8.));
        scene.resource_revision += 1;
        cache.prepare(&scene, 1.5).unwrap();
        let after = cache.frame.as_ref().unwrap();
        assert_eq!(cache.builds, builds);
        assert!(Arc::ptr_eq(
            before.items[0].raster.as_ref().unwrap(),
            after.items[0].raster.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(&before.layers[0].layer, &after.layers[0].layer));
        assert_ne!(before.layers[0].bounds, after.layers[0].bounds);
    }
    #[test]
    fn image_raster_cache_reuses_one_previous_extent_exactly() {
        let mut scene = scene();
        let mut cache = TreeCache::default();
        cache.prepare(&scene, 1.5).unwrap();
        let first = cache.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap()
            .pixels
            .data()
            .to_vec();

        if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
            rect.h = 9.;
        }
        cache.prepare(&scene, 1.5).unwrap();
        let second = cache.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap()
            .pixels
            .data()
            .to_vec();
        assert_ne!(first, second, "the altered extent has its own raster");
        assert_eq!(cache.builds, 2);

        if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
            rect.h = 8.;
        }
        cache.prepare(&scene, 1.5).unwrap();
        assert_eq!(
            cache.builds, 2,
            "returning to either exact key reuses its variant"
        );
        assert_eq!(
            cache.frame.as_ref().unwrap().items[0]
                .raster
                .as_ref()
                .unwrap()
                .pixels
                .data(),
            first
        );
        let mut fresh = TreeCache::default();
        fresh.prepare(&scene, 1.5).unwrap();
        assert_eq!(
            fresh.frame.as_ref().unwrap().items[0]
                .raster
                .as_ref()
                .unwrap()
                .pixels
                .data(),
            first,
            "a reused image raster matches fresh rendering"
        );
    }

    #[test]
    fn imported_prepared_frame_reuses_same_image_raster_and_rebuilds_changed_asset() {
        let mut scene = scene();
        let mut source = TreeCache::default();
        source.prepare(&scene, 1.).unwrap();
        let prepared = source.frame.as_ref().unwrap().clone();
        let prepared_pixels = prepared.items[0].raster.as_ref().unwrap().pixels.clone();
        scene.prepared.insert(1_f32.to_bits(), prepared.clone());

        let mut resumed = TreeCache::default();
        resumed.prepare(&scene, 1.).unwrap();
        assert!(Arc::ptr_eq(resumed.frame.as_ref().unwrap(), &prepared));
        scene.prepared.clear();

        let builds = resumed.builds;
        resumed.prepare(&scene, 1.).unwrap();
        let reused_pixels = resumed.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap()
            .pixels
            .clone();
        assert_eq!(
            resumed.builds, builds,
            "an unchanged imported raster is reused"
        );
        assert!(Arc::ptr_eq(&prepared_pixels, &reused_pixels));

        let mut changed =
            Pixmap::decode_png(&scene.asset_data[std::path::Path::new("proof.png")]).unwrap();
        changed.pixels_mut()[0] =
            tiny_skia::PremultipliedColorU8::from_rgba(200, 10, 20, 255).unwrap();
        scene
            .asset_data
            .insert("proof.png".into(), Arc::from(changed.encode_png().unwrap()));
        scene.resource_revision += 1;
        resumed.prepare(&scene, 1.).unwrap();
        let changed_pixels = resumed.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap()
            .pixels
            .clone();
        assert_eq!(
            resumed.builds,
            builds + 1,
            "changed pixels require a rebuild"
        );
        assert!(!Arc::ptr_eq(&prepared_pixels, &changed_pixels));
    }

    #[test]
    fn image_raster_variants_release_on_idle_and_look_retirement() {
        let mut scene = scene();
        let mut cache = TreeCache::default();
        cache.prepare(&scene, 1.5).unwrap();
        let slot = ("row/image/0".to_owned(), 1.5_f32.to_bits());
        let first = Arc::downgrade(&cache.entries[&slot].raster);
        if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
            rect.h = 9.;
        }
        cache.prepare(&scene, 1.5).unwrap();
        assert!(
            first.upgrade().is_some(),
            "the prior extent is retained while active"
        );
        let builds = cache.builds;
        cache.trim_idle();
        assert!(
            first.upgrade().is_none(),
            "idle trim releases the extra variant"
        );
        cache.prepare(&scene, 1.5).unwrap();
        assert_eq!(
            cache.builds, builds,
            "the current extent survives idle trim"
        );

        let since = cache.serial();
        if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
            rect.h = 8.;
        }
        cache.prepare(&scene, 1.5).unwrap();
        let retired = Arc::downgrade(cache.entries[&slot].previous.as_ref().unwrap());
        assert!(retired.upgrade().is_some());
        cache.drop_unused_since(since);
        assert!(
            retired.upgrade().is_none(),
            "look retirement releases extra variants"
        );
    }

    #[test]
    fn image_variant_budget_discards_prior_extent_before_failing() {
        let mut scene = scene();
        let budget = bead_core::cache::Budget::new("test-image-variants", 1024);
        let mut cache = TreeCache {
            raster_budget: Some(budget.clone()),
            ..TreeCache::default()
        };
        if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
            rect.h = 7.;
        }
        cache.prepare(&scene, 1.).unwrap();
        let first = Arc::downgrade(&cache.entries[&("row/image/0".into(), 1_f32.to_bits())].raster);
        if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
            rect.h = 8.;
        }
        cache.prepare(&scene, 1.).unwrap();
        assert!(first.upgrade().is_some());
        if let Primitive::Image { rect, .. } = &mut scene.primitives[0] {
            rect.h = 9.;
        }
        cache.prepare(&scene, 1.).unwrap();
        assert!(
            first.upgrade().is_none(),
            "budget pressure evicts the previous variant first"
        );
        assert!(budget.used() <= 1024);
    }

    #[test]
    fn same_path_asset_update_has_one_pixel_delta_and_dynamic_fill_never_bakes() {
        let mut scene = scene();
        let mut cache = TreeCache::default();
        cache.prepare(&scene, 1.).unwrap();
        let builds = cache.builds;
        if let Primitive::Rounded { rect, .. } = &mut scene.primitives[1] {
            rect.w += 3.;
        }
        cache.prepare(&scene, 1.).unwrap();
        assert_eq!(cache.builds, builds);
        let mut pixels = Pixmap::new(8, 8).unwrap();
        pixels.fill(tiny_skia::Color::from_rgba8(20, 40, 80, 255));
        pixels.pixels_mut()[2 * 8 + 3] =
            tiny_skia::PremultipliedColorU8::from_rgba(100, 0, 0, 255).unwrap();
        scene
            .asset_data
            .insert("proof.png".into(), Arc::from(pixels.encode_png().unwrap()));
        cache.prepare(&scene, 1.).unwrap();
        let changed = cache.frame.as_ref().unwrap().items[0]
            .raster
            .as_ref()
            .unwrap();
        assert_eq!(cache.builds, builds + 1);
        assert_eq!(
            changed.changed,
            Damage {
                x: 3,
                y: 2,
                w: 1,
                h: 1
            }
        );
        let builds = cache.builds;
        let bytes = scene.asset_data[std::path::Path::new("proof.png")].clone();
        scene.asset_data.insert("proof-renamed.png".into(), bytes);
        if let Primitive::Image { path, .. } = &mut scene.primitives[0] {
            *path = "proof-renamed.png".into();
        }
        cache.prepare(&scene, 1.).unwrap();
        assert_eq!(
            cache.builds,
            builds + 1,
            "a changed image path remains a full-signature miss"
        );
    }
    #[test]
    fn generation_retirement_keeps_current_rasters_at_every_scale() {
        let scene = scene();
        let mut cache = TreeCache::default();
        let serial = cache.serial();
        let mut frames = Vec::new();
        for scale in [1., 1.5] {
            cache.prepare(&scene, scale).unwrap();
            frames.push(cache.frame.as_ref().unwrap().clone());
        }
        cache.drop_unused_since(serial);
        let builds = cache.builds;
        for (scale, before) in [1., 1.5].into_iter().zip(frames) {
            cache.prepare(&scene, scale).unwrap();
            let after = cache.frame.as_ref().unwrap();
            assert!(Arc::ptr_eq(
                before.items[0].raster.as_ref().unwrap(),
                after.items[0].raster.as_ref().unwrap()
            ));
            assert_eq!(cache.builds, builds);
        }
    }
    #[test]
    fn idle_trim_keeps_visible_pixels_and_rebuilds_changed_assets() {
        let mut scene = scene();
        let mut renderer = TreeCpuRenderer::default();
        let mut pixels = vec![0; 36 * 30 * 4];
        let draw = |renderer: &mut TreeCpuRenderer, scene: &Scene, pixels: &mut Vec<u8>| {
            renderer.prepare(scene, 1.5).unwrap();
            renderer
                .render(
                    scene,
                    ShmTarget {
                        bytes: pixels,
                        width: 36,
                        height: 30,
                        scale: 1.5,
                        format: PixelFormat::Rgba,
                    },
                    Damage::full(36, 30),
                )
                .unwrap();
        };
        draw(&mut renderer, &scene, &mut pixels);
        let before = pixels.clone();
        renderer.cache.trim_idle();
        draw(&mut renderer, &scene, &mut pixels);
        assert_eq!(pixels, before);
        let mut image = Pixmap::new(8, 8).unwrap();
        image.fill(tiny_skia::Color::from_rgba8(200, 10, 30, 255));
        scene
            .asset_data
            .insert("proof.png".into(), Arc::from(image.encode_png().unwrap()));
        draw(&mut renderer, &scene, &mut pixels);
        assert_ne!(pixels, before);
        let mut fresh = vec![0; pixels.len()];
        draw(&mut TreeCpuRenderer::default(), &scene, &mut fresh);
        assert_eq!(pixels, fresh);
    }
    #[test]
    fn partial_shm_and_group_opacity_match_full_and_previous_composition() {
        let mut scene = scene();
        let mut renderer = TreeCpuRenderer::default();
        let (w, h) = (36, 30);
        let mut partial = vec![0; w as usize * h as usize * 4];
        let mut full = partial.clone();
        let mut tracker = crate::damage::FrameDamage::default();
        for step in 0..6 {
            if let Primitive::Rounded { rect, .. } = &mut scene.primitives[1] {
                rect.w = 6. + step as f32;
            }
            renderer.prepare(&scene, 1.5).unwrap();
            let frame = renderer.prepared_frame().unwrap();
            let regions = tracker
                .update(&frame, scene.offset, scene.opacity, w, h)
                .unwrap();
            let damage = regions.into_iter().fold(Damage::full(0, 0), Damage::union);
            renderer
                .render(
                    &scene,
                    ShmTarget {
                        bytes: &mut partial,
                        width: w,
                        height: h,
                        scale: 1.5,
                        format: PixelFormat::Bgra,
                    },
                    damage,
                )
                .unwrap();
            renderer
                .render(
                    &scene,
                    ShmTarget {
                        bytes: &mut full,
                        width: w,
                        height: h,
                        scale: 1.5,
                        format: PixelFormat::Bgra,
                    },
                    Damage::full(w, h),
                )
                .unwrap();
            assert_eq!(partial, full);
        }
        scene.opacity = 0.5;
        renderer.prepare(&scene, 1.5).unwrap();
        renderer
            .render(
                &scene,
                ShmTarget {
                    bytes: &mut partial,
                    width: w,
                    height: h,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                },
                Damage::full(w, h),
            )
            .unwrap();
        let mut previous = crate::retained::RetainedCpuRenderer::default();
        previous.prepare(&scene, 1.5).unwrap();
        previous
            .render(
                &scene,
                ShmTarget {
                    bytes: &mut full,
                    width: w,
                    height: h,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                },
                Damage::full(w, h),
            )
            .unwrap();
        assert_eq!(partial, full);
    }

    /// B0559: a damage piece away from a polyline (over an opaque fill) paints only the fill: the
    /// polyline is not rasterised for it, and no strip mask is made. The two pieces equal one
    /// compose of their union.
    #[test]
    fn a_damage_piece_away_from_a_polyline_paints_only_its_fill() {
        let item = |primitive| Item {
            id: String::new(),
            primitive,
            clip: None,
            raster: None,
            image: None,
        };
        let fill = Primitive::rounded(Rect::new(-8., -8., 112., 72.), 0., [30, 30, 40, 255]);
        let items = [
            item(fill),
            item(Primitive::Polyline {
                rect: Rect::new(6., 6., 30., 30.),
                points: vec![[0.05, 0.1], [0.48, 0.9], [0.95, 0.08]],
                closed: true,
                stroke_width: 4.,
                color: [240, 80, 20, 255],
                round_caps: true,
                fill: Some([20, 100, 220, 140]),
            }),
        ];
        let (w, h, scale) = (144, 80, 1.5);
        let paint = |bytes: &mut [u8], region, scratch: &mut RepairScratch| {
            let target = ShmTarget {
                bytes,
                width: w,
                height: h,
                scale,
                format: PixelFormat::Rgba,
            };
            paint_items(&items, (0., 0.), target, region, scratch, &[]).unwrap();
        };
        let whole = Damage::full(w, 72);
        let mut one = vec![9u8; (w * h * 4) as usize];
        let mut two = one.clone();
        paint(&mut one, whole, &mut RepairScratch::default());
        let left = Damage { w: 72, ..whole };
        let mut scratch = RepairScratch::default();
        paint(&mut two, left, &mut scratch);
        let drawn = scratch.obtained;
        paint(&mut two, Damage { x: 72, ..left }, &mut scratch);
        assert!(one == two, "two pieces differ from one compose");
        assert!(
            drawn > 0 && scratch.obtained == drawn,
            "the polyline's scratch: {drawn} px, then {}",
            scratch.obtained
        );
        assert_eq!(scratch.strip_masks, 0, "B0584: no polyline needs one");
    }
    /// B0574: an opaque fill stores its interior band without the mask, and every full paint
    /// (a layer flatten) and damage piece equals the masked fill from before (`OLD_FILL`).
    #[test]
    fn an_opaque_fill_stores_its_interior_directly_and_paints_the_same_pixels() {
        fn draw(items: &[Item], at: (f32, f32), (w, h): (u32, u32), s: f32, d: Damage) -> Vec<u8> {
            let mut bytes: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
            let target = ShmTarget {
                bytes: &mut bytes,
                width: w,
                height: h,
                scale: s,
                format: PixelFormat::Rgba,
            };
            paint_items(items, at, target, d, &mut RepairScratch::default(), &[]).unwrap();
            bytes
        }
        let item = |primitive, clip| Item {
            id: String::new(),
            primitive,
            clip,
            raster: None,
            image: None,
        };
        let opaque = [40, 70, 100, 255];
        let card = Rect::new(10.4, 8.7, 70.3, 44.6);
        let clip = Some(Rect::new(14.2, 4., 50.6, 41.3));
        let cases = [
            (card, 0., None, None),
            (card, 3., None, None),
            (card, 12., Some(([200, 30, 40, 180], 2.)), None),
            (card, 12., None, clip),
            // A pill (no rows between its corners) and a circle (no interior).
            (card, 9999., None, None),
            (Rect::new(30.2, 17.6, 30., 30.), 15., None, None),
            (card, 3., Some(([90, 90, 110, 255], 1.5)), clip),
        ];
        let mut pieces = vec![
            Rect::new(8., 6., 14., 12.),
            Rect::new(70., 40., 14., 16.),
            Rect::new(30., 6., 30., 5.),
            Rect::new(6., 20., 6., 30.),
            Rect::new(20., 15., 50., 30.),
            Rect::new(0., 0., 96., 12.),
            Rect::new(76., 0., 10., 64.),
        ];
        pieces.extend((0..24).map(|i| {
            let (x, y) = (((i * 17 + 3) % 90) as f32, ((i * 11 + 1) % 60) as f32);
            Rect::new(x, y, 1. + (i % 23) as f32, 1. + (i % 19) as f32)
        }));
        let mut stored = 0;
        for scale in [1_f32, 1.25, 1.5, 2.] {
            let size = ((96. * scale) as u32, (64. * scale) as u32);
            let under = Primitive::rounded(Rect::new(0., 0., 96., 64.), 0., [10, 200, 90, 120]);
            for (rect, radius, border, clip) in cases {
                let fill = Primitive::Rounded {
                    rect,
                    radius,
                    fill: opaque,
                    border,
                    radial: None,
                };
                let items = [item(under.clone(), None), item(fill, clip)];
                for at in [(0., 0.), (0.5, -0.25), (-2.25, 1.125), (0.3333, -0.6667)] {
                    let case = format!("s{scale} r{radius} {border:?} {clip:?} {at:?}");
                    let pieces = pieces.iter().map(|p| p.pixels(scale, size.0, size.1));
                    for damage in std::iter::once(Damage::full(size.0, size.1)).chain(pieces) {
                        let before = DIRECT_FILLS.get();
                        OLD_FILL.set(true);
                        let old = draw(&items, at, size, scale, damage);
                        assert_eq!(DIRECT_FILLS.get(), before, "the reference stores none");
                        OLD_FILL.set(false);
                        let new = draw(&items, at, size, scale, damage);
                        stored += DIRECT_FILLS.get() - before;
                        assert!(old == new, "{case} {damage:?}: not the masked fill");
                    }
                }
            }
        }
        assert!(stored > 0);
        // Scale 1: the band between the corners' columns, 19..62 by 11..50, is the larger.
        let card = Primitive::rounded(Rect::new(10.5, 10.25, 60., 40.), 8., opaque);
        let before = DIRECT_FILLS.get();
        let full = Damage::full(80, 64);
        draw(&[item(card, None)], (0., 0.), (80, 64), 1., full);
        assert_eq!(DIRECT_FILLS.get() - before, 43 * 39);
    }
    /// B0602: an opaque fill paints with its hole cut out of its path (tiny-skia walks no span
    /// across it), with the pixels from before (`B0584_OFF` 64): cards, bordered frames and
    /// clipped cards over a translucent fill, radii 0, 4, 12 and 24, scales 1-2, sub-pixel
    /// origins, canvases from 40 × 30 px to a 2880 × 1800 window body, full damage and pieces.
    #[test]
    fn a_fill_with_its_hole_cut_out_paints_the_pixels_from_before() {
        fn pair(
            items: &[Item],
            at: (f32, f32),
            (w, h, s): (u32, u32, f32),
            back: &[u8],
            d: Damage,
        ) -> (bool, usize) {
            let draw = |off: u8| {
                let mut bytes = back.to_vec();
                let target = ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: s,
                    format: PixelFormat::Rgba,
                };
                B0584_OFF.set(off);
                paint_items(items, at, target, d, &mut RepairScratch::default(), &[]).unwrap();
                B0584_OFF.set(0);
                bytes
            };
            let before = HOLED_FILLS.get();
            let old = draw(64);
            assert_eq!(HOLED_FILLS.get(), before, "the reference cuts no hole");
            let new = draw(0);
            (old == new, HOLED_FILLS.get() - before)
        }
        let item = |primitive, clip| Item {
            id: String::new(),
            primitive,
            clip,
            raster: None,
            image: None,
        };
        let opaque = [40, 70, 100, 255];
        let frame = Some(([200, 30, 40, 180], 1.5));
        let under = |w, h| Primitive::rounded(Rect::new(0., 0., w, h), 0., [10, 200, 90, 120]);
        let mut cut = 0;
        for scale in [1_f32, 1.25, 1.5, 2.] {
            for (size, rect) in [
                ((40., 30.), Rect::new(2.3, 1.6, 35.4, 26.7)),
                ((160., 100.), Rect::new(10.4, 8.7, 140.3, 84.6)),
            ] {
                let (w, h) = ((size.0 * scale) as u32, (size.1 * scale) as u32);
                let back: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
                let clip = Rect::new(
                    rect.x + rect.w * 0.3,
                    rect.y - 3.,
                    rect.w * 0.5,
                    rect.h * 0.8,
                );
                // A corner, a band across and a side strip.
                let pieces = [
                    Rect::new(0., 0., size.0 * 0.4, size.1 * 0.3),
                    Rect::new(0., size.1 * 0.4, size.0, size.1 * 0.2),
                    Rect::new(size.0 * 0.8, 0., size.0 * 0.2, size.1),
                ]
                .map(|p| p.pixels(scale, w, h));
                for radius in [0., 4., 12., 24.] {
                    for (border, clip) in [(None, None), (frame, None), (None, Some(clip))] {
                        let fill = Primitive::Rounded {
                            rect,
                            radius,
                            fill: opaque,
                            border,
                            radial: None,
                        };
                        let items = [item(under(size.0, size.1), None), item(fill, clip)];
                        for at in [(0., 0.), (0.5, -0.25), (-2.25, 1.125), (0.3333, -0.6667)] {
                            for d in std::iter::once(Damage::full(w, h)).chain(pieces) {
                                let (same, n) = pair(&items, at, (w, h, scale), &back, d);
                                let case = format!("s{scale} r{radius} {border:?} {clip:?} {at:?}");
                                assert!(same, "{case} {d:?}: not the pixels from before");
                                cut += n;
                            }
                        }
                    }
                }
            }
        }
        assert!(cut > 0);
        // The window body of a 2880 × 1800 output (borderless, and framed), full damage (a
        // rescale, a first paint) cutting its hole, and a corner piece.
        let (w, h) = (2880, 1800);
        let back: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        for (scale, at, radius, border) in [
            (1_f32, (0., 0.), 12., None),
            (1.25, (0.3333, -0.6667), 24., frame),
            (1.5, (0., 0.), 12., None),
            (2., (0.5, -0.25), 4., None),
        ] {
            let (lw, lh) = (w as f32 / scale, h as f32 / scale);
            let fill = Primitive::Rounded {
                rect: Rect::new(12.5, 9.25, lw - 25.3, lh - 20.1),
                radius,
                fill: opaque,
                border,
                radial: None,
            };
            let items = [item(under(lw, lh), None), item(fill, None)];
            let corner = Rect::new(0., 0., 300., 200.).pixels(scale, w, h);
            for d in [Damage::full(w, h), corner] {
                let (same, n) = pair(&items, at, (w, h, scale), &back, d);
                assert!(
                    same,
                    "body s{scale} r{radius} {d:?}: not the pixels from before"
                );
                let full = d == Damage::full(w, h);
                assert!(
                    n >= 1 && (n == 1 || !full),
                    "body s{scale} r{radius} {d:?}: {n} cut"
                );
            }
        }
    }
    /// B0608: an over-budget piece of a translucent fill paints without the full mask, the px of
    /// its padded bounds past the clip put back, with the pixels from before (`FULL_MASK`) over
    /// random pixels: radii 0 and 12, scales 1, 1.25 and 1.5, sub-pixel origins, alphas 0.04, 0.5
    /// and 0.99, borders of 1.5 and 0.5 px (a hairline), damage around the fill or cutting 1 or
    /// 3 px off its edges. An opaque fill or border, or a clip small beside its fill, keeps the
    /// mask. graph-demo's canvas card at 2880 × 1800, whose middle piece is over the cap, does not.
    #[test]
    fn an_over_budget_translucent_fill_paints_the_pixels_from_before() {
        fn pair(
            items: &[Item],
            at: (f32, f32),
            (w, h, s): (u32, u32, f32),
            back: &[u8],
            (d, limit): (Damage, usize),
        ) -> (bool, usize) {
            let draw = |full: bool| {
                let mut bytes = back.to_vec();
                let target = ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: s,
                    format: PixelFormat::Rgba,
                };
                let mut scratch = RepairScratch {
                    limit,
                    ..RepairScratch::default()
                };
                FULL_MASK.set(full);
                paint_items_on(items, at, target, d, &mut scratch, &[], true).unwrap();
                FULL_MASK.set(false);
                bytes
            };
            let before = BARE_FILLS.get();
            let old = draw(true);
            assert_eq!(BARE_FILLS.get(), before, "the reference masks every fill");
            let new = draw(false);
            (old == new, BARE_FILLS.get() - before)
        }
        let item = |rect, radius, fill, border| Item {
            id: String::new(),
            primitive: Primitive::Rounded {
                rect,
                radius,
                fill,
                border,
                radial: None,
            },
            clip: None,
            raster: None,
            image: None,
        };
        let rect = Rect::new(10.4, 8.7, 600.3, 380.6);
        let tint = |a| [40, 70, 100, a];
        let mut paints = Vec::new();
        for a in [255, 10, 128, 252] {
            for border in [None, Some((tint(180), 1.5)), Some((tint(90), 0.5))] {
                paints.push((tint(a), border));
            }
        }
        paints.push((tint(128), Some((tint(255), 1.5))));
        let span = |x: u32, y: u32, right: u32, bottom: u32| Damage {
            x,
            y,
            w: right - x,
            h: bottom - y,
        };
        let mut bare = 0;
        for scale in [1_f32, 1.25, 1.5] {
            let (w, h) = ((640. * scale) as u32, (400. * scale) as u32);
            let back: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
            for at in [(0., 0.), (0.3333, -0.6667)] {
                let px = rect.translated(at.0, at.1).pixels(scale, w, h);
                let (x, y, right, bottom) = (px.x, px.y, px.x + px.w, px.y + px.h);
                // Around the fill, 1 px off its right and bottom, 3 px off its left and top (all
                // wide), and a small piece inside it.
                let damage = [
                    (span(x - 4, y - 4, right + 4, bottom + 4), true),
                    (span(x - 4, y - 4, right - 1, bottom - 1), true),
                    (span(x + 3, y + 3, right + 4, bottom + 4), true),
                    (span(x + 40, y + 30, x + 60, y + 42), false),
                ];
                for radius in [0., 12.] {
                    for &(fill, border) in &paints {
                        let items = [item(rect, radius, fill, border)];
                        let translucent = fill[3] < 255 && border.is_none_or(|(c, _)| c[3] < 255);
                        for (d, wide) in damage {
                            let (same, n) = pair(&items, at, (w, h, scale), &back, (d, 1));
                            let case =
                                format!("s{scale} r{radius} {fill:?} {border:?} {at:?} {d:?}");
                            assert!(same, "{case}: not the pixels from before");
                            assert_eq!(n > 0, translucent && wide, "{case}: {n} unmasked");
                            bare += n;
                        }
                    }
                }
            }
        }
        assert!(bare > 0);
        // graph-demo's card: its corners take the scratch, its middle piece paints unmasked.
        let (w, h) = (2880, 1800);
        let back: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let card = [item(Rect::new(12., 12., 1892., 1112.), 8., tint(10), None)];
        let d = (span(18, 18, 2856, 1686), 0);
        assert_eq!(pair(&card, (0., 0.), (w, h, 1.5), &back, d), (true, 1));
    }
    /// B0615: a translucent borderless piece clear of its corners stores its band of one colour as
    /// tiny-skia's blend over it, with the pixels from before (`B0615_OFF`), through the scratch
    /// and over budget (limit 1): over a uniform opaque fill, B0608's random back and that fill
    /// with a 1 px stripe across the damage; radii 0 and 12, alphas 10, 128, 252 and 255, borders
    /// of 1.5 and 0.5 px, scales 1-1.5, sub-pixel origins; damage around the card, 1 and 3 px off
    /// its edges, wide and tall interior pieces, a piece reaching a corner. Under a later opaque
    /// fill (B0610's skipped clear) too. graph-demo's card over its surface paints none unmasked.
    #[test]
    fn a_translucent_fill_over_one_colour_stores_its_blend_with_the_pixels_from_before() {
        fn pair(
            items: &[Item],
            at: (f32, f32),
            (w, h, s): (u32, u32, f32),
            back: &[u8],
            (d, limit, zeroed, b0610): (Damage, usize, bool, u8),
        ) -> (bool, usize, usize, Vec<u8>) {
            let draw = |off: bool| {
                let mut bytes = back.to_vec();
                let target = ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: s,
                    format: PixelFormat::Rgba,
                };
                let mut scratch = RepairScratch {
                    limit,
                    ..RepairScratch::default()
                };
                B0615_OFF.set(off);
                B0610_OFF.set(b0610);
                paint_items_on(items, at, target, d, &mut scratch, &[], zeroed).unwrap();
                B0615_OFF.set(false);
                B0610_OFF.set(0);
                bytes
            };
            let before = TINT_PX.get();
            let old = draw(true);
            assert_eq!(TINT_PX.get(), before, "the reference stores none");
            let bare = BARE_FILLS.get();
            let new = draw(false);
            let (px, bare) = (TINT_PX.get() - before, BARE_FILLS.get() - bare);
            (old == new, px, bare, new)
        }
        let item = |rect, radius, fill, border| Item {
            id: String::new(),
            primitive: Primitive::Rounded {
                rect,
                radius,
                fill,
                border,
                radial: None,
            },
            clip: None,
            raster: None,
            image: None,
        };
        let rect = Rect::new(10.4, 8.7, 600.3, 380.6);
        let tint = |a| [40, 70, 100, a];
        let under = item(Rect::new(-8., -8., 656., 416.), 0., [30, 60, 90, 255], None);
        let mut cards = Vec::new();
        for radius in [0., 12.] {
            for a in [10, 128, 252, 255] {
                for border in [None, Some((tint(180), 1.5)), Some((tint(90), 0.5))] {
                    cards.push((radius, a, border));
                }
            }
        }
        let span = |x: u32, y: u32, right: u32, bottom: u32| Damage {
            x,
            y,
            w: right - x,
            h: bottom - y,
        };
        let (mut stored, mut dead) = (0, 0);
        for scale in [1_f32, 1.25, 1.5] {
            let (w, h) = ((640. * scale) as u32, (400. * scale) as u32);
            let size = (w, h, scale);
            let random: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
            for at in [(0., 0.), (0.3333, -0.6667)] {
                let px = rect.translated(at.0, at.1).pixels(scale, w, h);
                let (x, y, right, bottom) = (px.x, px.y, px.x + px.w, px.y + px.h);
                // Around the card (both its edge bands: none stored), 1 px off its right and
                // bottom, 3 px off its left and top, wide and tall pieces inside, a corner.
                let damage = [
                    span(x - 4, y - 4, right + 4, bottom + 4),
                    span(x - 4, y - 4, right - 1, bottom - 1),
                    span(x + 3, y + 3, right + 4, bottom + 4),
                    span(x + 40, y + 30, x + 300, y + 42),
                    span(x + 40, y + 30, x + 52, y + 300),
                    span(x - 4, y - 4, x + 100, y + 80),
                ];
                for &(radius, a, border) in &cards {
                    // Under the card: 0 a uniform opaque fill, 1 the random back, 2 that fill
                    // with a 1 px column of another colour through the damage's middle. A
                    // border keeps the scratch: over the uniform fill only.
                    for n in (0..3).filter(|&n| n == 0 || border.is_none()) {
                        let case = format!("s{scale} r{radius} a{a} {border:?} back {n} {at:?}");
                        let one = n == 0 && a < 255 && border.is_none();
                        let mut sum = 0;
                        for d in damage {
                            let middle = (d.x + d.w / 2) as f32 / scale - at.0;
                            let stripe = Rect::new(middle, -8., 1. / scale, 416.);
                            let stripe = item(stripe, 0., [200, 40, 40, 255], None);
                            let mut items = match n {
                                0 => vec![under.clone()],
                                1 => vec![],
                                _ => vec![under.clone(), stripe],
                            };
                            items.push(item(rect, radius, tint(a), border));
                            for limit in [0, 1] {
                                let case = format!("{case} {d:?} limit {limit}");
                                let run = (d, limit, true, 0);
                                let (same, px, ..) = pair(&items, at, size, &random, run);
                                assert!(same, "{case}: not the pixels from before");
                                assert!(px == 0 || one, "{case}: {px} px stored");
                                sum += px;
                            }
                        }
                        assert_eq!(sum > 0, one, "{case}: {sum} px stored");
                        stored += sum;
                    }
                }
                // B0610: under a later opaque fill the clear skips what that fill stores, and the
                // card's band reads what lies there; the pixels with and without either fix.
                let cover = item(Rect::new(200.3, 100.6, 250., 180.), 0., tint(255), None);
                let items = [item(rect, 12., tint(128), None), cover];
                let flat = [9_u8, 8, 7, 255].repeat((w * h) as usize);
                for d in damage {
                    for (back, limit) in [(&random, 0), (&random, 1), (&flat, 0), (&flat, 1)] {
                        let mut drawn = Vec::new();
                        for b0610 in [0, 1] {
                            let case = format!("B0610 {b0610} s{scale} {at:?} {d:?} {limit}");
                            let before = DEAD_PX.get();
                            let run = (d, limit, false, b0610);
                            let (same, px, _, new) = pair(&items, at, size, back, run);
                            assert!(same, "{case}: not the pixels from before");
                            (stored, dead) = (stored + px, dead + DEAD_PX.get() - before);
                            drawn.push(new);
                        }
                        let case = format!("s{scale} {at:?} {d:?} limit {limit}");
                        assert!(drawn[0] == drawn[1], "{case}: not the pixels without B0610");
                    }
                }
            }
        }
        assert!(stored > 0 && dead > 0, "stored {stored}, skipped {dead}");
        // graph-demo's card over its surface: the middle piece (pan) and a hover's wide piece
        // store their band; over budget, no piece paints unmasked.
        let (w, h) = (2880, 1800);
        let back: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let surface = item(Rect::new(0., 0., 1920., 1200.), 0., [24, 26, 32, 255], None);
        let items = [
            surface,
            item(Rect::new(12., 12., 1892., 1112.), 8., tint(10), None),
        ];
        for d in [span(18, 18, 2856, 1686), span(300, 600, 1500, 640)] {
            for limit in [0, 1] {
                let run = (d, limit, true, 0);
                let (same, px, bare, _) = pair(&items, (0., 0.), (w, h, 1.5), &back, run);
                let case = format!("graph-demo {d:?} limit {limit}");
                assert!(same && px > 0, "{case}: {same}, {px} px stored");
                assert_eq!(bare, 0, "{case}: painted unmasked");
            }
        }
    }
    /// B0584: a borderless opaque body's piece clear of its corners (a side strip, an end band)
    /// stores its 255 band directly and sends tiny-skia only the edge band beside it, at either
    /// end, and a side strip over equal rows paints one row, with the pixels from before
    /// (`B0584_OFF`). B0592: a side strip past a corner box splits at that corner's rows first.
    #[test]
    fn a_body_piece_clear_of_its_corners_rasterises_only_its_edge_band() {
        let body = Primitive::rounded(Rect::new(10.5, 20., 100., 200.), 8., [40, 70, 100, 255]);
        let items = [Item {
            id: String::new(),
            primitive: body,
            clip: None,
            raster: None,
            image: None,
        }];
        let (w, h) = (160, 260);
        let back: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let draw = |piece, off: u8| {
            let (mut bytes, mut scratch) = (back.clone(), RepairScratch::default());
            let target = ShmTarget {
                bytes: &mut bytes,
                width: w,
                height: h,
                scale: 1.,
                format: PixelFormat::Rgba,
            };
            B0584_OFF.set(off);
            paint_items(&items, (0., 0.), target, piece, &mut scratch, &[]).unwrap();
            B0584_OFF.set(0);
            (bytes, scratch.obtained)
        };
        let d = |x, y, w, h| Damage { x, y, w, h };
        // The left and right side strips, the top and bottom bands: scratch px with both fixes,
        // without the crop, without the row copy, without either.
        for (piece, px) in [
            (d(0, 60, 20, 120), [3, 12, 360, 1440]),
            (d(100, 60, 30, 120), [3, 13, 360, 1560]),
            (d(40, 10, 40, 30), [80, 880, 80, 880]),
            (d(40, 200, 40, 40), [80, 880, 80, 880]),
            // Into the bottom corner's rows: 3 × 1 and 16 × 12 (with the corner box) px.
            (d(0, 60, 24, 155), [195, 208, 642, 2592]),
        ] {
            let drawn = [0, 1, 2, 3].map(|off| draw(piece, off));
            let same = drawn.iter().all(|(bytes, _)| *bytes == drawn[3].0);
            assert!(same, "{piece:?}: not the pixels from before");
            assert_eq!(drawn.map(|r| r.1), px, "{piece:?}: scratch px");
        }
    }
    /// B0584: a slide body's pieces (its side strips and end bands, the flat middle) over 64
    /// sub-pixel offsets × scales 1-2, opaque and translucent, radii 0, 3 and 12, a border, with
    /// fillets, over a cleared, a flat and a striped destination, paint the pixels from before
    /// every B0584 fix (`B0584_OFF`), each fillet drawn once for all the pieces, and a bare
    /// opaque body takes fewer scratch px. B0592: and a body joined above and on its right, a side
    /// strip past its corner box (a control centre's), the pixels from before B0592's split.
    #[test]
    fn slide_body_pieces_paint_the_pixels_from_before() {
        fn draw(
            items: &[Item],
            at: (f32, f32),
            back: &[u8],
            (w, h, s): (u32, u32, f32),
            pieces: &[Damage],
            off: u8,
        ) -> (Vec<u8>, u64, usize) {
            let (mut bytes, mut scratch) = (back.to_vec(), RepairScratch::default());
            // As a slide call: its pieces share the polylines drawn.
            scratch.polylines = (off & 4 == 0).then(Vec::new);
            B0584_OFF.set(off);
            for &piece in pieces {
                let target = ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale: s,
                    format: PixelFormat::Rgba,
                };
                paint_items(items, at, target, piece, &mut scratch, &[]).unwrap();
            }
            B0584_OFF.set(0);
            let drawn = scratch.polylines.map_or(0, |c| c.len());
            (bytes, scratch.obtained, drawn)
        }
        let item = |primitive| Item {
            id: String::new(),
            primitive,
            clip: None,
            raster: None,
            image: None,
        };
        let (opaque, glass) = ([40, 70, 100, 255], [200, 30, 40, 180]);
        let ((cw, ch), body) = ((48., 80.), Rect::new(9.37, 6.71, 30.13, 66.29));
        let sheet = |rect| item(Primitive::rounded(rect, 0., [10, 200, 90, 120]));
        let stripes = (0..6).map(|k| sheet(Rect::new(0., 5. + 13. * k as f32, cw, 3.5)));
        let flat = vec![sheet(Rect::new(0., 0., cw, ch))];
        let unders = [vec![], flat, stripes.collect()];
        let fillets = [(-6., 4.), (-6., body.h - 10.)].map(|(x, y)| {
            item(Primitive::Polyline {
                rect: Rect::new(body.x + x, body.y + y, 6., 6.),
                points: vec![[0., 0.], [1., 0.], [1., 1.]],
                closed: true,
                stroke_width: 0.,
                color: [0; 4],
                round_caps: false,
                fill: Some(opaque),
            })
        });
        let border = Some(([90, 90, 110, 255], 1.5));
        let joined = Rect::new(body.x, body.y - 12., body.w + 12., body.h + 12.);
        let fills = [
            (body, 0., opaque, None),
            (body, 3., opaque, None),
            (body, 12., opaque, None),
            (body, 3., glass, None),
            (body, 12., glass, None),
            (body, 8., opaque, border),
            (joined, 12., opaque, None),
        ];
        // The flat middle and the pieces around it, as `paint_slide` cuts a frame.
        let (x0, x1) = (body.x + 8., body.x + body.w - 8.);
        let (y0, y1) = (body.y + 5., body.y + body.h - 5.);
        let pieces = [
            Rect::new(0., y0, x0, y1 - y0),
            Rect::new(x1, y0, cw - x1, y1 - y0),
            Rect::new(0., 0., cw, y0),
            Rect::new(0., y1, cw, ch - y1),
            Rect::new(x0, y0, x1 - x0, y1 - y0),
            Rect::new(0., y0, body.x + 15., y1 - y0),
        ];
        let (mut new_px, mut old_px) = (0, 0);
        for s in [1_f32, 1.25, 1.5, 2.] {
            let (w, h) = ((cw * s) as u32, (ch * s) as u32);
            let back: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
            let pieces: Vec<_> = pieces.iter().map(|p| p.pixels(s, w, h)).collect();
            let size = (w, h, s);
            for k in 0..64 {
                let (under, k) = (&unders[k % 3], k as f32);
                let at = (k / 64. + 0.00173 * k, 0.5 - k / 128. - 0.0041 * k);
                for &(rect, radius, fill, border) in &fills {
                    let mut items = under.clone();
                    items.push(item(Primitive::Rounded {
                        rect,
                        radius,
                        fill,
                        border,
                        radial: None,
                    }));
                    items.extend(fillets.iter().cloned());
                    let new = draw(&items, at, &back, size, &pieces, 0);
                    let old = draw(&items, at, &back, size, &pieces, 0x1f);
                    if new.0 != old.0 {
                        let first = new.0.iter().zip(&old.0).position(|(a, b)| a != b);
                        let px = first.unwrap_or(0) / 4;
                        let (x, y) = (px % w as usize, px / w as usize);
                        // The fixes that, each off alone, give other pixels.
                        let off = |b| draw(&items, at, &back, size, &pieces, b).0;
                        let alone: Vec<u8> = [1, 2, 4, 8, 16]
                            .into_iter()
                            .filter(|&b| off(b) != new.0)
                            .collect();
                        let case = format!("s{s} {at:?} {rect:?} r{radius} {fill:?} {border:?}");
                        panic!("{case} under {}: px ({x}, {y}); {alone:?}", under.len());
                    }
                    assert_eq!(new.2, 2, "each fillet drawn once for all the pieces");
                    if under.is_empty() && border.is_none() && fill[3] == 255 {
                        new_px += new.1;
                        old_px += old.1;
                    }
                }
            }
        }
        assert!(new_px < old_px, "{new_px} vs {old_px} scratch px");
    }
    #[test]
    fn translated_fractional_scale_polyline_matches_retained_pixels_inside_damage_clip() {
        use crate::{CpuRenderer, PixelFormat, Renderer, ShmTarget};
        let mut scene = scene();
        scene.offset = (4., 2.);
        scene.bounds = Rect::new(0., 0., 48., 42.);
        scene.layers.clear();
        scene.primitives = vec![Primitive::Polyline {
            rect: Rect::new(5., 4., 32., 28.).translated(0.25, 0.5),
            points: vec![[0.05, 0.1], [0.48, 0.9], [0.95, 0.08]],
            closed: true,
            stroke_width: 4.,
            color: [240, 80, 20, 255],
            round_caps: true,
            fill: Some([20, 100, 220, 140]),
        }];
        scene.clips.insert(0, Rect::new(9., 8., 25., 20.));
        let (w, h, scale) = (90, 75, 1.5);
        let damage = Damage {
            x: 16,
            y: 14,
            w: 34,
            h: 30,
        };
        let mut direct = vec![0; (w * h * 4) as usize];
        let mut retained = direct.clone();
        let mut cpu = CpuRenderer::default();
        cpu.prepare(&scene, scale).unwrap();
        cpu.render(
            &scene,
            ShmTarget {
                bytes: &mut direct,
                width: w,
                height: h,
                scale,
                format: PixelFormat::Rgba,
            },
            damage,
        )
        .unwrap();
        let mut tree = TreeCpuRenderer::default();
        tree.prepare(&scene, scale).unwrap();
        tree.render(
            &scene,
            ShmTarget {
                bytes: &mut retained,
                width: w,
                height: h,
                scale,
                format: PixelFormat::Rgba,
            },
            damage,
        )
        .unwrap();
        let max_error = direct
            .iter()
            .zip(&retained)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(
            max_error <= 1,
            "direct/vector composite differs by {max_error}/255"
        );
        let mut full = vec![0; direct.len()];
        tree.render(
            &scene,
            ShmTarget {
                bytes: &mut full,
                width: w,
                height: h,
                scale,
                format: PixelFormat::Rgba,
            },
            Damage::full(w, h),
        )
        .unwrap();
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                if x < damage.x
                    || x >= damage.x + damage.w
                    || y < damage.y
                    || y >= damage.y + damage.h
                {
                    full[i..i + 4].fill(0);
                }
            }
        }
        assert!(
            retained == full,
            "partial repair must exactly match the clipped full frame"
        );
    }
    #[test]
    fn over_budget_image_degrades_to_an_uncached_raster_with_one_marker() {
        let scene = scene();
        let mut full = TreeCache::default();
        full.prepare(&scene, 1.).unwrap();
        let want = full.frame.as_ref().unwrap().items[0]
            .raster
            .clone()
            .unwrap();
        let budget = bead_core::cache::Budget::new("test-b0318-image", 256);
        let mut cache = TreeCache {
            raster_budget: Some(budget.clone()),
            ..TreeCache::default()
        };
        cache.prepare(&scene, 1.).unwrap();
        let got = cache.frame.as_ref().unwrap().items[0]
            .raster
            .clone()
            .unwrap();
        assert_eq!(
            got.pixels.data(),
            want.pixels.data(),
            "same pixels, not retained"
        );
        assert_eq!(budget.used(), 0);
        assert!(
            cache.entries.is_empty(),
            "uncached rasters are not retained"
        );
        assert_eq!(stored(&cache), 0, "nor stored (B0628)");
        assert!(
            !bead_core::cache::report_degrade("test-b0318-image", 1, 1, "uncached"),
            "prepare already printed this owner's marker"
        );
    }

    #[test]
    fn image_beyond_the_transient_bound_is_skipped_not_fatal() {
        let _serial = LARGE_RASTER_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        let mut scene = scene();
        scene.primitives.truncate(1);
        scene.layers[0].bounds = Rect::new(0., 0., 8., 8.);
        let budget = bead_core::cache::Budget::new("test-b0318-skip", 256);
        let mut cache = TreeCache {
            raster_budget: Some(budget.clone()),
            ..TreeCache::default()
        };
        // 8 x 8 at scale 400 is a 3200 x 3200 raster, past the 24 MiB transient bound.
        cache.prepare(&scene, 400.).unwrap();
        let raster = cache.frame.as_ref().unwrap().items[0]
            .raster
            .clone()
            .unwrap();
        assert_eq!((raster.pixels.width(), raster.pixels.height()), (1, 1));
        assert_eq!(budget.used(), 0);
        assert_eq!(stored(&cache), 0, "a skipped raster is not stored (B0628)");
    }

    #[test]
    fn over_cap_repair_scratch_paints_the_same_pixels_directly() {
        use crate::{PixelFormat, Renderer, ShmTarget};
        let mut scene = scene();
        scene.bounds = Rect::new(0., 0., 48., 42.);
        scene.layers.clear();
        scene.primitives = vec![Primitive::Polyline {
            rect: Rect::new(5., 4., 32., 28.),
            points: vec![[0.05, 0.1], [0.48, 0.9], [0.95, 0.08]],
            closed: true,
            stroke_width: 4.,
            color: [240, 80, 20, 255],
            round_caps: true,
            fill: Some([20, 100, 220, 140]),
        }];
        let (w, h, scale) = (72, 63, 1.5);
        let render = |limit: usize| {
            let mut bytes = vec![0; (w * h * 4) as usize];
            let mut tree = TreeCpuRenderer::default();
            tree.repair_scratch.limit = limit;
            tree.prepare(&scene, scale).unwrap();
            tree.render(
                &scene,
                ShmTarget {
                    bytes: &mut bytes,
                    width: w,
                    height: h,
                    scale,
                    format: PixelFormat::Rgba,
                },
                Damage::full(w, h),
            )
            .unwrap();
            bytes
        };
        let scratch = render(0);
        let direct = render(1024);
        assert!(scratch.iter().any(|b| *b != 0));
        let worst = scratch
            .iter()
            .zip(&direct)
            .map(|(a, b)| a.abs_diff(*b))
            .max();
        assert!(worst <= Some(2), "direct paint differs by {worst:?}/255");
        let mut spent = RepairScratch {
            limit: 1024,
            ..RepairScratch::default()
        };
        let error = spent.obtain(72, 63).err().unwrap().to_string();
        assert!(
            error.contains("cpu-repair-scratch")
                && error.contains("need=")
                && error.contains("cap=1024")
        );
    }

    /// A panel scene whose root is a transparent max-size surface and whose body (joined to the
    /// top edge, with its shadow) is `body`: what `Panel.body` + `join_edge="top"` lay out.
    fn body_scene(body: Rect) -> Scene {
        let radius = 24.;
        let shadow = Rect::new(
            body.x - 30.,
            body.y - 30. - radius,
            body.w + 60.,
            body.h + 60. + radius,
        );
        let joined = Rect::new(body.x, body.y - radius, body.w, body.h + radius);
        let mut scene = Scene::empty(488., 584.);
        scene.bounds = Rect::new(-32., -32., 488., 584.);
        scene.offset = (32., 32.);
        scene.primitives = vec![
            Primitive::Shadow {
                rect: shadow,
                radius,
                blur: 10.,
                spread: 0.,
                dy: 0.,
                alpha: 1.,
            },
            Primitive::Rounded {
                rect: joined,
                radius,
                fill: [30, 30, 40, 255],
                border: None,
                radial: None,
            },
            Primitive::Rounded {
                rect: Rect::new(body.x + 16., body.y + 16., 80., 24.),
                radius: 6.,
                fill: [200, 80, 80, 255],
                border: None,
                radial: None,
            },
        ];
        scene.clips = BTreeMap::from([
            (
                0,
                Rect::new(body.x - 30., body.y, body.w + 60., body.h + 30.),
            ),
            (1, body),
        ]);
        scene.layers = vec![
            crate::SceneLayer {
                id: "root".into(),
                parent: None,
                own: 0..0,
                subtree_end: 3,
                bounds: Rect::new(0., 0., 424., 520.),
                scroll: None,
            },
            crate::SceneLayer {
                id: "body".into(),
                parent: Some("root".into()),
                own: 0..2,
                subtree_end: 3,
                bounds: body,
                scroll: None,
            },
            crate::SceneLayer {
                id: "chip".into(),
                parent: Some("body".into()),
                own: 2..3,
                subtree_end: 3,
                bounds: Rect::new(body.x + 16., body.y + 16., 80., 24.),
                scroll: None,
            },
        ];
        scene.motion = Some(crate::Motion {
            id: "peek".into(),
            open: true,
            duration: 0.22,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![
                (0, scene.primitives[0].clone()),
                (1, scene.primitives[1].clone()),
            ],
            art: None,
            body: Some(body),
            origin: None,
        });
        scene
    }
    #[test]
    fn a_declared_body_reveals_from_its_edge_with_joined_corners_and_clips_input_to_itself() {
        let body = Rect::new(124., 0., 300., 160.);
        let mut scene = body_scene(body);
        for progress in [0., 0.25, 0.5, 1.] {
            scene.reveal(progress);
            let window = scene.reveal_window_at(progress).unwrap();
            assert!((window.y + window.h - (body.y + body.h * progress)).abs() < 1e-3);
            let Primitive::Rounded { rect, radius, .. } = scene.primitives[1] else {
                panic!()
            };
            // The box keeps its extension behind the joined edge (square there), its radius,
            // and grows to exactly the revealed part of the body.
            assert_eq!((rect.x, rect.y, rect.w, radius), (124., -24., 300., 24.));
            assert!(
                (rect.h - (24. + 160. * progress)).abs() < 1e-3,
                "{progress}: {rect:?}"
            );
            let Primitive::Shadow { rect, .. } = scene.primitives[0] else {
                panic!()
            };
            assert!((rect.h - (84. + 160. * progress)).abs() < 1e-3);
            assert_eq!(scene.clips[&1], body, "the joined edge stays clipped");
        }
        // Fully open restores the laid-out parts exactly.
        let (Primitive::Rounded { rect: restored, .. }, Primitive::Rounded { rect: laid_out, .. }) =
            (&scene.primitives[1], &body_scene(body).primitives[1])
        else {
            panic!()
        };
        assert_eq!(restored, laid_out);
        // A retarget mid-reveal: the body grew; the reveal follows the new body continuously.
        let grown = Rect::new(0., 0., 424., 300.);
        let mut scene = body_scene(grown);
        scene.reveal(0.5);
        let Primitive::Rounded { rect, .. } = scene.primitives[1] else {
            panic!()
        };
        assert_eq!((rect.x, rect.w, rect.h), (0., 424., 24. + 150.));
        assert_eq!(scene.reveal_window_at(0.5).unwrap().h, 150.); // B0507: flush at the joined edge
    }
    #[test]
    fn body_frames_damage_only_the_union_of_the_old_and_new_body() {
        // The peek grows to the panel over 26 frames; the max-size surface around it is untouched.
        let (w, h, scale) = (732, 876, 1.5);
        let mut renderer = TreeCpuRenderer::default();
        let mut tracker = crate::damage::FrameDamage::default();
        let mut pixels = vec![0; w as usize * h as usize * 4];
        let mut previous: Option<Rect> = None;
        let mut worst = 0usize;
        for frame in 0..=26 {
            let t = frame as f32 / 26.;
            let eased = 1. - (1. - t).powi(3);
            let body = Rect::new(
                124. - 124. * eased,
                0.,
                300. + 124. * eased,
                160. + 360. * eased,
            );
            let scene = body_scene(body);
            renderer.prepare(&scene, scale).unwrap();
            let prepared = renderer.prepared_frame().unwrap();
            let regions = tracker
                .update(&prepared, scene.offset, scene.opacity, w, h)
                .unwrap();
            let damage = regions
                .iter()
                .copied()
                .fold(Damage::full(0, 0), Damage::union);
            renderer
                .render(
                    &scene,
                    ShmTarget {
                        bytes: &mut pixels,
                        width: w,
                        height: h,
                        scale,
                        format: PixelFormat::Bgra,
                    },
                    damage,
                )
                .unwrap();
            if let Some(previous) = previous {
                let allowed = Rect::new(
                    (previous.x.min(body.x) - 30. + 32. - 2.) * scale,
                    (previous.y.min(body.y) - 30. - 24. + 32. - 2.) * scale,
                    ((previous.x + previous.w).max(body.x + body.w) - previous.x.min(body.x)
                        + 60.
                        + 4.)
                        * scale,
                    ((previous.y + previous.h).max(body.y + body.h) - previous.y.min(body.y)
                        + 60.
                        + 24.
                        + 4.)
                        * scale,
                );
                assert!(
                    damage.x as f32 >= allowed.x.floor()
                        && damage.y as f32 >= allowed.y.floor()
                        && (damage.x + damage.w) as f32 <= (allowed.x + allowed.w).ceil()
                        && (damage.y + damage.h) as f32 <= (allowed.y + allowed.h).ceil(),
                    "frame {frame}: damage {damage:?} leaves the body union {allowed:?}"
                );
                assert_ne!(damage, Damage::full(w, h));
                let bytes: usize = regions
                    .iter()
                    .map(|d| d.w as usize * d.h as usize * 4)
                    .sum();
                worst = worst.max(bytes);
            }
            previous = Some(body);
        }
        // Reported: bytes painted per grow frame at scale 1.5 vs the 2880x1800 output (46.7 MB).
        println!(
            "PEEK_GROW_DAMAGE worst_bytes_per_frame={worst} full_surface_bytes={}",
            w * h * 4
        );
        assert!(worst < 2_600_000, "{worst}");
        // By phase: at rest nothing is painted; a paint-only marker frame (the chip's fill alpha)
        // damages that node's bounds only, not the body; the full panel at rest paints nothing.
        let mut phase = |name: &str, scene: &Scene, within: Option<Rect>| -> usize {
            renderer.prepare(scene, scale).unwrap();
            let prepared = renderer.prepared_frame().unwrap();
            let regions = tracker
                .update(&prepared, scene.offset, scene.opacity, w, h)
                .unwrap();
            let bytes: usize = regions
                .iter()
                .map(|d| d.w as usize * d.h as usize * 4)
                .sum();
            if let Some(within) = within {
                let allowed = within.translated(32., 32.);
                for d in &regions {
                    assert!(
                        d.x as f32 >= ((allowed.x - 2.) * scale).floor()
                            && d.y as f32 >= ((allowed.y - 2.) * scale).floor()
                            && (d.x + d.w) as f32 <= ((allowed.x + allowed.w + 2.) * scale).ceil()
                            && (d.y + d.h) as f32 <= ((allowed.y + allowed.h + 2.) * scale).ceil(),
                        "{name}: damage {d:?} leaves {allowed:?}"
                    );
                }
            }
            println!("PEEK_PHASE_DAMAGE phase={name} bytes={bytes}");
            bytes
        };
        let peek = Rect::new(124., 0., 300., 160.);
        let mut scene = body_scene(peek);
        phase("peek-first", &scene, None);
        assert_eq!(
            phase("peek-rest", &scene, Some(Rect::new(0., 0., 0., 0.))),
            0
        );
        let chip = Rect::new(peek.x + 16., peek.y + 16., 80., 24.);
        for alpha in [128, 200, 255] {
            if let Primitive::Rounded { fill, .. } = &mut scene.primitives[2] {
                fill[3] = alpha;
            }
            let bytes = phase("peek-paint-only", &scene, Some(chip));
            assert!(
                bytes > 0 && bytes <= ((chip.w + 4.) * (chip.h + 4.) * scale * scale * 4.) as usize
            );
        }
        let full = body_scene(Rect::new(0., 0., 424., 520.));
        phase("panel-first", &full, None);
        assert_eq!(
            phase("panel-rest", &full, Some(Rect::new(0., 0., 0., 0.))),
            0
        );
    }

    /// B0628: the rasters a cache's store holds, at every scale.
    fn stored(cache: &TreeCache) -> usize {
        cache.stored.values().map(|store| store.len()).sum()
    }
    /// B0628: a page like the gallery's test pages: `lead` texts (each fourth after a tinted
    /// image), then `cards` cards (a shadow, a fill, a title and a switch knob). With no layers,
    /// card `i` has the same ids and content on every page with the same lead.
    fn switch_page(lead: usize, cards: usize) -> Scene {
        let mut page = scene();
        page.layers.clear();
        page.primitives.clear();
        page.width = 600.;
        page.bounds = Rect::new(0., 0., 600., 1400.);
        page.font_files = vec![
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        let text = |y: f32, text: String, size: f32| Primitive::Text {
            rect: Rect::new(36., y, 400., 24.),
            text,
            family: "IBM Plex Sans".into(),
            size,
            color: [230, 232, 240, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        };
        for i in 0..lead {
            let y = 8. + 28. * i as f32;
            if i % 4 == 0 {
                page.primitives.push(Primitive::Image {
                    opacity: 1.,
                    blur: 0.,
                    fit: crate::ImageFit::Fill,
                    clip_polygon: None,
                    bake_size: None,
                    radius: 0.,
                    tint: Some([40 * (i / 4 % 6) as u8, 160, 220, 255]),
                    rect: Rect::new(8., y + 2., 20., 20.),
                    path: "proof.png".into(),
                });
            }
            let size = 12. + (i % 3) as f32 * 2.;
            page.primitives
                .push(text(y, format!("Section {i}: kit gallery"), size));
        }
        let top = 16. + 28. * lead as f32;
        for i in 0..cards {
            let card = Rect::new(20., top + 60. * i as f32, 560., 48.);
            let shadow = Primitive::Shadow {
                rect: Rect::new(card.x - 24., card.y - 20., card.w + 48., card.h + 48.),
                radius: 12.,
                blur: 8.,
                spread: 0.,
                dy: 4.,
                alpha: 0.3,
            };
            let fill = Primitive::rounded(card, 12., [32, 36, 44, 255]);
            let title = text(card.y + 12., format!("Row {i} title"), 14.);
            let stop = [RED, [90, 96, 110, 255]][i % 2];
            let ramp = vec![layer(0.5, 0.5, 0.5, 0.5, stop, RED_CLEAR)];
            let knob = Primitive::Rounded {
                rect: Rect::new(card.x + 520., card.y + 14., 20., 20.),
                radius: 10.,
                fill: [0; 4],
                border: None,
                radial: Some(Arc::from(ramp)),
            };
            page.primitives.extend([shadow, fill, title, knob]);
        }
        page
    }
    /// B0628: the keys of the rasters a cache's frame draws.
    fn frame_keys(cache: &TreeCache) -> Vec<u64> {
        let items = &cache.frame.as_ref().unwrap().items;
        items
            .iter()
            .filter_map(|item| item.raster.as_ref())
            .map(|r| r.key)
            .collect()
    }
    /// B0628: what a raster draws and how it updates, but its pixels.
    fn raster_view(r: &Raster) -> impl PartialEq + std::fmt::Debug + use<> {
        let size = (r.pixels.width(), r.pixels.height());
        (size, r.origin, r.key, r.base_key, r.changed, r.stretch)
    }
    #[test]
    fn a_switch_back_reuses_the_rasters_an_earlier_page_drew() {
        // B0628: finish_frame keeps only the current frame's rasters, so A, B, A baked A twice.
        let (a, b) = (switch_page(3, 2), switch_page(0, 1));
        let (mut cache, mut plain) = (TreeCache::default(), TreeCache::default());
        cache.prepare(&a, 1.).unwrap();
        let first = cache.frame.clone().unwrap();
        let builds = cache.builds;
        cache.prepare(&b, 1.).unwrap();
        assert_eq!(cache.builds, builds, "B draws only rasters A drew");
        cache.prepare(&a, 1.).unwrap();
        assert_eq!(cache.builds, builds, "the return to A bakes nothing");
        let back = cache.frame.as_ref().unwrap();
        for (before, after) in first.items.iter().zip(&back.items) {
            if let (Some(before), Some(after)) = (&before.raster, &after.raster) {
                assert!(Arc::ptr_eq(&before.pixels, &after.pixels));
            }
        }
        for page in [&a, &b] {
            plain.prepare(page, 1.).unwrap();
            plain.stored.clear();
        }
        let builds = plain.builds;
        plain.prepare(&a, 1.).unwrap();
        assert!(plain.builds > builds, "without the store A bakes again");
    }
    #[test]
    fn after_an_idle_trim_the_store_is_empty_and_a_switch_builds_as_before() {
        // B0628: spec 0271's idle bytes stay as they were; only a warm switch gains.
        let (a, b) = (switch_page(3, 2), switch_page(0, 1));
        let (mut cache, mut plain) = (TreeCache::default(), TreeCache::default());
        for page in [&a, &b] {
            cache.prepare(page, 1.).unwrap();
            plain.prepare(page, 1.).unwrap();
            plain.stored.clear();
        }
        cache.trim_idle();
        plain.trim_idle();
        assert_eq!(stored(&cache), 0, "the trim empties the store");
        let builds = (cache.builds, plain.builds);
        cache.prepare(&a, 1.).unwrap();
        plain.prepare(&a, 1.).unwrap();
        assert!(cache.builds > builds.0);
        assert_eq!(cache.builds - builds.0, plain.builds - builds.1);
    }
    #[test]
    fn retain_scales_drops_the_stored_rasters_of_other_scales() {
        let page = switch_page(3, 2);
        let mut cache = TreeCache::default();
        for scale in [1., 2.] {
            cache.prepare(&page, scale).unwrap();
        }
        let holds = |cache: &TreeCache, scale: f32| {
            let store = cache.stored.get(&scale.to_bits());
            store.is_some_and(|store| !store.is_empty())
        };
        assert!(holds(&cache, 1.) && holds(&cache, 2.));
        cache.retain_scales(&[2.]);
        assert!(!holds(&cache, 1.), "scale 1's rasters left the store");
        assert!(holds(&cache, 2.));
    }
    #[test]
    fn a_failed_image_is_not_stored_and_a_switch_back_draws_it_again() {
        // B0545: its blank is keyed `!signature`, so a later prepare tries the file again.
        let mut a = switch_page(1, 0);
        a.primitives.push(Primitive::Image {
            opacity: 1.,
            blur: 0.,
            fit: crate::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
            rect: Rect::new(300., 8., 16., 16.),
            path: "b0628-missing/none.png".into(),
        });
        let b = switch_page(0, 1);
        let mut cache = TreeCache::default();
        cache.prepare(&a, 1.).unwrap();
        let items = &cache.frame.as_ref().unwrap().items;
        let failed = items.last().unwrap().raster.as_ref().unwrap().key;
        cache.prepare(&b, 1.).unwrap();
        let builds = cache.builds;
        cache.prepare(&a, 1.).unwrap();
        let store = &cache.stored[&1_f32.to_bits()];
        assert!(!store.contains_key(&!failed), "its blank is not stored");
        assert_eq!(cache.builds, builds + 1, "only it is drawn again");
    }
    #[test]
    fn the_store_keeps_to_its_cap_and_drops_the_oldest_touch_first() {
        // B0628: pages of eight distinct 128 px radial boxes (64 KiB each); two fill the 1 MiB cap.
        let page = |seed: u8| {
            let mut page = scene();
            page.layers.clear();
            page.primitives.clear();
            page.width = 1100.;
            page.bounds = Rect::new(0., 0., 1100., 140.);
            for i in 0..8u8 {
                let stop = [seed, 30 * i, 90, 255];
                let ramp = vec![layer(0.5, 0.5, 0.5, 0.5, stop, RED_CLEAR)];
                page.primitives.push(Primitive::Rounded {
                    rect: Rect::new(136. * f32::from(i), 0., 128., 128.),
                    radius: 0.,
                    fill: [0; 4],
                    border: None,
                    radial: Some(Arc::from(ramp)),
                });
            }
            page
        };
        let keys = |cache: &mut TreeCache, view: Scene| {
            cache.prepare(&view, 1.).unwrap();
            frame_keys(cache)
        };
        let mut cache = TreeCache::default();
        let (x, y) = (keys(&mut cache, page(1)), keys(&mut cache, page(2)));
        let raster = cache.frame.as_ref().unwrap().items[0]
            .raster
            .clone()
            .unwrap();
        assert_eq!(raster.pixels.data().len(), 65536);
        // X again: Y is now the oldest touch.
        assert_eq!(keys(&mut cache, page(1)), x);
        let builds = cache.builds;
        let z = keys(&mut cache, page(3));
        assert_eq!(cache.builds, builds + 8);
        let store = &cache.stored[&1_f32.to_bits()];
        assert!(store.bytes() <= STORE_LIMIT);
        assert!(y.iter().all(|k| !store.contains_key(k)), "Y went first");
        assert!(x.iter().chain(&z).all(|key| store.contains_key(key)));
        assert_eq!(store.bytes(), 16 * 65536, "charged for what it holds");
    }
    #[test]
    fn a_font_change_empties_the_store() {
        // B0628: a text key holds the font paths, not the files.
        let (a, mut b) = (switch_page(3, 0), switch_page(0, 1));
        let symbols = a.font_files[0].with_file_name("FixtureSymbols.ttf");
        b.font_files.push(symbols);
        let mut cache = TreeCache::default();
        cache.prepare(&a, 1.).unwrap();
        let a_keys = frame_keys(&cache);
        cache.prepare(&b, 1.).unwrap();
        let store = &cache.stored[&1_f32.to_bits()];
        assert!(a_keys.iter().all(|k| !store.contains_key(k)), "emptied");
        let builds = cache.builds;
        cache.prepare(&a, 1.).unwrap();
        assert!(cache.builds > builds, "A's fonts are another change");
    }
    /// B0628: rotations of four pages (2, 5 and 20 cards, and a main page with 24 more texts and
    /// six images) draw the same with the store as without it: every raster's pixels, origin,
    /// key, base key, damage and stretch, at scales 1 and 1.5, warm or idle-trimmed before each
    /// switch. Which cache prepares first alternates by round.
    fn store_rotation(rounds: usize) {
        let pages = [
            switch_page(0, 2),
            switch_page(0, 5),
            switch_page(0, 20),
            switch_page(24, 6),
        ];
        let started = std::time::Instant::now();
        for (scale, trim) in [(1., false), (1., true), (1.5, false), (1.5, true)] {
            let (mut store, mut plain) = (TreeCache::default(), TreeCache::default());
            let mut compared = 0;
            for round in 0..rounds {
                for (n, page) in pages.iter().enumerate() {
                    let at = format!("scale {scale} trim {trim} round {round} page {n}");
                    let built = store.builds;
                    for reference in [round % 2 == 0, round % 2 == 1] {
                        let cache = if reference { &mut plain } else { &mut store };
                        if trim {
                            cache.trim_idle();
                        }
                        if reference {
                            cache.stored.clear();
                        }
                        cache.prepare(page, scale).unwrap();
                    }
                    let a = store.frame.as_ref().unwrap();
                    let b = plain.frame.as_ref().unwrap();
                    assert_eq!((a.key, a.items.len()), (b.key, b.items.len()), "{at}");
                    for (x, y) in a.items.iter().zip(&b.items) {
                        assert_eq!(x.id, y.id, "{at}");
                        match (&x.raster, &y.raster) {
                            (Some(p), Some(q)) => {
                                assert!(p.pixels.data() == q.pixels.data(), "{at} {}", x.id);
                                assert_eq!(raster_view(p), raster_view(q), "{at} {}", x.id);
                                compared += 1;
                            }
                            (None, None) => {}
                            _ => panic!("{at} {}: raster presence differs", x.id),
                        }
                    }
                    if round > 0 && !trim {
                        assert_eq!(store.builds, built, "{at}: a warm switch bakes nothing");
                    }
                }
            }
            let cap = (STORE_LIMIT as f32 * scale * scale) as usize;
            assert!(store.stored.values().all(|lru| lru.bytes() <= cap));
            assert!(trim || plain.builds > store.builds);
            let bytes: usize = store.stored.values().map(|lru| lru.bytes()).sum();
            let (with, without) = (store.builds, plain.builds);
            let secs = started.elapsed().as_secs_f64();
            println!(
                "B0628 rotation scale={scale} trim={trim} rounds={rounds} rasters={compared} \
                 builds={with}/{without} stored={bytes}B secs={secs:.1}"
            );
        }
    }
    #[test]
    fn page_rotations_draw_the_same_with_the_store() {
        store_rotation(4);
    }
    /// The full 25 rounds; the quick check runs it optimised.
    #[test]
    #[ignore]
    fn page_rotations_draw_the_same_with_the_store_25_rounds() {
        store_rotation(25);
    }
}
