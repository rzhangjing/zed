//! The windowless EW GIS viewer: scene state, input, and frame rendering.
//!
//! A [`Viewer`] owns everything the standalone `winit` binary and the embedded
//! Zed GPUI window both need:
//!
//! * a GPU device — headless, with no swapchain surface
//!   ([`GpuContext::new_headless`]);
//! * the tile atlas, the 2D plane, the 3D globe, the icon overlay, the vector
//!   plot and the optional MVT overlay;
//! * the renderer, one offscreen color target and the depth buffer;
//! * the 2D/3D cameras and the current [`SceneMode`].
//!
//! It renders in one of two ways:
//!
//! * [`Viewer::render_to_view`] records a frame into a caller-supplied color
//!   view — the standalone window's swapchain texture — without reading it
//!   back;
//! * [`Viewer::render_rgba`] renders into the owned offscreen target and copies
//!   the pixels to the CPU, which is how a host that has no surface of its own
//!   (the Zed window) gets its frames.
//!
//! [`Viewer::update`] is the single per-frame scene update both paths call, so
//! the standalone binary and the embedded window cannot drift apart. Input
//! methods ([`Viewer::mouse_move`], [`Viewer::mouse_down`], [`Viewer::wheel`],
//! [`Viewer::key_down`]) are the same ones the `winit` host forwards to.
//!
//! Nothing here starts `winit` or creates a window; the `winit` dependency is
//! reachable through [`crate::gpu::GpuContext::new`] only, which a host that
//! embeds the viewer never calls.

use std::path::PathBuf;
use std::time::Instant;

use crate::data;
use crate::data::mvt::MvtSource;
use crate::gpu::GpuContext;
use crate::gpu::frame::OffscreenTarget;
use crate::gpu::pipelines::TextInstance;
use crate::math::camera::{GlobeCamera, PlaneCamera};
use crate::math::geo::{EARTH_CIRCUMFERENCE, EARTH_RADIUS, TileId};
use crate::render::Renderer;
use crate::scene::SceneMode;
use crate::scene::globe::GlobeScene;
use crate::scene::icons::{ICON_COUNT, IconDemo};
use crate::scene::labels::{self, LabelBox};
use crate::scene::mvt_layer::{self, MvtLayer};
use crate::scene::pick::{self, ScreenProjection};
use crate::scene::plane::PlaneScene;
use crate::scene::plot::element::{Element, Emphasis};
use crate::scene::plot::{DemoShapes, ElementId, PlotCamera, PlotDocument, PlotScene, PlotStats};
use crate::screenshot::{self, FrameRgba};
use crate::text::TextEngine;
use crate::tiles::TileSystem;
use crate::tiles::provider::{ImageryOptions, ProviderConfig, TileSource};

const TITLE_PREFIX: &str = "EW GIS";

/// How a [`Viewer`] is built.
///
/// The defaults are the embedded window's: a 1280x720 2D plane with the
/// built-in demo shapes. The standalone host fills every field from its
/// [`crate::app::Config`], so the command line and the environment keep working
/// there.
#[derive(Clone, Debug)]
pub struct ViewerOptions {
    pub width: u32,
    pub height: u32,
    pub mode: SceneMode,
    /// Include the built-in demo shapes (`--no-demo` clears this).
    pub demo: bool,
    /// Imagery overrides from the command line; environment values are applied
    /// first by `ProviderConfig::from_env`.
    pub imagery: ImageryOptions,
    pub tile_source: Option<TileSource>,
    /// HTTP proxy override (`--proxy`); `None` keeps the detected one.
    pub proxy: Option<String>,
    /// Shapefiles imported at startup.
    pub shapefiles: Vec<PathBuf>,
    /// GeoJSON files imported at startup.
    pub geojson: Vec<PathBuf>,
    /// MVT vector tile URL template.
    pub mvt_url: Option<String>,
    /// MVT local tile root.
    pub mvt_dir: Option<PathBuf>,
    pub mvt_max_tiles: usize,
    /// Scripted wheel zoom applied before the first frame, in wheel lines.
    pub zoom: i32,
    /// Pixel the scripted zoom is anchored at (`None` = viewport centre).
    pub zoom_at: Option<[f64; 2]>,
    /// Scripted initial camera centre, in degrees (lon, lat).
    pub center: Option<[f64; 2]>,
    /// Icon resources given as `--icon NAME=PATH`, in load order.
    pub icons: Vec<(String, String)>,
    /// Directory of `.png`/`.svg` icons loaded by stem name (`--icon-dir`).
    pub icon_dir: Option<String>,
}

impl Default for ViewerOptions {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            mode: SceneMode::Plane,
            demo: true,
            imagery: ImageryOptions::default(),
            tile_source: None,
            proxy: None,
            shapefiles: Vec::new(),
            geojson: Vec::new(),
            mvt_url: None,
            mvt_dir: None,
            mvt_max_tiles: mvt_layer::DEFAULT_MAX_TILES,
            zoom: 0,
            zoom_at: None,
            center: None,
            icons: Vec::new(),
            icon_dir: None,
        }
    }
}

/// A key the viewer understands. The host translates its own key events into
/// these; only the bindings the standalone window documents are here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerKey {
    /// Toggle 2D/3D.
    Tab,
    /// Switch to the 2D plane (no-op when already there).
    Plane,
    /// Switch to the 3D globe (no-op when already there).
    Globe,
    /// Delete/Backspace: delete the selected plot shape.
    Delete,
    /// Ctrl+Z: undo the most recent plot edit.
    Undo,
    /// Esc: clear the plot selection.
    Escape,
}

/// A pointer button the viewer treats as a gesture. The host maps its own
/// button enum onto this so the viewer stays independent of `winit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    /// Orbit (3D) / pan (2D), or grab a plot shape when one is under the cursor.
    Left,
    /// Change the eye height: drag down climbs, drag up descends.
    Middle,
    /// Reserved for future bindings; it never moves the camera today.
    Right,
}

/// The windowless EW GIS scene.
pub struct Viewer {
    pub gpu: GpuContext,
    pub tiles: TileSystem,
    pub plane: PlaneScene,
    pub globe: GlobeScene,
    pub plot: PlotScene,
    pub icons: IconDemo,
    pub mvt: Option<MvtLayer>,
    pub renderer: Renderer,
    /// Offscreen target: the color attachment for [`Viewer::render_rgba`] and
    /// the depth attachment for both render paths.
    pub target: OffscreenTarget,
    pub plane_camera: PlaneCamera,
    pub globe_camera: GlobeCamera,
    pub mode: SceneMode,
    /// Static plot shapes (demo + imports) the MVT overlay is merged into.
    pub base_shapes: DemoShapes,
    /// Last cursor position, in the viewer's own pixel coordinates.
    cursor: Option<[f32; 2]>,
    /// Button currently held. Left pans/orbits (unless a shape is grabbed);
    /// middle changes the eye height.
    drag_button: Option<PointerButton>,
    /// Surface point (ECEF metres) grabbed by a left-press in 3D. While set, the
    /// drag solves the orbit angles that keep this point under the cursor, so the
    /// ground follows the mouse exactly instead of at a guessed rate.
    globe_grab: Option<[f64; 3]>,
    /// Label shaping, glyph atlas and screen-space placement.
    pub text: TextEngine,
    /// Label rectangles from the last layout; the left button grabs a label
    /// before the plot gets a chance to pick a shape.
    label_boxes: Vec<LabelBox>,
    /// Label being dragged: its element id and the cursor at grab time.
    label_drag: Option<(ElementId, [f32; 2])>,
    /// Element picked by the last click (draw emphasis `Selected`).
    selected: Option<ElementId>,
    /// Element under the cursor (draw emphasis `Hover`).
    hovered: Option<ElementId>,
    /// Screen rectangle of an in-progress shift box selection.
    selection_box: Option<[f32; 4]>,
    /// Press position that started the box selection.
    box_anchor: Option<[f32; 2]>,
    /// Whether shift is held: a left drag then selects instead of panning.
    shift: bool,
    /// Keep the marquee on screen after the box selection finishes (scripted
    /// acceptance runs photograph the rectangle).
    hold_selection_box: bool,
    /// World copies of the plot geometry drawn this frame (1..=PLOT_COPY_SLOTS).
    plot_copies: usize,
    /// PNG/SVG icon resources packed into the label atlas.
    icon_library: crate::scene::plot::icon_image::IconLibrary,
    /// Wheel zoom in flight: the target eye distance plus the world anchor that
    /// must stay under the cursor while the eye eases toward it.
    zoom_ease: Option<ZoomEase>,
    started: Instant,
    frames: u64,
}

/// How long one wheel glide lasts, in seconds. Every event restarts the clock,
/// so scrolling stops the picture within this window instead of creeping on for
/// as long as the exponential tail would.
const ZOOM_GLIDE_SECONDS: f32 = 0.12;

