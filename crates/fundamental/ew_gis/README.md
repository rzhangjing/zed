# ew_gis — native wgpu 3D globe + 3D-plane 2D map

A from-scratch GIS renderer built directly on **wgpu 29** and **winit 0.30** — no Bevy,
no egui, no ECS. It is the first milestone of the new EW GIS: 2D and 3D map display
with an architecture designed for very large plotting workloads and three-axis
rotated icons.

## What is implemented

| Area | Details |
| --- | --- |
| 3D globe | WGS84 ellipsoid, WebMercator imagery tiles, quadtree LOD (screen-space error), frustum + horizon culling, skirts, polar cap; one merged indexed draw; evenly lit surface (no day/night terminator); orbit (left drag grabs the ground under the pointer) plus eye-altitude drag (middle drag) |
| 2D map | Plate Carrée plane rendered as a **3D scene** (perspective camera, z = 0 plane), instanced tile quads, one draw; `Tab` switches 2D↔3D preserving center/zoom; panning left/right is unlimited (the centre wraps at ±180°) while crossing the antimeridian draws **only the world copies the viewport overlaps**, so east-of-180 content (and west-of-−180 content) stays visible; latitude is clamped so the visible span ends exactly at ±90°; wheel zoom keeps the point under the pointer fixed; zooming out stops when one world (360° of longitude) fills the viewport |
| Tiles | Imagery providers `xyz` / `tms` / `wms` / `arcgis` / `single`, then local directory, then procedural fallback; 512² RGBA8 `texture_2d_array` with 64 layers (1 world base + 63 LRU); async fetch/decode workers; ≤4 uploads/frame |
| Vector import | Shapefile (`.shp`) and GeoJSON → the existing batched plot pipeline (points, polylines, polygon fills); one shared palette; startup import with skipped/hole counters |
| Icons | 1024 instanced textured quads with per-instance quaternion (`T·R·S`), three-axis rotation demo; drawn on the 2D plane and on the WGS84 surface with a tangent frame, one draw each |
| Vector plotting | Batched points (SDF discs), polylines (screen-space ribbons), polygon fills, circles and sectors on both 2D and 3D; 3 draws total, geometry rebuilt only when the mode/ellipsoid changes or the document is edited |
| Vector tiles | MVT (`.mvt`) tiles from HTTP templates or local directories, decoded with geozero, merged into the same plot batches; visible 2D tiles / 3D LOD leaves drive loading, with LRU eviction and a 50k-shape cap |
| Plot editing | `PlotDocument` with stable per-shape ids, selection highlight, click/drag to select and move, `Delete`/`Backspace`, `Ctrl+Z` undo (whole-document snapshots, depth 64); CPU screen-space picking, no GPU readback |
| Screenshot | `EW_GIS_SCREENSHOT=<path>` renders offscreen and writes a PNG |
| HUD | Window title: mode, icon count, plot selection, FPS, frame time, tile stats |
| Zed host | `Help > ew-gis` embeds the renderer in a GPUI window (or `ZED_EW_GIS_OPEN=1` at startup): a render thread owns a headless viewer and the window presents its readback frames as `RenderImage`s; no separate `ew_gis.exe` process |

## Run

```powershell
# default 2D plane, 1024 rotating icons
cargo run -p ew_gis

# 3D globe
cargo run -p ew_gis -- --mode 3d

# offscreen screenshot (waits for visible tiles)
$env:EW_GIS_SCREENSHOT='target\ew-gis-3d.png'
cargo run -p ew_gis -- --frames 30 --mode 3d

# from Zed: Help > ew-gis opens the viewer in a GPUI window of the editor process
# (ZED_EW_GIS_OPEN=1 opens it at startup instead of clicking the menu)
$env:ZED_EW_GIS_OPEN='1'
```

### Controls

| Input | 2D | 3D |
| --- | --- | --- |
| Left drag (empty space) | Pan | Orbit, carrying the terrain under the pointer (yaw/pitch) |
| Middle drag | Eye height (drag down = zoom out) | Eye altitude (drag down = climb) |
| Left click on a plot shape | Select + start dragging that shape | Select + start dragging that shape |
| Left click on an element label | Grab the label (drag moves it, leader follows) | Same |
| Click an element, then hover another | Selected stays bright, hovered thickens | Same |
| `Shift` + left drag | Box select every element the rectangle touches | Same |
| Left drag after a shape is grabbed | Move the shape | Move the shape |
| `Delete` / `Backspace` | Delete the selected shape | Delete the selected shape |
| `Ctrl+Z` | Undo the last edit (drag or delete) | Undo the last edit |
| `Esc` | Clear the selection (press again to quit) | Clear the selection (again to quit) |
| Wheel | Zoom (camera height), anchored at the pointer; one notch is ~8% and glides over 0.12 s | Zoom (orbit altitude), anchored at the surface point under the pointer; one notch is 8.6% of the altitude and glides over 0.12 s, so the motion stops with the wheel |
| `Tab` | Switch to 3D | Switch to 2D |

Picking is CPU screen-space: layers are tried in the order **point > polyline >
polygon > sector**, and inside a layer the nearest shape wins. A point is picked
within `max(size_px / 2, 7 px)`, a line within `width_px / 2 + 5 px`, an area when
the cursor is inside its projected outer ring or within `width_px / 2 + 5 px` of
its edge. On the globe, shapes on the far side of the Earth are skipped by the
same horizon test the LOD uses.

### Antimeridian and latitude limits

