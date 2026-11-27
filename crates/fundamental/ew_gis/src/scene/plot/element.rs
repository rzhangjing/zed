//! Shared element header, emphasis and label specification.
//!
//! Every plot element (point, line, area, icon, label) embeds an
//! [`ElementCommon`] and implements [`Element`], so the same method names exist
//! on every type: `id`, `kind`, `layer`, `groups`, `enabled`, `visible`,
//! `emphasis`, `label` and their setters. Layer and group membership are data;
//! the resolution rule lives in [`crate::scene::plot::layers`].

use crate::scene::plot::layers::{GroupId, LayerId};

/// Stable element identifier, unique for the life of a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementId(pub u64);

/// What an element draws. The value doubles as the draw phase inside a layer:
/// areas first, then lines, then points, then icons, then labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ElementKind {
    Area,
    Line,
    Point,
    Icon,
    Label,
}

impl ElementKind {
    pub const ALL: [Self; 5] = [Self::Area, Self::Line, Self::Point, Self::Icon, Self::Label];

    /// Draw phase inside a layer: lower values are drawn first.
    pub fn phase(self) -> u8 {
        match self {
            Self::Area => 0,
            Self::Line => 1,
            Self::Point => 2,
            Self::Icon => 3,
            Self::Label => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Area => "area",
            Self::Line => "line",
            Self::Point => "point",
            Self::Icon => "icon",
            Self::Label => "label",
        }
    }
}

/// How an element is emphasised by selection or hover.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Emphasis {
    #[default]
    None,
    Hover,
    Selected,
    /// Extra emphasis level, used by callers that rank highlights themselves.
    Level(u8),
}

impl Emphasis {
    pub fn is_emphasised(self) -> bool {
        self != Self::None
    }

    /// Fill colour multiplier (and stroke width multiplier) for this emphasis.
    pub fn weight(self) -> f32 {
        match self {
            Self::None => 1.0,
            Self::Hover => 1.35,
            Self::Selected => 2.0,
            Self::Level(level) => 1.0 + level as f32 * 0.2,
        }
    }
}

/// Stroke line pattern, shared by line elements and area/ring outlines. Lengths
/// are in metres so a pattern keeps its meaning as the view zooms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DashStyle {
    Solid,
    /// `dash_m` painted, `gap_m` blank.
    Dashed {
        dash_m: f32,
        gap_m: f32,
    },
    /// Round dots of `dash_m` diameter separated by `gap_m`.
    Dotted {
        dash_m: f32,
        gap_m: f32,
    },
}

impl Default for DashStyle {
    fn default() -> Self {
        Self::Solid
    }
}

impl DashStyle {
    pub fn is_solid(self) -> bool {
        matches!(self, Self::Solid)
    }

    /// Shader code: `0` solid, `1` dashed, `2` dotted.
    pub fn code(self) -> f32 {
        match self {
            Self::Solid => 0.0,
            Self::Dashed { .. } => 1.0,
            Self::Dotted { .. } => 2.0,
        }
    }

    /// `(dash_m, gap_m)`; `(0, 0)` for a solid stroke.
    pub fn metrics(self) -> (f32, f32) {
        match self {
            Self::Solid => (0.0, 0.0),
            Self::Dashed { dash_m, gap_m } | Self::Dotted { dash_m, gap_m } => {
                (dash_m.max(1.0), gap_m.max(1.0))
            }
        }
    }
}

/// Pattern painted inside an area fill. Spacing and thickness are in screen
/// pixels, so a hatch reads the same at every zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FillStyle {
    Solid,
    /// Parallel lines: `spacing_px` apart, `thickness_px` wide, `angle_deg` from
    /// the screen x axis.
    Hatch {
        spacing_px: f32,
        thickness_px: f32,
        angle_deg: f32,
    },
    /// Two hatch families, the second rotated by 90°.
    CrossHatch {
        spacing_px: f32,
        thickness_px: f32,
        angle_deg: f32,
    },
    /// Dot grid.
    Dots {
        spacing_px: f32,
        radius_px: f32,
    },
}

impl Default for FillStyle {
    fn default() -> Self {
        Self::Solid
    }
}

impl FillStyle {
    /// Shader code: `0` solid, `1` hatch, `2` cross hatch, `3` dots.
    pub fn code(self) -> f32 {
        match self {
            Self::Solid => 0.0,
            Self::Hatch { .. } => 1.0,
            Self::CrossHatch { .. } => 2.0,
            Self::Dots { .. } => 3.0,
        }
    }