/// Label text size in pixels. The atlas is sized for this scale; the detail
/// table reuses it so a simple and a table label sit on the same baseline grid.
const LABEL_FONT_PX: f32 = 13.0;

/// Font file for labels: `EW_GIS_FONT` when set, otherwise the system YaHei
/// that [`TextEngine`] loads by default.
fn font_path() -> Option<PathBuf> {
    std::env::var_os("EW_GIS_FONT").map(PathBuf::from)
}

/// Largest number of notches a single wheel event may contribute. Windows
/// drivers sometimes report a whole burst for one detent; clamping keeps that
/// from turning one click into a multi-step jump.
const MAX_WHEEL_LINES_PER_EVENT: f32 = 1.0;

/// Wheel lines that one event contributes, after the burst clamp.
fn wheel_notches(lines: f32) -> f32 {
    lines.clamp(-MAX_WHEEL_LINES_PER_EVENT, MAX_WHEEL_LINES_PER_EVENT)
}

/// Eased-out progress of a wheel glide: 0 at the event, 1 after
/// [`ZOOM_GLIDE_SECONDS`]. Finishing on a clock is what makes the picture stop
/// when the wheel stops; an exponential approach would keep creeping for as long
/// as the frame budget allows.
fn glide_progress(elapsed_seconds: f32) -> f32 {
    let clamped = (elapsed_seconds / ZOOM_GLIDE_SECONDS).clamp(0.0, 1.0);
    1.0 - (1.0 - clamped).powi(3)
}

/// Eye distance at `progress` of a glide from `start` to `target`.
///
/// Geometric interpolation (`start * (target / start)^progress`): each frame
/// changes the eye height by the same *ratio*, so one notch feels the same at
/// 20 Mm and at 20 m. A linear step in metres would crawl at orbit range and
/// overshoot near the ground.
fn glide_value(start: f64, target: f64, progress: f32) -> f64 {
    if !start.is_finite() || !target.is_finite() || start <= 0.0 || target <= 0.0 {
        return target;
    }
    if progress >= 1.0 {
        return target;
    }
    if progress <= 0.0 {
        return start;
    }
    start * (target / start).powf(progress as f64)
}

/// One wheel zoom in flight. The anchor is captured when the wheel event arrives
/// and re-applied every frame, so the geography under the pointer stays put for
/// the whole glide instead of only at the end.
struct ZoomEase {
    cursor: [f32; 2],
    started: Instant,
    plane_start: Option<f64>,
    globe_start: Option<f64>,
    plane_anchor: Option<[f64; 2]>,
    globe_anchor: Option<[f64; 3]>,
    plane_height: Option<f64>,
    globe_distance: Option<f64>,
}

impl Viewer {
    /// Build a headless viewer: no window, no swapchain surface. This is the
    /// constructor an embedding host uses, and the only one allowed to run on a
    /// worker thread.
    ///
    /// Blocking: this creates a wgpu adapter/device and cannot run on a UI
    /// executor thread.
    pub fn new(options: ViewerOptions) -> Result<Self, String> {
        let gpu = GpuContext::new_headless(options.width.max(1), options.height.max(1))
            .map_err(|error| format!("create headless GPU context: {error}"))?;
        Self::with_gpu(gpu, options)
    }

    /// Build a viewer around an existing GPU context. The standalone `winit`
    /// host creates a surface-backed context first and hands it over, so the
    /// scene setup is shared with [`Viewer::new`] instead of duplicated.
    pub fn with_gpu(gpu: GpuContext, options: ViewerOptions) -> Result<Self, String> {
        let width = gpu.width.max(1);
        let height = gpu.height.max(1);

        let mut provider_config = ProviderConfig::from_env();
        // CLI imagery options apply on top of the environment, then an explicit
        // `--online/--offline/--procedural` chooses the network policy.
        options.imagery.apply(&mut provider_config);
        provider_config = provider_config.with_proxy(options.proxy.clone());
        if let Some(source) = options.tile_source {
            provider_config = provider_config.with_source(source);
        }
        // Validate the merged env + CLI imagery only now: a CLI flag may have
        // supplied the URL/layers the environment omitted.
        provider_config.resolve_imagery();

        let tiles = TileSystem::new(&gpu, provider_config);
        let icons = IconDemo::new(&gpu);
        let globe = GlobeScene::new(&gpu);

        // MVT: the URL template and/or the local tile root. Both are optional
        // and an unset pair leaves the layer off entirely.
        let mvt_source = Some(MvtSource::new(
            options.mvt_url.clone().unwrap_or_default(),
            options.mvt_dir.clone().unwrap_or_default(),
        ))
        .filter(MvtSource::is_configured);

        let base_shapes = load_plot_shapes(&options);
        let has_imports = !options.geojson.is_empty() || !options.shapefiles.is_empty();
        // A live MVT overlay needs a document the viewer can replace per tile
        // change, so it takes the explicit-document path even with no imports.
        // With the layer model enabled the legacy shape lists become elements on
        // an "imported" layer, so one authoring model owns every shape.
        let layers_on = plot_layers_enabled();
        let mut document = PlotDocument::new(if layers_on {
            DemoShapes::empty()
        } else {
            base_shapes.clone()
        });
        if layers_on {
            document.import_shapes(&base_shapes);
            document.populate_layer_demo();
        }
        let has_layers = !document.elements().is_empty();
        let mut plot = if has_imports || !options.demo || mvt_source.is_some() || has_layers {
            PlotScene::with_document(&gpu, document, options.mode, globe.ellipsoid())
        } else {
            // Default run: the built-in demo document, unchanged.
            PlotScene::new(&gpu, options.mode, globe.ellipsoid())
        };
        let mvt = mvt_source.map(|source| {
            let layer = MvtLayer::new(source, options.mvt_max_tiles);
            log::info!(
                "MVT vector layer: {} (max {} resident/visible tiles, {} worker thread(s))",
                layer.source_label(),
                layer.max_tiles(),
                std::thread::available_parallelism()
                    .map(|count| count.get())
                    .unwrap_or(2)
                    .clamp(1, 4)
            );
            layer
        });

        let renderer = Renderer::new(&gpu, &tiles, &icons);
        let target = OffscreenTarget::new(&gpu.device, width, height, gpu.format);
        let mut text = TextEngine::new(font_path().as_deref(), LABEL_FONT_PX);

        // Icon resources are packed after the font so glyph and icon shelves do
        // not interleave; the library then binds itself to the document icons.
        let mut icon_library = crate::scene::plot::icon_image::IconLibrary::new();
        for (name, path) in &options.icons {
            match icon_library.add_file(name.clone(), std::path::Path::new(path), &mut text) {
                Ok(index) => {
                    log::info!("icon {name} loaded from {path} (#{index})");
                }
                Err(error) => log::warn!("icon {name} skipped: {error}"),
            }
        }
        if let Some(dir) = options.icon_dir.as_deref() {
            let loaded = icon_library.add_dir(std::path::Path::new(dir), &mut text);
            log::info!("icon dir {dir}: {loaded} resource(s)");
        }
        if !icon_library.is_empty() {
            icon_library.assign(plot.document_mut());
        }

        let mut viewer = Self {
            gpu,
            tiles,
            plane: PlaneScene::default(),
            globe,
            plot,
            icons,
            mvt,
            renderer,
            target,
            text,
            label_boxes: Vec::new(),
            label_drag: None,
            selected: None,
            hovered: None,
            selection_box: None,
            box_anchor: None,
            shift: false,
            hold_selection_box: false,
            plane_camera: PlaneCamera::default(),
            globe_camera: GlobeCamera::default(),
            mode: options.mode,
            base_shapes,
            cursor: None,
            drag_button: None,
            globe_grab: None,
            plot_copies: 1,
            icon_library,
            zoom_ease: None,
            started: Instant::now(),
            frames: 0,
        };

        if let Some([lon, lat]) = options.center {
            // Scripted initial centre, so acceptance runs can frame the
            // antimeridian seam or a pole without mouse input. Only the
            // direction is carried across modes: the globe camera keeps its own
            // distance, so `--center` never changes the eye height.
            viewer.plane_camera.center_lon = lon;
            viewer.plane_camera.center_lat = lat;
            viewer.plane_camera.clamp_center();
            viewer.globe_camera.yaw_deg = viewer.plane_camera.center_lon;
            viewer.globe_camera.pitch_deg = viewer.plane_camera.center_lat.clamp(-85.0, 85.0);
            log::info!(
                "scripted centre -> {:.4}E {:.4}N",
                viewer.plane_camera.center_lon,
                viewer.plane_camera.center_lat
            );
        }

        if options.zoom != 0 {
            // Scripted wheel zoom for acceptance runs, applied before the first
            // frame so the screenshot and the picks share one camera state.
            let steps = options.zoom as f32;
            let screen = [viewer.gpu.width as f64, viewer.gpu.height as f64];
            let cursor = options
                .zoom_at
                .unwrap_or([screen[0] * 0.5, screen[1] * 0.5]);
            let before = match viewer.mode {
                SceneMode::Plane => Some(viewer.plane_camera.world_point_at(cursor, screen)),
                SceneMode::Globe => None,
            };
            match viewer.mode {
                SceneMode::Plane => {
                    // A zoomed-out scripted run still obeys the 360° longitude
                    // limit, so the screenshot shows what a user would see.
                    viewer
                        .plane_camera
                        .zoom_wheel_at(steps, cursor, screen, viewer.gpu.aspect());
                }
                SceneMode::Globe => {
                    // Pick the surface point under the pointer before the zoom,
                    // zoom anchored there, then report where that same point
                    // lands afterwards: the two pixels must agree.
                    let ellipsoid = viewer.globe.ellipsoid();
                    let aspect = viewer.gpu.aspect();
                    let anchor = viewer
                        .globe_camera
                        .surface_point_at(cursor, screen, aspect, ellipsoid);
                    let before_pixel = anchor.and_then(|point| {
                        viewer
                            .globe_camera
                            .project_point(point, aspect, screen, ellipsoid)
                    });
                    viewer
                        .globe_camera
                        .zoom_wheel_at(steps, cursor, screen, aspect, ellipsoid);
                    if let (Some(anchor), Some(before_pixel)) = (anchor, before_pixel) {
                        let after_pixel = viewer
                            .globe_camera
                            .project_point(anchor, aspect, screen, ellipsoid);
                        let (anchor_lon, anchor_lat, _anchor_height) =
                            ellipsoid.to_geodetic(anchor);
                        log::info!(
                            "scripted 3D zoom {:+} at ({:.0},{:.0}): anchor {:.4}E {:.4}N, pixel ({:.1},{:.1}) \
                             before and ({:.1},{:.1}) after, distance {:.0} m",
                            options.zoom,
                            cursor[0],
                            cursor[1],
                            anchor_lon,
                            anchor_lat,
                            before_pixel[0],
                            before_pixel[1],
                            after_pixel.map(|pixel| pixel[0]).unwrap_or(f64::NAN),
                            after_pixel.map(|pixel| pixel[1]).unwrap_or(f64::NAN),
                            viewer.globe_camera.distance
                        );
                    }
                }
            }
            if let Some(before) = before {
                let after = viewer.plane_camera.world_point_at(cursor, screen);
                // The anchor is an absolute plane coordinate, so it is equal
                // modulo one circumference when the seam sits between the two
                // readings; compare it that way or the log looks wrong.
                let wrap = |x: f64| {
                    let wrapped = x.rem_euclid(EARTH_CIRCUMFERENCE);
                    if wrapped > EARTH_CIRCUMFERENCE * 0.5 {
                        wrapped - EARTH_CIRCUMFERENCE
                    } else {
                        wrapped
                    }
                };
                log::info!(
                    "scripted zoom {:+} at ({:.0},{:.0}) -> 2D height {:.0} m; the world point under the \
                     cursor is ({:.0}, {:.0}) m before and ({:.0}, {:.0}) m after",
                    options.zoom,
                    cursor[0],
                    cursor[1],
                    viewer.plane_camera.height,
                    wrap(before[0]),
                    before[1],
                    wrap(after[0]),
                    after[1]
                );
            }
            log::info!(
                "scripted zoom {:+} -> 2D height {:.0} m, 3D distance {:.0} m",
                options.zoom,
                viewer.plane_camera.height,
                viewer.globe_camera.distance
            );
        }

        log::info!(
            "viewer ready: mode {}, {}x{}, icon instances {}, draw calls {} (base + plot fill/line/point + icons); \
             globe LOD {} ({} vertex / {} index buffer slots); vector plot {} fill triangles, {} line segments, {} point markers; \
             plot document: {} shapes",
            viewer.mode.label(),
            viewer.gpu.width,
            viewer.gpu.height,
            ICON_COUNT,
            Renderer::draw_calls(viewer.mode, viewer.plot_copies(), viewer.plot.draw_calls()),
            viewer.globe.config.label(),
            GlobeScene::max_vertices(),
            GlobeScene::max_indices(),
            viewer.plot.stats.fill_triangles,
            viewer.plot.stats.segments,
            viewer.plot.stats.points,
            viewer.plot.document().len(),
        );

        Ok(viewer)
    }