The 2D camera centre wraps into −180°..180° instead of being clamped, so panning
left or right never stops: crossing the seam keeps the same drag rate and the view
slides on into the neighbouring world. The *view* may therefore extend past the
seam: the tile scan runs in unwrapped tile-column space and looks the atlas up
with `x.rem_euclid(n)`, so only the copies the viewport actually overlaps are
drawn — never a repeated strip. Plot geometry, imported vectors, MVT features and
the icon grid use the shortest longitude delta (`nearest_lon`) and are tessellated
against a circular ring centre, so a line from 170°E to 170°W stays 20° wide
instead of wrapping the long way. Plot batches are duplicated with a ±360° plane
offset when the view overlaps a neighbouring copy (up to three uniform slots, no
extra rebuild). Picking projects to the wrapped copy under the cursor.

Latitude follows the same rule for the *visible span*: `PlaneCamera::clamp_center`
subtracts the current half-span (from `height · tan(fov/2)`) from 90°, so zooming
out centres the equator and the top/bottom edges stop exactly at ±90°. WebMercator
imagery stops at ±85.051128°, so the remaining band is filled from the
equirectangular layer-0 world map by a polar-cap quad per world copy.

Zooming out stops once the viewport is one world wide: `PlaneCamera::max_height`
solves `height · tan(fov/2) · aspect = π·R`, so the visible longitude span is
capped at 360° instead of shrinking the world into empty margins. Because the
cap depends on the viewport aspect it is re-applied on wheel zoom, on a
middle-drag height change, on `--zoom`, and every frame (a resize can tighten it),
and `PLANE_MAX_HEIGHT` remains an absolute ceiling so a viewport narrower than
tall stops short of 360° rather than growing without bound.

Wheel zoom is anchored at the pointer in both modes, so the geography under the
mouse does not slide while zooming. In 2D `PlaneCamera::zoom_wheel_at` records
the world point under the cursor, changes the height, and re-solves the centre
from that anchor and the new metres-per-pixel. In 3D `GlobeCamera::zoom_wheel_at`
unprojects the cursor into a ray, intersects the WGS84 ellipsoid for the anchor,
changes the orbit distance, and then runs Newton on `yaw`/`pitch` (numeric
Jacobian of the projection, ≤ 12 iterations, 0.25 px tolerance) until the anchor
projects back onto the same pixel; the numeric Jacobian matters because the
pixel-per-degree rate grows steeply near the limb, where a constant-rate step
left several pixels of drift. Pinching the last few degrees before the limb would
ask the aim to swing by degrees per zoom step — the globe visibly slides sideways
— so a 3D anchor further than 70% of the visible radius from the disc centre is
dropped and the zoom falls back to the plain axial one; a cursor above the limb
has no surface point at all and takes the same fallback. Both modes glide the step
over `ZOOM_GLIDE_SECONDS = 0.12` instead of jumping: the eye interpolates
*geometrically* (`start · (target/start)^progress`, eased out), so every frame is
the same ratio and one notch feels identical at 20 Mm and at 20 m — a linear step
in metres crawls at orbit range and overshoots near the ground. 3D scales the
*altitude* (`distance − R`) for the same reason: the orbit distance contains the
Earth radius, so a fixed ratio on the distance would always add ≈380 km per notch
and one click close to the surface would jump to orbit. Per notch that is
`GLOBE_WHEEL_E_FOLD = 0.09` of the altitude (≈8.6%, 1.5× the earlier 6% step) and
`PLANE_WHEEL_E_FOLD = 0.08` of the 2D eye height. The glide is driven by a
clock that every event restarts, so the picture stops within 0.12 s of the last
notch instead of creeping for as long as the exponential tail decays. Tile
requests are held while the glide is in flight (the visible LOD changes every
frame, so a request would fetch an already-obsolete level) and resume as soon as
it ends, with the pinned coarse levels covering the gap. The anchor is re-solved
on every glided frame.

Dragging in 3D is anchored the same way, but on the *grabbed* point: a left press
records the ellipsoid intersection under the cursor (`Viewer.globe_grab`) and every
pointer move re-solves yaw/pitch with `GlobeCamera::try_recenter_on` so that point
lands exactly under the cursor (measured within 0.2 px for 100–400 px drags). A
fixed degrees-per-pixel rate cannot do this: one pixel is `(distance − R)/(R · f)`
radians, which is ~0.11°/px at the default 2.2 R altitude but ~0.01°/px close to
the surface, so a constant rate reads as lagging or twitchy depending on the zoom.
`orbit_degrees_per_pixel` is kept as the fallback when the pressed pixel misses the
globe, sits past 70% of the visible radius, or the grabbed point rotates behind the
horizon (the projection no longer exists, so the drag continues at the local rate).

### Scripted input (screenshots and regression)

```powershell
# press the left button on the polygon at 620,570 px and drag it to 760,640
cargo run -p ew_gis -- --mode 2d --frames 8 --click-at 620,570 --drag-to 760,640 `
  --screenshot target\ew_gis_drag.png

# same gesture, but the press pixel is the projected centre of shape 201
cargo run -p ew_gis -- --mode 3d --zoom 8 --frames 14 --click-plot 201 --drag-by 220,-140 `
  --screenshot target\ew_gis_drag_3d.png

# document-level edits (no mouse): delete the 200 km circle, then undo it
cargo run -p ew_gis -- --mode 2d --select-plot 202 --delete-plot --undo-plot `
  --frames 6 --screenshot target\ew_gis_undo.png

# scripted middle-button height drag (+400 px climbs/zooms out) at the seam
cargo run -p ew_gis -- --mode 3d --height-drag 400 --frames 30 `
  --screenshot target\ew-3d-height.png
cargo run -p ew_gis -- --mode 2d --center 180,0 --zoom -2 --frames 30 `
  --screenshot target\ew-2d-seam.png

# anchored zoom: keep the geography under pixel 1180,260 while zooming in six stops
cargo run -p ew_gis -- --mode 2d --center 120,30 --zoom 6 --zoom-at 1180,260 `
  --frames 25 --screenshot target\ew-2d-zoom-anchor.png

# the same gesture on the globe: the anchor is a point on the WGS84 surface
cargo run -p ew_gis -- --mode 3d --zoom 6 --zoom-at 900,430 `
  --frames 20 --screenshot target\ew-3d-zoom-anchor.png