    /// `[code, spacing_px, thickness_or_radius_px, angle_radians]` as uploaded
    /// per fill vertex.
    pub fn params(self) -> [f32; 4] {
        match self {
            Self::Solid => [0.0, 0.0, 0.0, 0.0],
            Self::Hatch {
                spacing_px,
                thickness_px,
                angle_deg,
            } => [
                1.0,
                spacing_px.max(2.0),
                thickness_px.clamp(0.5, 8.0),
                angle_deg.to_radians(),
            ],
            Self::CrossHatch {
                spacing_px,
                thickness_px,
                angle_deg,
            } => [
                2.0,
                spacing_px.max(2.0),
                thickness_px.clamp(0.5, 8.0),
                angle_deg.to_radians(),
            ],
            Self::Dots {
                spacing_px,
                radius_px,
            } => [3.0, spacing_px.max(3.0), radius_px.clamp(0.5, 8.0), 0.0],
        }
    }
}

/// Per-element style shared by every element type.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommonStyle {
    pub fill: [f32; 4],
    pub stroke: [f32; 4],
    pub stroke_px: f32,
}

impl Default for CommonStyle {
    fn default() -> Self {
        Self {
            fill: [0.25, 0.62, 0.92, 0.55],
            stroke: [0.55, 0.85, 1.0, 1.0],
            stroke_px: 2.0,
        }
    }
}

impl CommonStyle {
    /// Emphasised fill: brighter for a selected element, with the alpha kept so
    /// overlapping fills stay readable.
    pub fn emphasised_fill(self, emphasis: Emphasis) -> [f32; 4] {
        let weight = emphasis.weight();
        [
            (self.fill[0] * weight).min(1.0),
            (self.fill[1] * weight).min(1.0),
            (self.fill[2] * weight).min(1.0),
            (self.fill[3] * weight).min(1.0),
        ]
    }

    pub fn emphasised_stroke(self, emphasis: Emphasis) -> [f32; 4] {
        let weight = emphasis.weight();
        [
            (self.stroke[0] * weight).min(1.0),
            (self.stroke[1] * weight).min(1.0),
            (self.stroke[2] * weight).min(1.0),
            self.stroke[3],
        ]
    }

    pub fn emphasised_stroke_px(self, emphasis: Emphasis) -> f32 {
        self.stroke_px * emphasis.weight()
    }
}

/// One row of a detail table.
#[derive(Clone, Debug, PartialEq)]
pub struct LabelRow {
    pub key: String,
    pub value: String,
}

/// How a label is shown: the short tag only, or the full table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LabelMode {
    #[default]
    Simple,
    Detail,
}

/// A label attached to an element.
///
/// `anchor` is the geographic point the label points at; `offset_px` is a screen
/// space displacement applied after projection (so dragging a label never moves
/// the element). `columns` is the requested number of detail columns.
#[derive(Clone, Debug, PartialEq)]
pub struct LabelSpec {
    pub text: String,
    pub title: String,
    pub rows: Vec<LabelRow>,
    pub columns: u32,
    pub offset_px: [f32; 2],
    pub mode: LabelMode,
    pub visible: bool,
    /// Draw the leader line from the label box to `anchor`.
    pub leader: bool,
    /// Element-local style override; `None` inherits the element style.
    pub style: Option<CommonStyle>,
    /// Text size in pixels; `None` uses the pass default (13 px).
    pub font_px: Option<f32>,
    /// Detail-table title size in pixels; `None` uses `font_px + 1`.
    pub title_px: Option<f32>,
    /// Plate fill; `None` uses the default glass colour.
    pub plate: Option<[f32; 4]>,
    /// Plate border; `None` uses the default border colour.
    pub border: Option<[f32; 4]>,
    /// Body text colour; `None` uses near-white.
    pub text_color: Option<[f32; 4]>,
    /// Title colour; `None` uses the body text colour.
    pub title_color: Option<[f32; 4]>,
    /// Inner padding in pixels; `None` uses 6 x 4.
    pub padding: Option<[f32; 2]>,
    /// Leader-line colour; `None` uses the border colour.
    pub leader_color: Option<[f32; 4]>,
    /// Leader-line width in pixels; `None` uses 1 px.
    pub leader_px: Option<f32>,
}