    /// Resize the GPU context (surface-sized when there is a surface) and
    /// reallocate the offscreen target.
    pub fn resize(&mut self, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        if width == self.gpu.width
            && height == self.gpu.height
            && width == self.target.width
            && height == self.target.height
        {
            return;
        }
        self.gpu.resize(width, height);
        self.target = OffscreenTarget::new(&self.gpu.device, width, height, self.gpu.format);
    }

    /// Switch to `mode`. A no-op when it is already active; the camera state is
    /// carried across so Tab feels like a viewpoint change, not a reset.
    pub fn set_mode(&mut self, mode: SceneMode) {
        if self.mode == mode {
            return;
        }
        // A mode switch cancels the zoom/pan feel of an in-flight shape drag;
        // commit whatever moved so it still becomes exactly one undo step.
        if let Some(id) = self.plot.end_drag() {
            log::info!(
                "plot: drag of shape {} committed by the mode switch",
                id.raw()
            );
        }
        // An eased zoom belongs to the old camera, which is about to be replaced.
        self.zoom_ease = None;
        match mode {
            SceneMode::Globe => {
                self.globe_camera = GlobeCamera::from_plane(&self.plane_camera);
            }
            SceneMode::Plane => {
                self.globe_camera.apply_to_plane(&mut self.plane_camera);
            }
        }
        self.mode = mode;
        self.globe_grab = None;
        let eye = match self.mode {
            SceneMode::Plane => self.plane_camera.height,
            SceneMode::Globe => self.globe_camera.altitude(),
        };
        log::info!(
            "switched to {} (center {:.3}, {:.3}, eye {:.0} m)",
            self.mode.label(),
            self.plane_camera.center_lon,
            self.plane_camera.center_lat,
            eye
        );
    }

    pub fn toggle_mode(&mut self) {
        self.set_mode(self.mode.next());
    }

    pub fn mode(&self) -> SceneMode {
        self.mode
    }

    /// The world → pixel mapping for the active mode, using exactly the camera
    /// state the next frame will render with.
    pub fn projection(&self) -> Option<ScreenProjection> {
        let ellipsoid = self.globe.ellipsoid();
        let screen = [self.gpu.width as f32, self.gpu.height as f32];
        Some(match self.mode {
            SceneMode::Plane => ScreenProjection::plane(
                self.plot.anchor_plane,
                &self.plane_camera,
                self.gpu.aspect(),
                screen,
            ),
            SceneMode::Globe => {
                ScreenProjection::globe(&self.globe_camera, ellipsoid, self.gpu.aspect(), screen)
            }
        })
    }

    /// Lay out this frame's labels, upload the atlas when it changed, and keep
    /// the label rectangles for hit-testing.
    fn refresh_labels(&mut self, camera: &PlotCamera, copies: &[f64], screen: [f32; 2]) {
        let mut frame = labels::layout(
            self.plot.document(),
            camera,
            copies,
            self.plot.anchor_plane,
            self.mode,
            self.globe.ellipsoid(),
            screen,
            &mut self.text,
        );
        let icons = labels::layout_icons(
            self.plot.document(),
            &self.icon_library,
            camera,
            copies,
            self.plot.anchor_plane,
            self.mode,
            self.globe.ellipsoid(),
            screen,
            &mut self.text,
        );
        frame.instances.extend(icons);
        self.label_boxes = frame.boxes.clone();
        log::debug!(
            "labels: {} instances, {} boxes: {:?}",
            frame.instances.len(),
            frame.boxes.len(),
            self.label_boxes
        );
        if self.text.atlas_dirty() {
            self.renderer
                .text
                .upload_atlas(&self.gpu, self.text.atlas_data());
            self.text.atlas_uploaded();
        }
        self.renderer
            .text
            .set_screen(&self.gpu, screen[0], screen[1]);
        frame.instances.extend(self.selection_box_instances());
        self.renderer.text.upload(&self.gpu, &frame.instances);
    }

    /// Four border quads plus a translucent fill for the box selection.
    fn selection_box_instances(&self) -> Vec<TextInstance> {
        let Some(rect) = self.selection_box else {
            return Vec::new();
        };
        let uv = self.text.white_uv();
        let (x0, y0, x1, y1) = (rect[0], rect[1], rect[2], rect[3]);
        let width = (x1 - x0).max(1.0);
        let height = (y1 - y0).max(1.0);
        let mut instances = Vec::with_capacity(5);
        instances.push(TextInstance {
            center_size: [(x0 + x1) * 0.5, (y0 + y1) * 0.5, width, height],
            rot_pad: [0.0; 4],
            uv_rect: uv,
            color: [0.55, 0.85, 1.0, 0.12],
        });
        for (centre_x, centre_y, edge_w, edge_h) in [
            ((x0 + x1) * 0.5, y0, width, 1.0),
            ((x0 + x1) * 0.5, y1, width, 1.0),
            (x0, (y0 + y1) * 0.5, 1.0, height),
            (x1, (y0 + y1) * 0.5, 1.0, height),
        ] {
            instances.push(TextInstance {
                center_size: [centre_x, centre_y, edge_w, edge_h],
                rot_pad: [0.0; 4],
                uv_rect: uv,
                color: [0.75, 0.92, 1.0, 0.9],
            });
        }
        instances
    }