# pan across the seam: the same drag keeps moving the map (centre wraps)
cargo run -p ew_gis -- --mode 2d --center 175,0 --zoom 3 --click-at 800,450 `
  --drag-by -1800,0 --frames 30 --screenshot target\ew-2d-pan-seam.png

# the eased wheel path: one event per notch glides instead of jumping
cargo run -p ew_gis -- --mode 3d --wheel 6 --frames 60 `
  --screenshot target\ew-3d-wheel-eased.png
cargo run -p ew_gis -- --mode 2d --center 120,30 --wheel 6 --wheel-at 1174,325 `
  --frames 40 --screenshot target\ew-2d-wheel-eased.png
```

`--click-at` / `--click-plot` go through the real `MouseInput`/`CursorMoved`
handlers (press, one intermediate move, release), so the acceptance screenshots
exercise the same path a user does. `--height-drag DY` does the same for the
middle button (press at the viewport centre, half move, full move + release) and
logs the resulting eye height/altitude; `--center LON,LAT` sets the starting
centre before the zoom is applied (e.g. `--center 180,0` for the seam) without
changing the eye height; `--zoom-at X,Y` anchors `--zoom` at that pixel and logs
the anchor before and after (the world point in 2D, the surface lon/lat plus its
pixel in 3D; both identical when the anchor holds). `--wheel LINES` differs from
`--zoom`: it feeds the eased interactive path (`--wheel-at X,Y` for the pixel),
firing `n` single-notch events on consecutive frames so a burst behaves like a
real fast scroll; one event contributes at most one notch even if the driver
reports three lines, so a single detent can never jump three steps. The log shows
each event and `scripted wheel glide settled at eye …` once the glide stops; the
glide always ends within `ZOOM_GLIDE_SECONDS` of the last event, which is how the
"stops when I stop scrolling" behaviour is regression-tested.
`--select-plot N` / `--move-plot DX,DY` /
`--delete-plot` / `--undo-plot` are the deterministic document-level equivalents;
`N` is the flattened shape index (points 0..199, then polyline 200, polygon 201,
circle 202, sector 203). `--pick-probe X,Y` logs what a click would hit and
`--plot-at N` moves the scripted actions off frame 2.

### Imagery providers

The default base map is **OpenStreetMap raster tiles, fetched online**: an
empty command line already draws streets, water and labels in both 2D and 3D.
`--imagery` (or `EW_GIS_IMAGERY`) selects the scheme; the fallback chain is
still **online imagery → local tile directory → procedural**, so a blocked or
offline network degrades to the local tree and then to the generator instead of
failing to start. `--offline` keeps local + procedural, `--procedural` forces the
generator. `--online/--offline/--procedural` are independent of the kind, so
`--online --imagery wms ...` fetches WMS and `--offline` never touches the
network.

The default XYZ endpoint is `https://tile.openstreetmap.de/{z}/{x}/{y}.png`.
`tile.openstreetmap.org` is deliberately *not* the default: it answers
application traffic with `403` "not following the tile usage policy" pages (a
globe view asks for ~60 tiles at once), and the OSM Foundation asks apps to run
against their own tiles. Point `--tile-url` at your own tile server, or at a
licensed/regional provider, for anything beyond a demo:

```powershell
# the canonical OSM endpoint (low volume only; may answer 403 for app traffic)
--tile-url "https://tile.openstreetmap.org/{z}/{x}/{y}.png"
# AMap street tiles (Chinese labels, no key; check the provider licence)
--tile-url "https://webrd01.is.autonavi.com/appmaptile?lang=zh_cn&size=1&scale=1&style=8&x={x}&y={y}&z={z}"
# ArcGIS World Imagery (satellite, no key)
--imagery arcgis
```

Proxy: `ureq` does not read proxy settings on its own, so the provider resolves

one itself — `--proxy URL` wins, then `EW_GIS_PROXY`, then `HTTPS_PROXY` /
`HTTPS_PROXY`-style environment variables (upper and lower case), then the
Windows per-user proxy from the registry (`ProxyEnable`/`ProxyServer`). Both
`host:port` and `http://host:port` forms are accepted, and the per-scheme
`http=…;https=…` form prefers the `https` entry. A response whose content type
is not `image/*` is treated as a failure (an HTML block page must never be
decoded into the atlas as a tile), and that tile falls back to its parent or the
procedural generator.

Tile requests are paced (one start per ~60 ms across the worker threads) because
the public OSM servers throttle bursts and then answer with 403 pages. A tile
that still fails is **not** replaced by a procedural tile: the request is
recorded as failed for 4 s, the cell keeps drawing its parent tile (or the layer-0
world base), and the exact tile is retried afterwards. Without this, a 403 on one
zoom step uploaded a procedural tile as that cell's permanent texture, so a
zoomed-in view stayed a patchwork of OSM and the old basemap forever. The atlas
holds 128 texture layers so a whole level plus its ancestors stay resident during
a zoom transition, and the coarse levels z0..=2 are fetched at startup and never
evicted (21 tiles): every deeper tile falls back to them, so zooming out shows OSM
immediately instead of the procedural world base.

| Kind | URL rule |
| --- | --- |
| `xyz` (default) | template with `{z}`, `{x}`, `{y}`, `{s}` (`{s}` cycles `a`/`b`/`c`) |
| `tms` | same template, tile row flipped: `{z}/{x}/{2^z-1-y}` |
| `wms` | `GetMap` with `SERVICE=WMS`, `VERSION`, `REQUEST=GetMap`, `LAYERS`, `STYLES`, `FORMAT`, `TRANSPARENT=TRUE`, `WIDTH=512`, `HEIGHT=512`, `BBOX` in `EPSG:3857` metres, and `CRS` (1.3.0) or `SRS` (1.1.1) |
| `arcgis` | `{base}/tile/{z}/{y}/{x}` (row before column) |
| `single` | one world image read/downloaded at startup, resized to the 512² layer-0 base map and cropped per tile (equirectangular) |
| `local` | no provider: local `EW_GIS_TILE_DIR` tree only (sets the offline source) |