impl Default for LabelSpec {
    fn default() -> Self {
        Self {
            text: String::new(),
            title: String::new(),
            rows: Vec::new(),
            columns: 1,
            offset_px: [0.0, 0.0],
            mode: LabelMode::Simple,
            visible: true,
            leader: true,
            style: None,
            font_px: None,
            title_px: None,
            plate: None,
            border: None,
            text_color: None,
            title_color: None,
            padding: None,
            leader_color: None,
            leader_px: None,
        }
    }
}

impl LabelSpec {
    pub fn simple(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    pub fn table(
        title: impl Into<String>,
        rows: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
        columns: u32,
    ) -> Self {
        let title = title.into();
        let rows: Vec<LabelRow> = rows
            .into_iter()
            .map(|(key, value)| LabelRow {
                key: key.into(),
                value: value.into(),
            })
            .collect();
        Self {
            text: title.clone(),
            title,
            rows,
            columns: columns.max(1),
            mode: LabelMode::Detail,
            ..Self::default()
        }
    }

    pub fn has_detail(&self) -> bool {
        !self.title.is_empty() || !self.rows.is_empty()
    }

    /// Number of rows per column for the detail layout.
    pub fn rows_per_column(&self) -> usize {
        if self.columns == 0 {
            return self.rows.len();
        }
        self.rows.len().div_ceil(self.columns as usize)
    }
}

/// The header every element carries.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementCommon {
    pub id: ElementId,
    pub layer: LayerId,
    pub groups: Vec<GroupId>,
    /// Turned on by the caller; a disabled element never draws or picks.
    pub enabled: bool,
    /// Per-element visibility, independent of the layer and groups.
    pub visible: bool,
    pub emphasis: Emphasis,
    pub style: CommonStyle,
    pub label: Option<LabelSpec>,
}

impl ElementCommon {
    pub fn new(id: ElementId, layer: LayerId) -> Self {
        Self {
            id,
            layer,
            groups: Vec::new(),
            enabled: true,
            visible: true,
            emphasis: Emphasis::None,
            style: CommonStyle::default(),
            label: None,
        }
    }
}

/// The API every element type shares, with identical method names.
///
/// The trait deliberately exposes only the header. Geometry stays on each
/// concrete type, so adding an element type cannot change the shared surface.
pub trait Element {
    fn common(&self) -> &ElementCommon;
    fn common_mut(&mut self) -> &mut ElementCommon;
    fn kind(&self) -> ElementKind;

    fn id(&self) -> ElementId {
        self.common().id
    }

    fn layer(&self) -> LayerId {
        self.common().layer
    }

    fn set_layer(&mut self, layer: LayerId) {
        self.common_mut().layer = layer;
    }

    fn groups(&self) -> &[GroupId] {
        &self.common().groups
    }

    fn set_groups(&mut self, groups: impl IntoIterator<Item = GroupId>) {
        self.common_mut().groups = groups.into_iter().collect();
    }

    fn add_group(&mut self, group: GroupId) {
        let common = self.common_mut();
        if !common.groups.contains(&group) {
            common.groups.push(group);
        }
    }

    fn enabled(&self) -> bool {
        self.common().enabled
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.common_mut().enabled = enabled;
    }

    fn is_visible(&self) -> bool {
        self.common().visible
    }

    fn set_visible(&mut self, visible: bool) {
        self.common_mut().visible = visible;
    }

    fn emphasis(&self) -> Emphasis {
        self.common().emphasis
    }

    fn set_emphasis(&mut self, emphasis: Emphasis) {
        self.common_mut().emphasis = emphasis;
    }

    fn label(&self) -> Option<&LabelSpec> {
        self.common().label.as_ref()
    }

    fn label_mut(&mut self) -> Option<&mut LabelSpec> {
        self.common_mut().label.as_mut()
    }

    fn set_label(&mut self, label: Option<LabelSpec>) {
        self.common_mut().label = label;
    }

    fn style(&self) -> CommonStyle {
        self.common().style
    }

    fn set_style(&mut self, style: CommonStyle) {
        self.common_mut().style = style;
    }

    /// Fill and stroke resolved for the current emphasis.
    fn resolved_fill(&self) -> [f32; 4] {
        self.common().style.emphasised_fill(self.common().emphasis)
    }

    fn resolved_stroke(&self) -> [f32; 4] {
        self.common()
            .style
            .emphasised_stroke(self.common().emphasis)
    }

    fn resolved_stroke_px(&self) -> f32 {
        self.common()
            .style
            .emphasised_stroke_px(self.common().emphasis)
    }
}