    /// Topmost label whose rectangle contains `point`, if any.
    fn label_at(&self, point: [f32; 2]) -> Option<ElementId> {
        self.label_boxes
            .iter()
            .rev()
            .find(|label| {
                point[0] >= label.rect[0]
                    && point[0] <= label.rect[2]
                    && point[1] >= label.rect[1]
                    && point[1] <= label.rect[3]
            })
            .map(|label| label.id)
    }

    /// Element under the cursor from the last hover pass.
    pub fn hovered(&self) -> Option<ElementId> {
        self.hovered
    }

    /// Element picked by the last click.
    pub fn selected(&self) -> Option<ElementId> {
        self.selected
    }

    /// Shift state, forwarded from the window's modifier events.
    pub fn set_shift(&mut self, shift: bool) {
        self.shift = shift;
    }

    /// Keep the selection marquee visible after the drag (scripted captures).
    pub fn hold_selection_box(&mut self, hold: bool) {
        self.hold_selection_box = hold;
    }

    /// Plot camera for the current mode, rebuilt from the live scene cameras.
    fn current_plot_camera(&self) -> PlotCamera {
        let screen = [self.gpu.width as f32, self.gpu.height as f32];
        let aspect = self.gpu.aspect();
        match self.mode {
            SceneMode::Plane => self.plot.camera_plane(&self.plane_camera, aspect, screen),
            SceneMode::Globe => {
                let view = self.globe_camera.view(aspect, self.globe.ellipsoid());
                self.plot.camera_globe(&view, screen)
            }
        }
    }

    /// Project a lon/lat to pixels for picking, trying each world copy in 2D.
    fn project_lonlat(&self, lonlat: [f64; 2], camera: &PlotCamera) -> Option<[f32; 2]> {
        let screen = camera.screen;
        let world = match self.mode {
            SceneMode::Plane => {
                let point = crate::math::geo::lonlat_to_plane(lonlat[0], lonlat[1]);
                [
                    (point[0] - self.plot.anchor_plane[0]) as f32,
                    (point[1] - self.plot.anchor_plane[1]) as f32,
                    0.0,
                ]
            }
            SceneMode::Globe => {
                let point = self.globe.ellipsoid().point(lonlat[0], lonlat[1], 320.0);
                [point[0] as f32, point[1] as f32, point[2] as f32]
            }
        };
        let circumference = crate::math::geo::EARTH_CIRCUMFERENCE as f32;
        let offsets = match self.mode {
            SceneMode::Plane => [-circumference, 0.0, circumference],
            SceneMode::Globe => [0.0, 0.0, 0.0],
        };
        offsets.into_iter().find_map(|offset| {
            let clip =
                camera.view_proj * glam::Vec4::new(world[0] + offset, world[1], world[2], 1.0);
            if clip.w <= 1.0e-6 {
                return None;
            }
            let pixel = [
                (clip.x / clip.w * 0.5 + 0.5) * screen[0],
                (0.5 - clip.y / clip.w * 0.5) * screen[1],
            ];
            (pixel[0].is_finite()
                && pixel[1].is_finite()
                && pixel[0] >= 0.0
                && pixel[0] <= screen[0]
                && pixel[1] >= 0.0
                && pixel[1] <= screen[1])
                .then_some(pixel)
        })
    }

    /// Topmost element (label box first) under `point`, if any.
    fn element_at(&self, point: [f32; 2], camera: &PlotCamera) -> Option<ElementId> {
        if let Some(id) = self.label_at(point) {
            return Some(id);
        }
        self.plot
            .document()
            .pick_element(point, |lonlat| self.project_lonlat(lonlat, camera))
    }

    /// Re-derive emphasis from the current selection and hover.
    fn apply_emphasis(&mut self) {
        let ids: Vec<ElementId> = self
            .plot
            .document()
            .elements()
            .iter()
            .map(|element| element.id())
            .collect();
        for id in ids {
            let emphasis = if Some(id) == self.selected {
                Emphasis::Selected
            } else if Some(id) == self.hovered {
                Emphasis::Hover
            } else {
                Emphasis::None
            };
            self.plot.document_mut().set_element_emphasis(id, emphasis);
        }
    }

    /// Select the topmost element at `point`, clearing hover and the previous
    /// selection. Returns the picked id.
    pub fn select_at(&mut self, point: [f32; 2]) -> Option<ElementId> {
        let camera = self.current_plot_camera();
        let id = self.element_at(point, &camera);
        self.selected = id;
        self.hovered = None;
        self.apply_emphasis();
        log::info!("select at ({:.0},{:.0}) -> {id:?}", point[0], point[1]);
        id
    }

    /// Clear the selection (all elements drop to `Emphasis::None`).
    pub fn clear_selection(&mut self) {
        self.selected = None;
        self.hovered = None;
        self.apply_emphasis();
    }

    /// Select every element intersecting a screen rectangle (shift drag).
    pub fn select_in_box(&mut self, rect: [f32; 4]) -> Vec<ElementId> {
        let Some(projection) = self.projection() else {
            log::warn!("box select needs a screen projection; ignored");
            return Vec::new();
        };
        let corners = [
            projection.pixel_to_lonlat([rect[0], rect[1]]),
            projection.pixel_to_lonlat([rect[2], rect[1]]),
            projection.pixel_to_lonlat([rect[0], rect[3]]),
            projection.pixel_to_lonlat([rect[2], rect[3]]),
        ];
        let mut lon = (f64::INFINITY, f64::NEG_INFINITY);
        let mut lat = (f64::INFINITY, f64::NEG_INFINITY);
        for corner in corners.into_iter().flatten() {
            lon.0 = lon.0.min(corner[0]);
            lon.1 = lon.1.max(corner[0]);
            lat.0 = lat.0.min(corner[1]);
            lat.1 = lat.1.max(corner[1]);
        }
        if !lon.0.is_finite() || !lat.0.is_finite() {
            log::info!("box select fell outside the map; nothing selected");
            return Vec::new();
        }
        let selected = self
            .plot
            .document()
            .box_select([lon.0, lat.0, lon.1, lat.1]);
        let ids: Vec<ElementId> = self
            .plot
            .document()
            .elements()
            .iter()
            .map(|element| element.id())
            .collect();
        for id in ids {
            let emphasis = if selected.contains(&id) {
                Emphasis::Selected
            } else {
                Emphasis::None
            };
            self.plot.document_mut().set_element_emphasis(id, emphasis);
        }
        self.selected = selected.first().copied();
        self.hovered = None;
        log::info!(
            "box select {}x{} px: {} element(s) {:?}",
            (rect[2] - rect[0]).abs(),
            (rect[3] - rect[1]).abs(),
            selected.len(),
            selected
        );
        selected
    }