The WMS bbox uses `x_min = x/2^z·2πR - πR`, `x_max = (x+1)/2^z·2πR - πR`,
`y_max = πR - y/2^z·2πR`, `y_min = πR - (y+1)/2^z·2πR` with `R = 6378137 m`.
`Single` has no per-tile URL; if the image cannot be read/downloaded the world
layer falls back to the procedural map. Tile crops are still resized to 512² so
they fit the atlas layer format.

| Flag | Environment | Meaning |
| --- | --- | --- |
| `--imagery KIND` | `EW_GIS_IMAGERY` | `xyz`\|`tms`\|`wms`\|`arcgis`\|`single`\|`local` |
| `--proxy URL` | `EW_GIS_PROXY` | HTTP proxy for tile fetches (default: detected) |
| `--tile-url` | `EW_GIS_TILE_URL` | XYZ template |
| `--tms-url` | `EW_GIS_TMS_URL` | TMS template |
| `--arcgis-url` | `EW_GIS_ARCGIS_URL` | ArcGIS MapServer base |
| `--wms-url` / `--wms-layers` | `EW_GIS_WMS_URL` / `EW_GIS_WMS_LAYERS` | WMS endpoint + `LAYERS` |
| `--wms-styles` / `--wms-format` | `EW_GIS_WMS_STYLES` / `EW_GIS_WMS_FORMAT` | `STYLES`, `FORMAT` (default `image/png`) |
| `--wms-version` / `--wms-crs` | `EW_GIS_WMS_VERSION` / `EW_GIS_WMS_CRS` | `VERSION` (default `1.3.0`), `CRS`/`SRS` (default `EPSG:3857`) |
| `--single-image` | `EW_GIS_SINGLE_IMAGE` | path or `http(s)` URL of the single world image |
| | `EW_GIS_TILE_DIR` / `EW_GIS_TILE_TEMPLATE` | local tile tree |
| | `EW_GIS_GLOBE_MAX_Z` | quadtree max level (default 5) |
| | `EW_GIS_GLOBE_TARGET_PX` | screen-space error target (default 320 px) |
| | `EW_GIS_GLOBE_ELLIPSOID=sphere` | use a sphere instead of WGS84 |
| | `EW_GIS_DUMP_WORLD` | dump the layer-0 world base map |

```powershell
# NASA GIBS WMS, WebMercator bbox per tile
cargo run -p ew_gis -- --online --imagery wms `
  --wms-url https://gibs.earthdata.nasa.gov/wms/epsg3857/best/wms.cgi `
  --wms-layers BlueMarble_ShadedRelief_Bathymetry --mode 2d

# one equirectangular world image as the base map (tiles are cropped from it)
cargo run -p ew_gis -- --imagery single --single-image target\ew_gis_blue_marble_world.jpg
```

### Vector data import

`--geojson PATH` and `--shape PATH.shp` are repeatable and merge into the plot
document; `--no-demo` drops the 200-point / line / polygon / sector demo shapes
so only the imported data is visible. A missing or broken file is logged and
skipped, never fatal.

```powershell
# fixtures used by the acceptance screenshots
cargo run -p ew_gis --example vector_fixtures

# GeoJSON: 3 points + 1 line + 1 polygon, 2D and 3D
cargo run -p ew_gis -- --mode 2d --geojson target\ew_gis_east_asia.geojson `
  --no-demo --zoom 4 --frames 10 --screenshot target\ew-gis-vector-2d.png
cargo run -p ew_gis -- --mode 3d --geojson target\ew_gis_east_asia.geojson `
  --no-demo --zoom 4 --frames 10 --screenshot target\ew-gis-vector-3d.png

# the same data as three shapefiles (points, polylines, polygons)
cargo run -p ew_gis -- --mode 2d --shape target\ew_gis_east_asia_points.shp `
  --shape target\ew_gis_east_asia_lines.shp `
  --shape target\ew_gis_east_asia_polygons.shp --no-demo --zoom 4 `
  --frames 10 --screenshot target\ew-gis-vector-shapefile-2d.png
```

| Item | Behaviour |
| --- | --- |
| Shapefile | Point/PointM/PointZ, MultiPoint (+M/Z), Polyline (+M/Z), Polygon (+M/Z); `.dbf` attributes ignored |
| GeoJSON | FeatureCollection / Feature / bare Geometry, including GeometryCollection; Point, MultiPoint, LineString, MultiLineString, Polygon, MultiPolygon |
| Style | points 6 px, lines 2 px, polygon fill α 0.30 + 2 px outline α 0.95, 8-colour shared palette cycling per feature |
| Holes | interior rings are counted (`holes dropped` in the log) and not rendered |
| Skip | invalid/empty geometries, null features, unreadable records and anything beyond the cap are counted (`skipped` / `capped`), never abort the import |
| Cap | 50,000 shapes per file (`MAX_FEATURES`), bounding startup and first-frame cost |
| Projection | `.prj` is read but **not** applied: coordinates are assumed WGS84 (non-WGS84 is warned about, not reprojected) |

The startup log reports the per-file and total counts, e.g.

```
vector target/ew_gis_east_asia.geojson: 5 shapes (3 points / 1 lines / 1 polygons), 0 skipped, 0 holes dropped, 0 capped, 0.2 ms
vector import: 1 file(s), 5 shapes (3 points / 1 lines / 1 polygons), 0 skipped, 0 holes dropped, 0 capped; demo shapes off; total plot shapes 5; 0.5 ms
```