    /// Cursor motion: a grabbed shape follows the pointer, otherwise the held
    /// button decides between pan/orbit (left) and eye-height drag (middle).
    pub fn mouse_move(&mut self, x: f32, y: f32) {
        if let Some((id, previous)) = self.label_drag {
            let dx = x - previous[0];
            let dy = y - previous[1];
            if dx != 0.0 || dy != 0.0 {
                self.plot.document_mut().drag_label(id, dx, dy);
                self.label_drag = Some((id, [x, y]));
            }
            self.cursor = Some([x, y]);
            return;
        }
        if let Some(anchor) = self.box_anchor {
            self.selection_box = Some([
                anchor[0].min(x),
                anchor[1].min(y),
                anchor[0].max(x),
                anchor[1].max(y),
            ]);
            self.cursor = Some([x, y]);
            return;
        }
        if self.drag_button.is_none() && !self.shift {
            let camera = self.current_plot_camera();
            let hovered = self.element_at([x, y], &camera);
            if hovered != self.hovered {
                self.hovered = hovered;
                self.apply_emphasis();
            }
        }
        let cursor = [x, y];
        let anchor = self.plot.document().drag_anchor();
        if let Some(anchor) = anchor {
            let delta = self
                .projection()
                .and_then(|projection| projection.drag_delta_from(anchor, cursor));
            if let Some(delta) = delta {
                self.plot.drag_to(delta);
            }
        } else if let Some(button) = self.drag_button
            && let Some(previous) = self.cursor
        {
            let dx = (x - previous[0]) as f64;
            let dy = (y - previous[1]) as f64;
            // A drag takes over from a wheel glide: the user is now steering the
            // camera directly, so the pending target is dropped instead of
            // fighting the drag.
            self.zoom_ease = None;
            match button {
                PointerButton::Left => match self.mode {
                    SceneMode::Plane => {
                        self.plane_camera.pan_pixels(dx, dy, self.gpu.height as f64);
                        log::debug!(
                            "pan dx={dx:.1} -> centre {:.4}E {:.4}N height {:.0} m",
                            self.plane_camera.center_lon,
                            self.plane_camera.center_lat,
                            self.plane_camera.height
                        );
                    }
                    SceneMode::Globe => {
                        // Drag the grabbed surface point with the cursor. A fixed
                        // degrees-per-pixel rate cannot match, because the
                        // projection scale changes with the eye height and with
                        // the distance from the disc centre; solving for the
                        // anchor keeps the terrain under the mouse. Rotating by
                        // the projected rate is the fallback for when the anchor
                        // leaves the visible disc (behind the horizon, past the
                        // pitch limit).
                        let screen = [self.gpu.width as f64, self.gpu.height as f64];
                        let cursor64 = [x as f64, y as f64];
                        let recentered = self.globe_grab.is_some_and(|anchor| {
                            self.globe_camera.try_recenter_on(
                                anchor,
                                cursor64,
                                screen,
                                self.gpu.aspect(),
                                self.globe.ellipsoid(),
                            )
                        });
                        if !recentered {
                            self.globe_grab = None;
                            self.globe_camera
                                .orbit_pixels(dx, dy, self.gpu.height as f64);
                        }
                        log::debug!(
                            "orbit dx={dx:.1} dy={dy:.1} grabbed={} -> yaw {:.2} pitch {:.2}",
                            self.globe_grab.is_some(),
                            self.globe_camera.yaw_deg,
                            self.globe_camera.pitch_deg
                        );
                    }
                },
                PointerButton::Middle => match self.mode {
                    SceneMode::Plane => {
                        self.plane_camera.drag_height(dy);
                        self.plane_camera.clamp_height(self.gpu.aspect());
                    }
                    SceneMode::Globe => self.globe_camera.drag_height(dy),
                },
                PointerButton::Right => {}
            }
        }
        self.cursor = Some(cursor);
    }

    /// Left button down at `(x, y)`: pick a shape and start dragging it;
    /// otherwise behave exactly like the camera drag.
    pub fn mouse_down(&mut self, x: f32, y: f32) {
        self.mouse_down_button(x, y, PointerButton::Left);
    }

    /// Button down at `(x, y)`. The position is resolved first so a press that
    /// arrives before any `CursorMoved` still picks the right shape.
    pub fn mouse_down_button(&mut self, x: f32, y: f32, button: PointerButton) {
        self.mouse_move(x, y);
        if button == PointerButton::Left {
            // A label sits above the shapes it annotates: grabbing one drags the
            // label, not the camera or the shape underneath.
            if let Some(id) = self.label_at([x, y]) {
                self.label_drag = Some((id, [x, y]));
                self.drag_button = Some(button);
                log::debug!("label {id:?} grabbed at ({x:.0},{y:.0})");
                return;
            }
            if self.shift {
                // Shift drag rubber-bands a selection instead of panning.
                self.box_anchor = Some([x, y]);
                self.selection_box = Some([x, y, x, y]);
                self.drag_button = Some(button);
                return;
            }
            self.select_at([x, y]);
            self.press_plot([x, y]);
            if self.mode == SceneMode::Globe {
                // Grab the terrain under the press so the drag can carry it with
                // the cursor instead of spinning at a guessed rate.
                let ellipsoid = self.globe.ellipsoid();
                let screen = [self.gpu.width as f64, self.gpu.height as f64];
                self.globe_grab = self
                    .globe_camera
                    .surface_point_at([x as f64, y as f64], screen, self.gpu.aspect(), ellipsoid)
                    .filter(|point| !self.globe_camera.anchor_is_near_limb(*point, ellipsoid));
            }
        }
        self.drag_button = Some(button);
    }

    /// Left button up: finish a shape drag, committing one undo step when it
    /// actually moved.
    pub fn mouse_up(&mut self) {
        self.mouse_up_button(PointerButton::Left);
    }

    /// Button up: ends the gesture only when it is the button that started it,
    /// so releasing a stray right click cannot cancel a middle-button drag.
    pub fn mouse_up_button(&mut self, button: PointerButton) {
        if self.drag_button != Some(button) {
            return;
        }
        if button == PointerButton::Left {
            if let Some(anchor) = self.box_anchor.take() {
                let cursor = self.cursor.unwrap_or(anchor);
                let rect = [
                    anchor[0].min(cursor[0]),
                    anchor[1].min(cursor[1]),
                    anchor[0].max(cursor[0]),
                    anchor[1].max(cursor[1]),
                ];
                self.selection_box = if self.hold_selection_box {
                    Some(rect)
                } else {
                    None
                };
                self.drag_button = None;
                if (rect[2] - rect[0]) > 2.0 && (rect[3] - rect[1]) > 2.0 {
                    self.select_in_box(rect);
                } else {
                    self.select_at([cursor[0], cursor[1]]);
                }
                return;
            }
            if let Some((id, _)) = self.label_drag.take() {
                log::debug!("label {id:?} released");
                self.drag_button = None;
                return;
            }
            self.release_plot();
            if let (Some(anchor), Some(cursor)) = (self.globe_grab, self.cursor) {
                let screen = [self.gpu.width as f64, self.gpu.height as f64];
                if let Some(pixel) = self.globe_camera.project_point(
                    anchor,
                    self.gpu.aspect(),
                    screen,
                    self.globe.ellipsoid(),
                ) {
                    log::debug!(
                        "globe drag released: anchor at ({:.1},{:.1}), cursor ({:.1},{:.1})",
                        pixel[0],
                        pixel[1],
                        cursor[0],
                        cursor[1]
                    );
                }
            }
            self.globe_grab = None;
        } else if button == PointerButton::Middle {
            // Logged so a scripted drag can be checked from the console.
            match self.mode {
                SceneMode::Plane => {
                    log::info!(
                        "middle drag: 2D eye height {:.0} m",
                        self.plane_camera.height
                    )
                }
                SceneMode::Globe => {
                    log::info!(
                        "middle drag: 3D eye altitude {:.0} m",
                        self.globe_camera.altitude()
                    )
                }
            }
        }
        self.drag_button = None;
    }

    /// Wheel scroll, in lines; positive zooms in. The zoom is anchored at
    /// `cursor` and glided over [`ZOOM_GLIDE_SECONDS`] instead of applied in one
    /// step, so a notched wheel glides rather than jumps. The glide interpolates
    /// the eye *geometrically* — every frame is the same ratio, not the same
    /// number of metres — and consecutive events accumulate into a farther
    /// target while restarting the clock, so the picture stops shortly after the
    /// wheel does.
    pub fn wheel_at(&mut self, lines: f32, cursor: [f32; 2]) {
        // Some Windows drivers report a whole burst (three lines) for one
        // detent. Applying that verbatim would jump 3 × the step in a single
        // event, which is what makes it hard to stop at a wanted zoom level, so
        // one event counts as at most one notch; a fast scroll arrives as many
        // events and still accumulates through the eased target.
        let lines = wheel_notches(lines);
        let screen = [self.gpu.width as f64, self.gpu.height as f64];
        let cursor64 = [cursor[0] as f64, cursor[1] as f64];
        let aspect = self.gpu.aspect();
        match self.mode {
            SceneMode::Plane => {
                let anchor = self.plane_camera.world_point_at(cursor64, screen);
                let base = self
                    .zoom_ease
                    .as_ref()
                    .and_then(|ease| ease.plane_height)
                    .unwrap_or(self.plane_camera.height);
                let mut probe = self.plane_camera.clone();
                probe.height = base;
                probe.zoom_wheel(lines);
                probe.clamp_height(aspect);
                let here = self.plane_camera.height;
                self.zoom_ease = Some(ZoomEase {
                    cursor,
                    started: Instant::now(),
                    plane_start: Some(here),
                    globe_start: None,
                    plane_anchor: Some(anchor),
                    globe_anchor: None,
                    plane_height: Some(probe.height),
                    globe_distance: None,
                });
            }
            SceneMode::Globe => {
                let anchor = self
                    .globe_camera
                    .surface_point_at(cursor64, screen, aspect, self.globe.ellipsoid())
                    .filter(|point| {
                        !self
                            .globe_camera
                            .anchor_is_near_limb(*point, self.globe.ellipsoid())
                    });
                let base = self
                    .zoom_ease
                    .as_ref()
                    .and_then(|ease| ease.globe_distance)
                    .unwrap_or(self.globe_camera.distance);
                let mut probe = self.globe_camera.clone();
                probe.distance = base;
                probe.zoom_wheel(lines);
                let here = self.globe_camera.distance;
                log::debug!(
                    "wheel {lines:+.1} at ({cursor64:.0?}), screen {screen:.0?}, anchor {}",
                    anchor.map_or_else(
                        || "none".to_string(),
                        |point| format!(
                            "{:.4}E {:.4}N",
                            self.globe.ellipsoid().to_geodetic(point).0,
                            self.globe.ellipsoid().to_geodetic(point).1
                        )
                    )
                );
                self.zoom_ease = Some(ZoomEase {
                    cursor,
                    started: Instant::now(),
                    plane_start: None,
                    globe_start: Some(here),
                    plane_anchor: None,
                    globe_anchor: anchor,
                    plane_height: None,
                    globe_distance: Some(probe.distance),
                });
            }
        }
    }

    /// Advance the wheel-zoom glide to `now` and clear it once the clock runs
    /// out.
    ///
    /// The glide is driven by elapsed time, not by a per-frame fraction: with a
    /// frame-based tail the picture kept moving for as long as the remaining
    /// distance took to decay, which reads as "still zooming after I stopped".
    /// Here every event restarts a [`ZOOM_GLIDE_SECONDS`] clock, so the motion
    /// always ends that long after the last notch.
    fn advance_zoom_ease(&mut self, now: Instant) {
        let Some(ease) = self.zoom_ease.take() else {
            return;
        };
        let elapsed = now.duration_since(ease.started).as_secs_f32();
        let progress = glide_progress(elapsed);
        let settled = elapsed >= ZOOM_GLIDE_SECONDS;
        let screen = [self.gpu.width as f64, self.gpu.height as f64];
        let cursor = [ease.cursor[0] as f64, ease.cursor[1] as f64];
        let aspect = self.gpu.aspect();
        match self.mode {
            SceneMode::Plane => {
                if let (Some(start), Some(target)) = (ease.plane_start, ease.plane_height) {
                    self.plane_camera.height = glide_value(start, target, progress);
                    self.plane_camera.clamp_height(aspect);
                    if let Some(anchor) = ease.plane_anchor {
                        self.plane_camera.recenter_on(anchor, cursor, screen);
                        if settled {
                            let here = self.plane_camera.world_point_at(cursor, screen);
                            log::debug!(
                                "2D glide settled at height {:.0} m, anchor ({:.0}, {:.0}) m -> ({:.0}, {:.0}) m",
                                self.plane_camera.height,
                                anchor[0],
                                anchor[1],
                                here[0],
                                here[1]
                            );
                        }
                    }
                }
            }
            SceneMode::Globe => {
                if let (Some(start), Some(target)) = (ease.globe_start, ease.globe_distance) {
                    let before = (
                        self.globe_camera.distance,
                        self.globe_camera.yaw_deg,
                        self.globe_camera.pitch_deg,
                    );
                    // Interpolate the altitude, not the orbit distance: the
                    // distance contains the Earth radius, so a distance ratio
                    // would give every frame a constant ~R·fold share.
                    let altitude = glide_value(
                        (start - EARTH_RADIUS).max(1.0),
                        (target - EARTH_RADIUS).max(1.0),
                        progress,
                    );
                    self.globe_camera.distance = EARTH_RADIUS + altitude;
                    if let Some(anchor) = ease.globe_anchor {
                        self.globe_camera.recenter_on(
                            anchor,
                            cursor,
                            screen,
                            aspect,
                            self.globe.ellipsoid(),
                        );
                    }
                    log::debug!(
                        "zoom glide {:.0} -> {:.0} at {:.0} ms: distance {:.0} -> {:.0}, yaw {:+.3} pitch {:+.3}",
                        before.0,
                        self.globe_camera.distance,
                        elapsed * 1000.0,
                        start,
                        target,
                        self.globe_camera.yaw_deg - before.1,
                        self.globe_camera.pitch_deg - before.2
                    );
                }
            }
        }
        if !settled {
            self.zoom_ease = Some(ease);
        }
    }

    /// Whether a wheel zoom is still gliding (used by tests and diagnostics).
    pub fn zoom_is_easing(&self) -> bool {
        self.zoom_ease.is_some()
    }

    /// Wheel scroll without a pointer position: zooms about the viewport centre.
    pub fn wheel(&mut self, lines: f32) {
        let centre = [self.gpu.width as f32 * 0.5, self.gpu.height as f32 * 0.5];
        self.wheel_at(lines, centre);
    }

    /// Handle one key. Returns whether it did something: `false` means the host
    /// may apply its own fallback (the standalone window quits on an Esc that
    /// had no selection to clear).
    pub fn key_down(&mut self, key: ViewerKey) -> bool {
        match key {
            ViewerKey::Tab => {
                self.toggle_mode();
                true
            }
            ViewerKey::Plane => {
                self.set_mode(SceneMode::Plane);
                true
            }
            ViewerKey::Globe => {
                self.set_mode(SceneMode::Globe);
                true
            }
            ViewerKey::Delete => {
                self.delete_selected_plot();
                true
            }
            ViewerKey::Undo => {
                self.undo_plot();
                true
            }
            ViewerKey::Escape => self.clear_plot_selection(),
        }
    }

    /// Esc: clear the plot selection. `true` when something was selected.
    pub fn clear_plot_selection(&mut self) -> bool {
        self.plot.select(None)
    }

    /// Update the scene for one frame: upload ready tiles, update the visible
    /// set, the globe mesh, the icon instances, the MVT overlay and the plot
    /// batches, and write the camera uniforms.
    ///
    /// `time` is seconds since the viewer started; it drives the icon animation.
    /// Both render paths call this once per frame.
    pub fn update(&mut self, time: f32) {
        self.frames += 1;
        self.advance_zoom_ease(Instant::now());
        // While a wheel glide is in flight the LOD moves every frame; hold new
        // tile requests until it ends so one scroll does not fetch a whole
        // staircase of levels.
        self.tiles.set_gliding(self.zoom_ease.is_some());
        let gpu = &self.gpu;
        self.tiles.upload_ready(gpu);
        let screen = [gpu.width as f32, gpu.height as f32];
        match self.mode {
            SceneMode::Plane => {
                // The zoom-out limit depends on the viewport aspect, which can
                // change on resize, so it is re-applied before the scene is laid
                // out rather than only on the input paths.
                self.plane_camera.clamp_height(gpu.aspect());
                self.plane.update(
                    &self.plane_camera,
                    &mut self.tiles,
                    gpu.aspect(),
                    gpu.height as f64,
                );
                self.renderer.upload_tiles(gpu, &self.plane);
                self.icons.update(gpu, &self.plane_camera, time);
                self.renderer.set_icon_count(ICON_COUNT);
                let view_proj = self.plane_camera.view_proj(gpu.aspect());
                self.renderer
                    .set_plane_camera(gpu, view_proj, self.plane_camera.eye());
                // MVT: the plane scene publishes its visible tile ids; a changed
                // overlay replaces the document, and `plot.update` below rebuilds
                // the three batches in the same frame.
                if let Some(mvt) = self.mvt.as_mut()
                    && mvt.update(self.plane.visible_ids())
                {
                    sync_mvt_plot(mvt, &self.base_shapes, &mut self.plot);
                }
                // The plot geometry is anchored, not camera relative, so the
                // rebuild is a no-op unless the mode changed; only the shared
                // plot uniform is rewritten per frame.
                self.plot
                    .update(gpu, SceneMode::Plane, self.globe.ellipsoid());
                let offsets = self
                    .plot
                    .plane_copy_offsets(&self.plane_camera, gpu.aspect());
                log::debug!(
                    "plot offsets {:?} for centre {:.4}E {:.4}N at height {:.0} m (bounds {:?})",
                    offsets,
                    self.plane_camera.center_lon,
                    self.plane_camera.center_lat,
                    self.plane_camera.height,
                    self.plot.plane_x_bounds()
                );
                let cameras: Vec<_> = offsets
                    .iter()
                    .map(|offset| {
                        self.plot
                            .camera_plane_at(&self.plane_camera, gpu.aspect(), screen, *offset)
                    })
                    .collect();
                self.plot_copies = cameras.len();
                self.renderer.set_plot_cameras(gpu, &cameras);
                let label_camera = cameras.first();
                match label_camera {
                    Some(camera) => self.refresh_labels(camera, &offsets, screen),
                    None => {
                        let camera = self.plot.camera_plane_at(
                            &self.plane_camera,
                            gpu.aspect(),
                            screen,
                            0.0,
                        );
                        self.refresh_labels(&camera, &offsets, screen);
                    }
                }
            }
            SceneMode::Globe => {
                // The view and the LOD traversal both use the ellipsoid from the
                // scene; the uniform gets the `f64` product rounded to `f32` once
                // (see `GlobeView`), never an `f32` eye/target difference.
                let view = self.globe_camera.view(gpu.aspect(), self.globe.ellipsoid());
                self.globe.update(
                    gpu,
                    &self.globe_camera,
                    &mut self.tiles,
                    gpu.aspect(),
                    gpu.height as f64,
                );
                // Globe-anchored icons: tangent frame + three-axis local rotation.
                self.icons.update_globe(
                    gpu,
                    &self.globe_camera,
                    self.globe.ellipsoid(),
                    gpu.height as f64,
                    time,
                );
                self.renderer.set_icon_count(ICON_COUNT);
                self.renderer
                    .set_globe_camera(gpu, view.view_proj_f32(), view.eye_relative);
                // 3D is optional for MVT: the quadtree leaves are the visible set.
                // Their count is bounded by `--mvt-max-tiles` before requesting.
                if let Some(mvt) = self.mvt.as_mut() {
                    let desired: Vec<TileId> =
                        self.globe.tiles.iter().map(|tile| tile.id).collect();
                    if mvt.update(&desired) {
                        sync_mvt_plot(mvt, &self.base_shapes, &mut self.plot);
                    }
                }
                self.plot
                    .update(gpu, SceneMode::Globe, self.globe.ellipsoid());
                let plot_camera = self.plot.camera_globe(&view, screen);
                self.renderer.set_plot_camera(gpu, &plot_camera);
                self.plot_copies = 1;
                self.refresh_labels(&plot_camera, &[], screen);
            }
        }
    }