## Performance (measured, 1600×900 unless noted)

| Scenario | Frame time | Draw calls | Geometry |
| --- | --- | --- | --- |
| 2D, 1024 icons, 15 tiles | 16.6 ms / 60 FPS | 2 | one instanced tile pass + one icon pass |
| 3D quadtree | 16.4 ms / 61 FPS | 2 | 59 tiles, 21.7k vertices + surface icons |
| 2D + plot | 16.79 ms / 59.6 FPS | 5 | 570 fill triangles, 127 line instances, 200 points |
| 3D + plot | 16.81 ms / 59.5 FPS | 5 | 193 line instances, surface-tessellated fills |
| 2D plot edit (select/drag) | 16.4 ms / 65 FPS | 5 | rebuild 0.18–0.33 ms (tessellation 0.10–0.21 ms) |
| 3D plot edit (select/drag) | 16.4 ms / 61 FPS | 5 | rebuild 0.22–0.74 ms (tessellation 0.19–0.65 ms) |
| 3D 1080p | 16.63 ms / 60.1 FPS | 1 | 62 tiles, 22.8k vertices, rebuild 2.17 ms |
| 3D 4K | 16.68 ms / 59.9 FPS | 1 | LOD geometry fits the frame budget |
| 2D + 11.5k imported shapes | 16.00 ms / 62.5 FPS | 5 | 10,000 points + 4,000 line segments + 500 polygons: import 64.9 ms, rebuild 2.66 ms (tessellation 2.31 ms) |
| 2D WMS (NASA GIBS) | 16.64 ms / 60.1 FPS | 5 | 6 live WMS 512² tiles, all exact, ~7 s warmup on this network |
| 2D/3D single-image base | 16.2–16.5 ms / 61 FPS | 5 | 2048×1024 source decoded to the 512² world map in 0.87 s, 9/59 crops |

An edit (selection change, drag step, delete, undo) rebuilds the three batches
on the CPU and re-uploads them. Highlighting never adds a draw call: a selected
area re-colours its fill and outline, a selected line gains a translucent glow
pass plus a crisp stroke, and a selected point marker gains a halo instance, all
inside the existing three buffers.

## Architecture

```
src/
  lib.rs                 # the library: every module below is public
  viewer.rs              # windowless scene/input/renderer (headless GPU, offscreen frames)
  app.rs                 # winit ApplicationHandler around a Viewer: window, HUD, scripted runs
  main.rs                # `cargo run -p ew_gis`: Config + app::run
  data/                  # Shapefile / GeoJSON import into DemoShapes
  gpu/                   # device/surface or headless device, depth/offscreen frame, pipelines, WGSL
  math/                  # WGS84/ECEF (+inverse, ray-ellipsoid), plane mapping, cameras, LOD
  tiles/                 # imagery providers (xyz/tms/wms/arcgis/single), workers, LRU uploads
  scene/                 # plane tiles, globe mesh, icons, plot document + picking
  render/                # per-pass recorders (tile, globe, plot, icon)
  screenshot.rs          # offscreen readback → RGBA frame → PNG
examples/
  vector_fixtures.rs     # writes target/ew_gis_east_asia.{geojson,shp}
```

### Embedding the renderer

`ew_gis` builds both a library and the standalone binary. A host that has its own
window (Zed's GPUI `Help > ew-gis`) links the library and never starts `winit`:

```rust
use ew_gis::viewer::{Viewer, ViewerOptions};

// Blocking: creates a headless wgpu device. Call it on a worker thread.
let mut viewer = Viewer::new(ViewerOptions {
    width: 1280,
    height: 720,
    ..ViewerOptions::default()
})?;

// One frame: update the scene, render offscreen, copy the pixels back.
let frame = viewer.render_rgba()?;  // frame.bytes is tightly packed RGBA8

viewer.mouse_move(x, y);
viewer.mouse_down(x, y);
viewer.mouse_up();
viewer.wheel(1.0);
viewer.key_down(ew_gis::viewer::ViewerKey::Tab);   // 2D ↔ 3D
viewer.resize(width, height);
```

`render_rgba` blocks on the GPU readback, so it must not run on a UI executor.
`Viewer::with_gpu` accepts a surface-backed `GpuContext` instead of creating a
headless one; that is what the standalone host does, and `render_to_view` then
records straight into its swapchain texture without a readback.

### Design notes

- **2D is a 3D scene**: the map is a `z = 0` plane in a perspective camera. Icons are
  ordinary 3D quads with quaternions, so three-axis rotation needs no separate 2D
  path; a future 2D/3D switch only changes the camera and tile geometry.
- **f64 CPU / f32 GPU**: ECEF, camera and LOD are f64; vertices drop to f32 once.
  Render origin is currently the Earth center (~0.5 m f32 quantization, ~0.35 px at
  2 km altitude); moving the origin to the camera is the next precision step.
- **One draw per layer family**: visible globe tiles are merged into one dynamic
  vertex/index buffer; 2D tiles are instanced quads; icons are instanced quads.
- **No per-frame allocation** in the steady state: buffers are persistent; geometry
  is rebuilt only when the visible tile set or layer assignment changes.
- **Quadtree** (`math/lod.rs`): 4×4 root at z=2, screen-space error target, frustum
  and horizon culling, 0.85 hysteresis, near/high-level retention under the 62-tile
  budget (one spare layer avoids LRU ping-pong).
- **Plot document** (`scene/plot.rs`): authoring shapes keep their batched form;
  a parallel id table gives every shape a stable `ShapeId` (never reused), and the
  selection plus a bounded undo stack of whole-document snapshots live next to it.
  A drag records the shape as it was at press time and re-applies the *total*
  geographic delta, so a long gesture cannot drift and a press that never moved is
  not an undo step.
- **Picking** (`scene/pick.rs`): inverse view-projection in `f64` for both modes,
  screen-space hit tests per layer, horizon/front-face rejection on the globe, and
  a drag delta from the surface point under the press to the one under the cursor
  (`2D`: ray ∩ z=0 plane, `3D`: ray ∩ WGS84). The 2D result equals the classic
  `dx · meters_per_pixel` mapping, which the tests cross-check.

## Plotting model (P0)

The plotting overlay has a layered element model. Every element type lives in its
own file and implements the same `Element` trait, so the method names are
identical across point / line / area / icon / label:

```
src/scene/plot/element.rs   # ElementId, ElementKind, Emphasis, CommonStyle, LabelSpec, trait Element
src/scene/plot/layers.rs    # Layer, Group, GroupId, LayerId, Layers
src/scene/plot/point.rs     # PointElement
src/scene/plot/line.rs      # LineElement
src/scene/plot/area.rs      # AreaElement
src/scene/plot/icon.rs      # IconElement
src/scene/plot/label.rs     # LabelElement
```

Shared API: `id`, `kind`, `layer` / `set_layer`, `groups` / `set_groups` /
`add_group`, `enabled` / `set_enabled`, `is_visible` / `set_visible`,
`emphasis` / `set_emphasis`, `label` / `label_mut` / `set_label`, `style` /
`set_style`, plus the resolved `resolved_fill` / `resolved_stroke` /
`resolved_stroke_px` helpers.

Layers are flat (`Layer { id, name, order, enabled, visible, opacity, locked }`)
and are drawn in ascending `order`; groups are a many-to-many tag
(`Group { id, name, enabled, visible }`). **Any hidden or disabled group hides
the element**, and an element draws only when every level agrees:

```
element.enabled && element.visible
    && layer.enabled && layer.visible
    && groups.iter().all(|g| g.enabled && g.visible)
```

`PlotDocument` gained the authoring API:

```rust
let zones = document.layers_mut().add_layer("zones", -10);
let alerts = document.layers_mut().add_group("alerts");

let area = document.add_area(zones, ring);
let line = document.add_line(zones, path);
let point = document.add_point(zones, 116.4, 39.9, 10.0);
let icon = document.add_icon(zones, 116.4, 39.9, 28.0, 0);
let label = document.add_label(zones, 116.4, 39.9, LabelSpec::table("Unit A", rows, 2));

document.set_element_groups(point, vec![alerts]);
document.set_element_emphasis(area, Emphasis::Selected);
document.layers_mut().set_layer_visible(zones, false);
document.layers_mut().set_group_enabled(alerts, false);   // hides every tagged element
document.set_element_label(point, Some(LabelSpec::simple("CP")));
document.drag_label(label, 24.0, -10.0);                  // screen-space, anchor fixed

let drawn = document.draw_list();                         // visibility-filtered, draw order
let hits = document.box_select([110.0, 20.0, 126.0, 34.0]); // bounds intersect
```

`EW_GIS_PLOT_LAYERS=1` adds the demonstration document (two layers, one group, a
hovered corridor, a selected area, six markers, three icon markers and a
detail-table label).

Render coverage: points, lines and areas tessellate through the three batches in
2D and 3D; icons draw from PNG/SVG resources (or symbol glyphs `● ◆ ▲ ■ ★ ✚ ✈ ⚑`
when no resource is bound) through the text pass, and labels draw as plates with a
border, a simple tag or a `title + rows + columns` table, a declutter pass, an
optional leader line and a draggable `offset_px`
(`target/ew-acceptance/plot-labels-2d.png`, `plot-layers-3d.png`). Layer `opacity`
multiplies every emitted colour, `enabled`/`visible` gate element, layer and group.

### Element style surface

Everything below is settable per element (the same names exist on every type
through `Element`):

| Element | Settable today |
| --- | --- |
| Point | `style.fill` (unused for the marker body), `style.stroke` = marker colour, `style.stroke_px` = diameter px, `shape` (`Disc`/`Square`/`Diamond`), `size_px`, `emphasis`, `layer`, `groups`, `enabled`/`visible`, `label` |
| Line | `style.stroke` = colour, `style.stroke_px` = width px, **`dash` (`Solid`/`Dashed{dash_m,gap_m}`/`Dotted{dash_m,gap_m}`)**, `points`, `emphasis`, `layer`, `groups`, `enabled`/`visible`, `label` |
| Area | `style.fill`, `style.stroke`, `style.stroke_px`, **`dash` for the outline**, **`fill_style` (`Solid`/`Hatch{spacing_px,thickness_px,angle_deg}`/`CrossHatch{…}`/`Dots{spacing_px,radius_px}`)**, `ring`, `emphasis`, `layer`, `groups`, `enabled`/`visible`, `label` |
| Icon | `asset` (PNG/SVG slot), `tint`, `icon` glyph index, `size_px`, `rotation_deg`, `style.stroke` = glyph colour, `emphasis`, `layer`, `groups`, `enabled`/`visible`, `label` |
| Label | `text`, `title`, `rows`/`columns`, `mode` (`Simple`/`Detail`), `offset_px`, `visible`, `leader`, `font_px`, `title_px`, `padding`, `plate`, `border`, `text_color`, `title_color`, `leader_color`, `leader_px`, `style` |
| Layer | `order`, `enabled`, `visible`, `opacity`, `name`, `locked` (stored; drawing follows `enabled`/`visible`/`opacity`) |
| Group | `enabled`, `visible`, `name` |

### Stroke patterns and fill patterns

`DashStyle` and `FillStyle` live in `src/scene/plot/element.rs` and are exposed as
`LineElement::set_dash` / `AreaElement::set_dash` / `AreaElement::set_fill_style`:

```rust
document.element_mut(corridor).map(|element| match element {
    PlotElement::Line(line) => line.set_dash(DashStyle::Dashed {
        dash_m: 9_000.0,   // painted length, in metres along the ground
        gap_m: 6_000.0,
    }),
    _ => {}
});
document.element_mut(zone).map(|element| match element {
    PlotElement::Area(area) => {
        area.set_dash(DashStyle::Dotted { dash_m: 2_000.0, gap_m: 3_000.0 });
        area.set_fill_style(FillStyle::Hatch {
            spacing_px: 18.0,   // screen-space, so it holds at every zoom
            thickness_px: 1.5,
            angle_deg: 45.0,
        });
    }
    _ => {}
});
```

- Dash lengths are authored in **metres along the path**; the line shader converts
  them with each segment's own pixel-per-metre ratio, so the dashes keep their
  on-screen size while the phase still accumulates in world units across joins
  (`PlotLineInstance::params = [style, dash_m, gap_m, phase_m]`).
- Fill patterns are **screen-space** (`PlotVertex::params = [style, spacing_px,
  thickness_or_radius_px, angle_radians]`), so a hatch does not swim when zooming
  and reads the same on the 2D plane and on the globe. Pattern strokes are drawn
  at 1.6× the fill alpha so they stay visible over the body colour.
- `Dotted` on a line uses the ribbon's cross coordinate too, so short dashes render
  as round dots rather than squares.

Known gaps in the style surface (deliberately not implemented yet): per-vertex
colour gradients, label text alignment and multi-line wrapping beyond the table
rows, icon nine-slice/anchor offsets, and per-element blend modes beyond alpha.

### Icon resources

Icons are images rasterised into the label atlas, so a scene keeps one text draw
call regardless of how many distinct icons it uses.

```
cargo run -p ew_gis -- --mode 2d --icon sam=target\ew-acceptance\icons\sam.svg `
    --icon cvn=target\ew-acceptance\icons\cvn.png --icon-dir target\ew-acceptance\icons
```

- `--icon NAME=PATH` binds one named resource (repeatable); `--icon-dir DIR` loads
  every `.png`, `.jpg`, `.jpeg`, `.webp` and `.svg` in a directory (sorted by path).
- PNG/JPEG/WebP go through `image`, SVG through `resvg` + `tiny-skia`; every
  resource is fitted into a 128 px square (`ICON_PX`) before packing.
- `PlotDocument::assign` cycles the loaded resources over icon elements in draw
  order; `IconElement::set_asset(uv_index)` pins one explicitly and
  `set_tint(Some(colour))` recolours a monochrome resource.

Interaction: left click selects the topmost element (labels first, then points,
icons, lines and areas), hovering highlights it, `Shift` + left drag rubber-bands a
box selection (`--box-drag` keeps the marquee in an acceptance screenshot), dragging
a label moves its `offset_px` and its leader line follows, and `Esc` clears the
selection. The acceptance shots are `plot-marquee-2d.png` and `plot-select-2d.png`.

Measured on this machine (debug build, 1600×900): tessellating 10 000 points takes
~3 ms, clicking is O(drawn elements) with no GPU readback, and the demo document
reports `draw_calls=13` (base map, icons, text plus ten plot ranges across three
layers).

Geometry is uploaded as batch ranges grouped by `(layer order, kind phase)`, so a
low-order layer paints underneath a high-order one even when the two use different
primitives: the demo's purple `markers` area (order 5) covers the blue `bases`
area (order −10). Lines and points keep their fixed lift above fills, so a line is
always visible over an area regardless of layer order.

`EW_GIS_PLOT_LAYERS=1` also converts the legacy `DemoShapes` (Shapefile, GeoJSON
and MVT import results) into `PlotElement`s on an `imported` layer through
`PlotDocument::import_shapes`, so one model owns every shape; the old shape path
is kept only for the built-in demo when the flag is off.

## Known limitations

- **Plotting stage**: the element/layer/group model, per-layer draw ranges,
  `enabled` + `visible` gating, emphasis, label data, icons, labels with
  declutter/leader/drag, box selection and element click/hover are in place, and
  imported Shapefile/GeoJSON shapes are converted into `PlotElement`s when the
  layer model is enabled. Still open: live MVT tile updates keep replacing legacy
  shape lists rather than mutating elements, and detail tables are fixed-width
  rather than column-aligned.

- **WMS nodata**: some global layers (e.g. GIBS Blue Marble) return fully
  transparent pixels in a few-degree band next to ±180°. Tiles and the globe now
  alpha-blend, so such pixels show the background instead of erasing the frame,
  but the band itself is imagery the server does not have; the procedural,
  offline and single-image sources cover the seam without a gap.
- **Online endpoints**: from this development network the public OSM XYZ,
  OpenTopoMap and ArcGIS REST tile hosts time out, while WMS does work — the live
  online run uses NASA GIBS WMS (and WMS 1.1.1/1.3.0 URL rules are unit-tested).
  XYZ/TMS/ArcGIS requests therefore fall back to local/procedural here; their URL
  construction is covered by tests and any reachable endpoint works through the
  same fetch path.
- **Shapefile projection**: `.prj` is only inspected. Coordinates are assumed
  WGS84 and are **not reprojected**; a non-WGS84 `.prj` is logged as a warning.
  The `.dbf` attributes are ignored (no attribute-driven styling or labels yet).
- **Polygon holes**: interior rings are counted and logged, not rendered; only the
  outer ring becomes a fill.
- **MVT tile limitations**: polygon holes are counted and logged but not rendered
  (the fill batch has no hole support); latitude is linearly interpolated within a
  tile (exact Mercator inverse is a one-line change for high latitudes); a change
  in the visible tile set rebuilds the merged plot document, which clears plot
  selection/undo; failed tiles are not retried for the session.
- **No per-feature attribute model** yet: imported static data and MVT features are
  merged into the batched plot document (50,000-shape cap after static data).
- **Single imagery** is treated as an equirectangular world image (the same
  simplification Cesium's single-tile provider makes); a Mercator world image
  would be stretched at high latitudes.
- Polar cap reuses the 512² equirectangular world layer; it is hole-free but low
  resolution, and the WebMercator top row still converges near the pole.
- No MSAA/mipmaps yet; no reverse-Z (the ellipsoid is a single shell).
- 3D icon overlay is implemented (surface tangent frame + three-axis local rotation);
  labels are the next milestone.
- Plot picking is layer-priority, not z-aware: with 200 demo markers layered over the
  areas, a click within 7 px of a marker selects the marker even if it sits on top of
  a polygon. Zoom in (or use `--select-plot`) to reach the area underneath.
- Picking projects to the reference surface and ignores the ≤ 420 m plot layer lift;
  at the demo zoom that is far below one pixel.
- The globe camera uses the local north tangent as its up vector; `pitch_deg == 0`
  (which used to produce a degenerate `look_at`) is covered by a unit test.
- No cache eviction test under sustained flight; current steady state has zero
  pending uploads and no per-frame evictions.

## Screenshots (acceptance)

| File | Content |
| --- | --- |
| `target/ew-gis-imagery-wms-2d.png` | live NASA GIBS WMS tiles, 2D plane |
| `target/ew-acceptance/2d-seam-online.png` | the same WMS tiles centred on the antimeridian: one extra world copy, no repeat |
| `target/ew-acceptance/2d-pan-past-seam.png` | scripted −1800 px drag from 175°E: the map keeps sliding past the seam (centre −131.4°) |
| `target/ew-acceptance/2d-zoom-anchor.png` | `--zoom 6 --zoom-at 1180,260`: the point under the pointer is identical before and after |
| `target/ew-acceptance/3d-zoom-anchor.png` | `--mode 3d --zoom 6 --zoom-at 900,430`: the surface point picked under the pointer projects back onto (900,430) after a six-stop zoom |
| `target/ew-acceptance/3d-wheel-eased.png` | `--mode 3d --wheel 6`: six notches land at eye 8 177 066 m through the glided path (8.6% of the altitude each, finishing in 0.12 s after the last one) |
| `target/ew-acceptance/3d-wheel-anchor.png` | `--mode 3d --wheel 4 --wheel-at 1030,300`: the surface point under the pointer stays under it for the whole glide |
| `target/ew-acceptance/2d-wheel-eased.png` | `--mode 2d --wheel 6 --wheel-at 1174,325`: six notches land at 5 569 051 m and the anchor is re-solved every glided frame — logged `(15362599, 4009458) m -> (15362599, 4009458) m` |
| `target/ew-acceptance/3d-daylight.png` | `--mode 3d`: the globe is evenly lit — no sun terminator, no night side |
| `target/ew-acceptance/3d-drag.png` | `--click-at 700,300 --drag-by 400,0 --no-demo`: the anchored point lands at (1099.9, 300.0) for a cursor at (1100, 300), i.e. the ground tracks the pointer exactly |
| `target/ew-acceptance/2d-plot-seam.png` | GeoJSON line + area crossing 180° drawn compactly, Hawaii in the eastern copy |
| `target/ew-acceptance/3d-height-out.png` / `3d-height-in.png` | scripted middle-button drag: globe seen from the max altitude and from ~4,000 km |
| `target/ew-acceptance/2d-height-out.png` | middle-button drag in 2D (eye height 9.0 → 23.0 Mm) |
| `target/ew-acceptance/2d-lat-clamp.png` | `--center 0,89` clamped to 68.3°N so the top edge is exactly +90° |
| `target/ew-acceptance/2d-world-max.png` | the zoom-out limit: one world exactly fills the viewport width (360° of longitude), letterboxed at the poles |
| `target/ew-acceptance/2d-world-max-seam.png` | the same limit centred on 180°: the seam runs down the middle and no second world is drawn |
| `target/ew-acceptance/2d-world-max-panned.png` | dragging at the limit keeps the span at 360°: the map slides, the width never grows |
| `target/ew-acceptance/plot-styles-2d.png` | element styles: 45° hatch inside the AOR area, a dashed corridor, a cross-hatched overlay with a dotted outline, icon resources, styled labels and the three marker shapes |
| `target/ew-acceptance/plot-icons-2d.png` | SVG and PNG icon resources sharing the label atlas, plus the styled detail-table label |
| `target/ew-acceptance/plot-icons-3d.png` | the same icons, labels and marker shapes on the globe |
| `target/ew-gis-imagery-single-2d.png` | Blue Marble world image as the single provider, 2D |
| `target/ew-gis-imagery-single-3d.png` | the same single image on the WGS84 globe |
| `target/ew-gis-vector-2d.png` | imported GeoJSON (3 points, 1 line, 1 polygon), 2D |
| `target/ew-gis-vector-3d.png` | the same GeoJSON on the globe |
| `target/ew-gis-vector-shapefile-2d.png` | the same data read from three `.shp` files |
| `target/ew-gis-vector-large-2d.png` | 10k points / 1k lines / 500 polygons import |
| `target/ew-gis-mvt-2d.png` | MVT vector tiles (15 tiles, 45 features) on the 2D plane |
| `target/ew-gis-mvt-3d.png` | the same MVT layer on the 3D globe |
| `target/ew-gis-nogrid-2d.png` / `-3d.png` | no graticule and no tile-border grid |

## Roadmap

1. Camera-follow render origin + reverse-Z (near-ground precision).
2. Label atlas and icon picking/editing.
3. `.shp` reprojection (`.prj`), polygon holes, and MVT feature attributes.
4. Feed the plot document from the shared tactical model; add vertex handles,
   rotation and per-shape style editing.
4. Multi-select, rubber-band selection and redo.
5. Zed host polish: a status/HUD line, a 2D/3D control and picking inside the
   GPUI window (the frame stream and input forwarding are in place).