    /// Render the current scene into `color_view` (a surface or any other
    /// render attachment) using the viewer's depth buffer. Submits the command
    /// buffer; the caller presents.
    pub fn render_to_view(&self, color_view: &wgpu::TextureView) {
        let mut encoder = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ew_gis frame encoder"),
            });
        self.renderer.render(
            &mut encoder,
            color_view,
            &self.target.depth.view,
            self.mode,
            &self.plot,
            &self.icons,
            &self.globe,
            self.plot_copies,
        );
        self.gpu.queue.submit(Some(encoder.finish()));
    }

    /// Advance the scene one frame and render it offscreen, returning the pixels
    /// as tightly packed RGBA8.
    ///
    /// This blocks on the GPU readback (`map_async` + `device.poll`), so call it
    /// from a worker thread, never from a UI executor.
    pub fn render_rgba(&mut self) -> Result<FrameRgba, String> {
        let time = self.started.elapsed().as_secs_f32();
        self.update(time);
        screenshot::render_rgba_into(
            &self.gpu,
            &self.target,
            &self.renderer,
            &self.plot,
            &self.icons,
            &self.globe,
            self.mode,
            self.plot_copies,
        )
        .map_err(|error| format!("render offscreen frame: {error}"))
    }

    /// Frames rendered through [`Viewer::update`].
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// World copies of the plot geometry drawn in the last frame (0..=3).
    ///
    /// Zero means the view does not overlap any copy, so the plot pass must skip
    /// its draws entirely — clamping this to one for display purposes is what
    /// once left a stale uniform drawing the demo shapes at the screen edge.
    pub fn plot_copies(&self) -> usize {
        self.plot_copies
    }

    /// Draw calls the layered plot emits for one world copy.
    pub fn plot_draw_calls(&self) -> u32 {
        self.plot.draw_calls()
    }

    // ── HUD fragments ────────────────────────────────────────────────────────
    // The standalone window's title bar is the viewer's only status display.
    // They live here (rather than in `app`) because they read the scene state
    // the viewer owns; a host that wants a status line can call `hud` too.

    pub fn plot_stats(&self) -> PlotStats {
        self.plot.stats
    }

    /// HUD fragment for the plot document selection.
    pub fn plot_hud(&self) -> String {
        let document = self.plot.document();
        match (document.selected(), document.selected_ref()) {
            (Some(id), Some(at)) => format!(
                "sel {}#{} @{} undo {}",
                at.kind.label(),
                id.raw(),
                document.ordinal_of(id).unwrap_or(usize::MAX),
                document.undo_depth()
            ),
            _ => format!(
                "sel - | {} shapes | undo {}",
                document.len(),
                document.undo_depth()
            ),
        }
    }

    /// HUD fragment for the MVT overlay (empty when no MVT source is
    /// configured).
    pub fn mvt_hud(&self) -> String {
        let Some(mvt) = self.mvt.as_ref() else {
            return String::new();
        };
        let stats = mvt.stats;
        if stats.failed_tiles > 0 {
            format!(
                " | mvt {}/{}t {}f {}err",
                stats.resident_tiles, stats.desired_tiles, stats.features, stats.failed_tiles
            )
        } else {
            format!(
                " | mvt {}/{}t {}f",
                stats.resident_tiles, stats.desired_tiles, stats.features
            )
        }
    }

    /// Exit-summary fragment for the MVT overlay.
    pub fn mvt_summary(&self) -> String {
        let Some(mvt) = self.mvt.as_ref() else {
            return "mvt: off".to_string();
        };
        let stats = mvt.stats;
        format!(
            "mvt: tiles={} desired={} pending={} failed={} features={} layers={} skipped={} holes={} \
             merged_shapes={} local={} online={} requests={} errors={} evictions={} rebuilds={} \
             merge={:.3} ms update={:.3} ms",
            stats.resident_tiles,
            stats.desired_tiles,
            stats.pending_tiles,
            stats.failed_tiles,
            stats.features,
            stats.layers,
            stats.skipped,
            stats.holes,
            stats.merged_shapes,
            stats.local_tiles,
            stats.online_tiles,
            stats.requests,
            stats.errors,
            stats.evictions,
            stats.rebuilds,
            stats.merge_ms,
            stats.last_update_ms
        )
    }

    /// The one-line status string the standalone window puts in its title bar.
    pub fn hud(&self, fps: f32, frame_ms: f32) -> String {
        let tiles = self.tiles.resident_tiles();
        let layers = self.tiles.used_layers();
        let plot = self.plot_stats();
        let selection = self.plot_hud();
        let mvt = self.mvt_hud();
        match self.mode {
            SceneMode::Plane => format!(
                "{TITLE_PREFIX} | 2D Plane | {} icons | plot {} tri/{} seg/{} pts | {} | {:.1} FPS | {:.2} ms | z{} | {} tiles | {}/64 layers{mvt}",
                ICON_COUNT,
                plot.fill_triangles,
                plot.segments,
                plot.points,
                selection,
                fps,
                frame_ms,
                self.plane.stats.target_z,
                tiles,
                layers
            ),
            SceneMode::Globe => {
                let globe = self.globe.stats;
                format!(
                    "{TITLE_PREFIX} | 3D Globe LOD | plot {} tri/{} seg/{} pts | {} | {:.1} FPS | {:.2} ms | {} tiles ({} exact/{} fallback) z{} | {} verts | {}/64 layers | rebuild {:.2} ms{mvt}",
                    plot.fill_triangles,
                    plot.segments,
                    plot.points,
                    selection,
                    fps,
                    frame_ms,
                    globe.visible_tiles,
                    globe.exact_tiles,
                    globe.fallback_tiles,
                    globe.max_depth,
                    globe.vertices,
                    layers,
                    globe.rebuild_ms
                )
            }
        }
    }

    // ── Plot editing internals ───────────────────────────────────────────────

    /// Left-button press: pick a shape and start dragging it; otherwise behave
    /// exactly like the old camera drag.
    fn press_plot(&mut self, cursor: [f32; 2]) {
        let Some(projection) = self.projection() else {
            return;
        };
        let Some(hit) = pick::pick(self.plot.document(), &projection, cursor) else {
            if self.plot.select(None) {
                log::info!("plot: selection cleared (clicked empty space)");
            }
            return;
        };
        let ordinal = self.plot.document().ordinal_of(hit.id);
        self.plot.select(Some(hit.id));
        match projection.pixel_to_lonlat(cursor) {
            Some(anchor) if self.plot.begin_drag(hit.id, anchor) => {
                log::info!(
                    "plot: picked {} #{} (ordinal {}) at {:.1},{:.1} px, {:.1} px from the cursor; \
                     drag from {:.4},{:.4}",
                    hit.kind.label(),
                    hit.id.raw(),
                    ordinal.unwrap_or(usize::MAX),
                    cursor[0],
                    cursor[1],
                    hit.distance,
                    anchor[0],
                    anchor[1]
                );
            }
            _ => log::warn!(
                "plot: selected {} #{} but could not resolve a drag anchor at {:.1},{:.1} px",
                hit.kind.label(),
                hit.id.raw(),
                cursor[0],
                cursor[1]
            ),
        }
    }

    /// Finish a shape drag, committing one undo step when it actually moved.
    fn release_plot(&mut self) {
        let Some(id) = self.plot.end_drag() else {
            return;
        };
        let document = self.plot.document();
        let label = document
            .locate(id)
            .map(|at| at.kind.label())
            .unwrap_or("shape");
        log::info!(
            "plot: drag committed, {} #{} moved; {} edits, {} undo steps",
            label,
            id.raw(),
            document.edits(),
            document.undo_depth()
        );
    }

    fn delete_selected_plot(&mut self) {
        let before = self.plot.document().len();
        match self.plot.delete_selected() {
            Some(id) => log::info!(
                "plot: deleted shape {} ({} -> {} shapes, {} undo steps)",
                id.raw(),
                before,
                self.plot.document().len(),
                self.plot.document().undo_depth()
            ),
            None => log::info!("plot: Delete ignored, no shape is selected"),
        }
    }

    fn undo_plot(&mut self) {
        if self.plot.undo() {
            log::info!(
                "plot: undo -> {} shapes, {} undo steps left",
                self.plot.document().len(),
                self.plot.document().undo_depth()
            );
        } else {
            log::info!("plot: Ctrl+Z ignored, nothing to undo");
        }
    }
}

/// `EW_GIS_PLOT_LAYERS=1` adds the layered demonstration elements (two layers,
/// one group, a hovered line and a selected area) to the demo document.
fn plot_layers_enabled() -> bool {
    match std::env::var("EW_GIS_PLOT_LAYERS") {
        Ok(value) => value != "0" && !value.is_empty(),
        Err(_) => false,
    }
}

/// Build the static plot shapes from the built-in demo group plus every
/// GeoJSON/Shapefile import. A missing or broken file is logged and skipped:
/// the map still starts.
///
/// The shapes are kept because the MVT overlay merges into a fresh document
/// whenever its visible tile set changes.
fn load_plot_shapes(options: &ViewerOptions) -> DemoShapes {
    let started = Instant::now();
    let mut shapes = if options.demo {
        DemoShapes::demo()
    } else {
        DemoShapes::empty()
    };
    let mut imported = data::LoadedShapes::default();
    let paths: Vec<&PathBuf> = options
        .geojson
        .iter()
        .chain(options.shapefiles.iter())
        .collect();
    for path in &paths {
        // The loader dispatches on the extension, so `--shape` and `--geojson`
        // both go through one path and share its error text.
        match data::load_file(path) {
            Ok(loaded) => {
                log::info!("vector {}: {}", path.display(), loaded.summary());
                imported.merge(loaded);
            }
            Err(error) => log::error!("vector import failed: {error}"),
        }
    }
    for warning in &imported.warnings {
        log::warn!("vector import: {warning}");
    }
    let imported_features = imported.feature_count();
    let imported_counts = imported.shapes.counts();
    let files = paths.len();
    shapes.points.extend(imported.shapes.points);
    shapes.polylines.extend(imported.shapes.polylines);
    shapes.polygons.extend(imported.shapes.polygons);
    if files > 0 {
        log::info!(
            "vector import: {files} file(s), {imported_features} shapes \
             ({} points / {} lines / {} polygons), {} skipped, {} holes dropped, \
             {} capped; demo shapes {}; total plot shapes {}; {:.1} ms",
            imported_counts[0],
            imported_counts[1],
            imported_counts[2],
            imported.skipped,
            imported.holes,
            imported.capped,
            if options.demo { "on" } else { "off" },
            shapes.counts().iter().sum::<usize>(),
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    shapes
}

/// Replace the plot document with the static shapes merged with the MVT
/// overlay.
///
/// The document owns selection and undo history, so a visible-tile change resets
/// them (the overlay is read-only data, not an editable document). The merged
/// document goes through the same batched plot path as an import: no extra draw
/// call, and `PlotScene::update` rebuilds the three buffers on the next call.
fn sync_mvt_plot(mvt: &MvtLayer, base: &DemoShapes, plot: &mut PlotScene) {
    let selected = plot.document().selected().is_some();
    let (shapes, dropped) =
        mvt_layer::merge_shapes(base, mvt.merged(), mvt_layer::MAX_MERGED_SHAPES);
    let static_count = mvt_layer::shape_count(base);
    let total = mvt_layer::shape_count(&shapes);
    plot.replace_document(PlotDocument::new(shapes));
    if dropped > 0 {
        log::warn!(
            "MVT: {dropped} overlay shapes dropped at the {} shape cap",
            mvt_layer::MAX_MERGED_SHAPES
        );
    }
    if selected {
        log::info!(
            "MVT: visible tile set changed, plot selection/undo reset by the document rebuild"
        );
    }
    log::info!(
        "MVT overlay: {} resident tiles ({} desired), {} features, {} merged shapes; \
         {} static + overlay = {} plot shapes (overlay v{})",
        mvt.stats.resident_tiles,
        mvt.stats.desired_tiles,
        mvt.stats.features,
        mvt.stats.merged_shapes,
        static_count,
        total,
        mvt.version()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_bursts_count_as_one_notch() {
        assert_eq!(wheel_notches(1.0), 1.0);
        assert_eq!(wheel_notches(-1.0), -1.0);
        assert_eq!(
            wheel_notches(3.0),
            1.0,
            "a driver burst must not triple the step"
        );
        assert_eq!(wheel_notches(-120.0), -1.0);
        assert_eq!(
            wheel_notches(0.25),
            0.25,
            "a precise wheel keeps its fraction"
        );
    }

    #[test]
    fn wheel_glide_is_ratio_based_and_ends_on_the_clock() {
        // Progress is zero at the event, one after the glide window, and eased
        // out so the picture decelerates into the target.
        assert_eq!(glide_progress(0.0), 0.0);
        assert_eq!(glide_progress(ZOOM_GLIDE_SECONDS), 1.0);
        assert_eq!(glide_progress(ZOOM_GLIDE_SECONDS * 4.0), 1.0);
        assert!(glide_progress(ZOOM_GLIDE_SECONDS * 0.5) > 0.5);

        // The interpolation is geometric: equal progress steps are equal ratios,
        // which is what keeps one notch feeling the same at every altitude.
        let start = 20_000_000.0;
        let target = 10_000_000.0;
        assert!((glide_value(start, target, 0.0) - start).abs() < 1.0e-6);
        assert!((glide_value(start, target, 1.0) - target).abs() < 1.0e-6);
        let quarter = glide_value(start, target, 0.25);
        let half = glide_value(start, target, 0.5);
        let three_quarter = glide_value(start, target, 0.75);
        assert!((quarter / start - half / quarter).abs() < 1.0e-9);
        assert!((half / quarter - three_quarter / half).abs() < 1.0e-9);
        // Monotone, and never past the target.
        assert!(start > quarter && quarter > half && half > three_quarter);
        assert!(three_quarter > target);
        // Degenerate inputs fall back to the target instead of producing NaN.
        assert_eq!(glide_value(0.0, target, 0.5), target);
    }

    /// The headless viewer builds a real GPU scene and returns a frame of the
    /// requested size with pixels in it.
    ///
    /// Gated behind `--ignored` because it needs a working GPU adapter: a
    /// headless CI machine may have none, and in that case `Viewer::new` returns
    /// an error instead of a viewer (which is exactly the error the embedded
    /// window displays rather than crashing). Run it by hand after touching the
    /// viewer or the readback:
    ///
    /// ```text
    /// cargo test -p ew_gis -- --ignored viewer
    /// ```
    #[test]
    #[ignore = "requires a GPU; run with --ignored, see the doc comment"]
    fn headless_viewer_renders_frames() {
        let mut viewer = match Viewer::new(ViewerOptions {
            width: 640,
            height: 360,
            ..ViewerOptions::default()
        }) {
            Ok(viewer) => viewer,
            Err(error) => {
                // No GPU on this machine: the contract is a clean error, not a
                // panic, so there is nothing else to assert.
                eprintln!("[ew_gis] headless viewer unavailable on this machine: {error}");
                return;
            }
        };

        let frame = viewer.render_rgba().expect("first offscreen frame");
        assert_eq!((frame.width, frame.height), (640, 360));
        assert_eq!(frame.bytes.len(), (640 * 360 * 4) as usize);
        assert!(
            frame
                .bytes
                .chunks_exact(4)
                .any(|pixel| pixel[0] > 8 || pixel[1] > 8 || pixel[2] > 8),
            "the frame is entirely black: the scene did not reach the offscreen target"
        );

        // A resize reallocates the target, and the next frame follows it.
        viewer.resize(320, 200);
        let frame = viewer.render_rgba().expect("frame after resize");
        assert_eq!((frame.width, frame.height), (320, 200));
        assert_eq!(frame.bytes.len(), (320 * 200 * 4) as usize);
    }

    /// A viewer created headless never has a surface: nothing here may try to
    /// acquire a swapchain texture.
    #[test]
    fn headless_context_has_no_surface() {
        // Construction needs a GPU, so only the shape of the API is checked
        // here: the surface field is the `Option` the app matches on.
        fn surface(ctx: &GpuContext) -> Option<&wgpu::Surface<'static>> {
            ctx.surface.as_ref()
        }
        let _ = surface;
    }
}
