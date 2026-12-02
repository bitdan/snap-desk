//! 截图与贴图共用的标注编辑器：工具状态、绘制/选择/移动/缩放手势、撤销重做、样式与预览图层。
//!
//! 行为：
//! - 标注始终使用原图物理像素坐标（截图为整张虚拟桌面截图，贴图为贴图图像），`crop` 为可编辑范围；
//! - 一次拖动只提交一次历史；文字、序号与滤镜在完成时栅格化（`snap_core::annotations::raster`），
//!   栅格化在后台线程进行，期间 `pending` 为真，完成后由宿主调用 [`Editor::complete`]；
//! - 预览图层直接用 `snap_core::annotations::render` 绘制，与导出（`capture::compose`、贴图合成）像素一致。
//!
//! 本模块不持有窗口：宿主（截图浮层、贴图窗口）负责坐标换算、事件分发、文字输入框与后台任务。
use gpui_kit::{component::Icon, *};
use image::RgbaImage;
use snap_core::annotations::{
    self, Annotation, ArrowHeads, ArrowTip, Badge, Blend, Caps, Fill, Kind, LineStyle, NumberStyle, Point, Region,
    edit::{self, Bounds, Handle, History},
    prefs::{self, Prefs},
    raster,
};
use std::sync::{Arc, Mutex};

/// 标注偏好（色板、笔尖、按类型记忆的颜色）：进程内共享一份，首次用到时读取，修改后立即写回。
/// 测试不读写数据目录，只用内存中的默认值。
static PREFS: Mutex<Option<Prefs>> = Mutex::new(None);

pub fn prefs() -> Prefs {
    let mut guard = PREFS.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(load_prefs).clone()
}

fn load_prefs() -> Prefs {
    if cfg!(test) {
        return Prefs::default();
    }
    prefs::default_path().map(|path| prefs::load(&path)).unwrap_or_default()
}

/// 修改偏好；`change` 返回 false 表示没有变化，不写文件。返回是否改动。
pub fn update_prefs(change: impl FnOnce(&mut Prefs) -> bool) -> bool {
    let mut guard = PREFS.lock().unwrap_or_else(|e| e.into_inner());
    let prefs = guard.get_or_insert_with(load_prefs);
    if !change(prefs) {
        return false;
    }
    if !cfg!(test) {
        if let Some(path) = prefs::default_path() {
            if let Err(error) = prefs::save(&path, prefs) {
                crate::logging::event("gpui.annotation_prefs_save_failed").message(&error).warn();
            }
        }
    }
    true
}

/// 标注数量上限，与 `annotations::validate` 一致。
const MAX_SHAPES: usize = 100;
/// 路径点上限。
const MAX_POINTS: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Edit,
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    ArrowText,
    Polyline,
    Pen,
    Highlighter,
    Text,
    Number,
    Spotlight,
    Magnify,
    Mosaic,
    Blur,
    Erase,
    Eraser,
}

impl Tool {
    /// 工具栏顺序。
    pub const ALL: [Self; 17] = [
        Self::Edit,
        Self::Rectangle,
        Self::Ellipse,
        Self::Line,
        Self::Arrow,
        Self::ArrowText,
        Self::Polyline,
        Self::Pen,
        Self::Highlighter,
        Self::Text,
        Self::Number,
        Self::Spotlight,
        Self::Magnify,
        Self::Mosaic,
        Self::Blur,
        Self::Erase,
        Self::Eraser,
    ];

    /// 新建图形的种类；选择与整项删除没有。
    pub fn kind(self) -> Option<Kind> {
        Some(match self {
            Self::Edit | Self::Eraser => return None,
            Self::Rectangle => Kind::Rectangle,
            Self::Ellipse => Kind::Ellipse,
            Self::Line => Kind::Line,
            Self::Arrow | Self::ArrowText => Kind::Arrow,
            Self::Polyline => Kind::Polyline,
            Self::Pen => Kind::Pen,
            Self::Highlighter => Kind::Highlighter,
            Self::Text => Kind::Text,
            Self::Number => Kind::Number,
            Self::Spotlight => Kind::Spotlight,
            Self::Magnify => Kind::Magnify,
            Self::Mosaic => Kind::Mosaic,
            Self::Blur => Kind::Blur,
            Self::Erase => Kind::Erase,
        })
    }

    /// 词典键（中文原文），用于悬停提示。
    pub fn label(self) -> &'static str {
        match self {
            Self::Edit => "选择 / 编辑",
            Self::Rectangle => "矩形",
            Self::Ellipse => "椭圆",
            Self::Line => "直线",
            Self::Arrow => "箭头",
            Self::ArrowText => "箭头文字",
            Self::Polyline => "折线",
            Self::Pen => "画笔",
            Self::Highlighter => "荧光笔",
            Self::Text => "文字",
            Self::Number => "序号",
            Self::Spotlight => "聚光灯",
            Self::Magnify => "放大镜标注",
            Self::Mosaic => "马赛克",
            Self::Blur => "模糊",
            Self::Erase => "局部像素橡皮擦",
            Self::Eraser => "删除整项标注",
        }
    }

    pub fn icon(self) -> &'static [u8] {
        match self {
            Self::Edit => icons::POINTER,
            Self::Rectangle => icons::SQUARE,
            Self::Ellipse => icons::CIRCLE,
            Self::Line => icons::MINUS,
            Self::Arrow => icons::ARROW,
            Self::ArrowText => icons::ARROW_TEXT,
            Self::Polyline => icons::SPLINE,
            Self::Pen => icons::PENCIL,
            Self::Highlighter => icons::HIGHLIGHTER,
            Self::Text => icons::TYPE,
            Self::Number => icons::NUMBER,
            Self::Spotlight => icons::FOCUS,
            Self::Magnify => icons::ZOOM,
            Self::Mosaic => icons::GRID,
            Self::Blur => icons::DROPLETS,
            Self::Erase => icons::ERASER,
            Self::Eraser => icons::SQUARE_X,
        }
    }

    /// 笔刷、折线、序号与聚光灯保持连续绘制，不优先选中已有图形。
    fn draws_over(self) -> bool {
        matches!(
            self,
            Self::Pen | Self::Highlighter | Self::Erase | Self::Polyline | Self::Number | Self::Spotlight
        )
    }
}

/// 折叠模式按用途合并工具；每组显示最近使用的工具，
/// 旁边的小箭头展开该组全部工具。
pub const GROUPS: [(&str, &[Tool]); 7] = [
    ("选择 / 编辑", &[Tool::Edit]),
    ("形状", &[Tool::Rectangle, Tool::Ellipse]),
    ("线条", &[Tool::Arrow, Tool::ArrowText, Tool::Line, Tool::Polyline]),
    ("画笔", &[Tool::Pen, Tool::Highlighter]),
    ("文字与序号", &[Tool::Text, Tool::Number]),
    ("遮挡与擦除", &[Tool::Mosaic, Tool::Blur, Tool::Erase, Tool::Eraser]),
    ("强调", &[Tool::Spotlight, Tool::Magnify]),
];

fn group_of(tool: Tool) -> usize {
    GROUPS.iter().position(|(_, tools)| tools.contains(&tool)).unwrap_or(0)
}

/// 截图工具栏是否展开全部工具；进程内各次截图共享，不落盘。
static EXPANDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn expanded() -> bool {
    EXPANDED.load(std::sync::atomic::Ordering::Relaxed)
}

/// 工具栏图标（Lucide，ISC 许可，见 assets/icons/LICENSE-LUCIDE）；以 SVG 数据嵌入，不注册资源路径。
pub mod icons {
    macro_rules! icon {
        ($name:ident, $file:literal) => {
            pub const $name: &[u8] = include_bytes!(concat!("../assets/icons/", $file, ".svg"));
        };
    }
    icon!(POINTER, "mouse-pointer-2");
    icon!(SQUARE, "square");
    icon!(CIRCLE, "circle");
    icon!(MINUS, "minus");
    icon!(ARROW, "arrow-up-right");
    icon!(ARROW_TEXT, "arrow-text");
    icon!(SPLINE, "spline");
    icon!(PENCIL, "pencil");
    icon!(HIGHLIGHTER, "highlighter");
    icon!(TYPE, "type");
    icon!(NUMBER, "list-ordered");
    icon!(FOCUS, "focus");
    icon!(ZOOM, "zoom-in");
    icon!(GRID, "grid-2x2");
    icon!(DROPLETS, "droplets");
    icon!(ERASER, "eraser");
    icon!(SQUARE_X, "square-x");
    icon!(UNDO, "undo-2");
    icon!(REDO, "redo-2");
    icon!(TRASH, "trash");
    icon!(MOVE, "move");
    icon!(SLIDERS, "sliders-horizontal");
    icon!(PIN, "pin");
    icon!(PIN_OFF, "pin-off");
    icon!(SAVE, "save");
    icon!(CLOSE, "x");
    icon!(COPY, "copy");
    icon!(SCAN_TEXT, "scan-text");
    icon!(LANGUAGES, "languages");
    icon!(QR_CODE, "qr-code");
    icon!(VIDEO, "video");
    icon!(PAUSE, "pause");
    icon!(PLAY, "play");
    icon!(FOLDER_OPEN, "folder-open");
    icon!(SCROLL, "scroll-capture");
    icon!(CHEVRON_DOWN, "chevron-down");
    icon!(CHEVRON_UP, "chevron-up");
    icon!(CHEVRONS_RIGHT, "chevrons-right");
    icon!(CHEVRONS_LEFT, "chevrons-left");
    icon!(MONITOR, "monitor");
    icon!(RESELECT, "rotate-ccw");
    icon!(GRIP, "grip-vertical");
    icon!(APP_WINDOW, "app-window");
    icon!(CAST, "cast");
    icon!(CHECK, "check");
    icon!(INFO, "info");
    icon!(ARROW_END, "move-right");
    icon!(ARROW_BOTH, "move-horizontal");
    icon!(ARROW_START, "move-left");
    icon!(ARROW_DIMENSION, "dimension");
    icon!(ARROW_TIP_OPEN, "arrow-tip-open");
    icon!(ARROW_TIP_SOLID, "arrow-tip-solid");
    icon!(ARROW_TIP_OUTLINE, "arrow-tip-outline");
    icon!(SECTOR, "ellipse-sector");
    icon!(RING, "ellipse-ring");
    icon!(PIPETTE, "pipette");
    icon!(BRUSH, "brush");
    icon!(PALETTE, "palette");
}

/// 样式条“圆角”按钮使用的半径（原图物理像素）。
pub const ROUNDED_RADIUS: f64 = 12.0;

/// 当前样式；选中图形时同步为该图形的样式。
#[derive(Clone, Debug)]
pub struct Style {
    /// 颜色板上的颜色。文字开启背景时它是背景框颜色，字色由它推导（见 [`paint_text`]）。
    pub color: String,
    /// 线宽；文字为描边宽度。
    pub width: f64,
    pub opacity: f64,
    pub magnification: f64,
    pub font_size: f64,
    pub font_family: String,
    /// 线型、箭头、填充、圆角在切换工具后保留，只作用于支持它们的图形。
    pub line_style: LineStyle,
    pub arrow_heads: ArrowHeads,
    pub arrow_tip: ArrowTip,
    pub fill: Fill,
    pub corner_radius: f64,
    /// 椭圆的扇形与圆环参数（含义见 [`Annotation`]），0 为关闭；由样式条的形态按钮切换。
    pub arc_start: f64,
    pub arc_sweep: f64,
    pub inner_ratio: f64,
    pub text_background: bool,
    pub text_outline: bool,
    /// 文字的合成粗体与斜体（见 `Annotation::bold`）。
    pub bold: bool,
    pub italic: bool,
    /// 荧光笔、局部擦除、马赛克与模糊（两者共用）各自选用的范围形状，切换工具后各自保留。
    pub highlight_region: Region,
    pub erase_region: Region,
    pub filter_region: Region,
    /// 马赛克、模糊画笔形态的笔刷直径。
    pub brush: f64,
    pub blend: Blend,
    /// 折线的平滑与端点。
    pub smooth: bool,
    pub caps: Caps,
    pub number_style: NumberStyle,
    pub badge: Badge,
}

impl Style {
    pub fn ellipse_form(&self) -> EllipseForm {
        EllipseForm::of(self.arc_sweep, self.inner_ratio)
    }

    /// 该工具当前选用的范围形状（具体形态，不是 `Natural`）；不支持换形状的工具返回 `Natural`。
    pub fn region(&self, kind: Kind) -> Region {
        let chosen = match kind {
            Kind::Highlighter => self.highlight_region,
            Kind::Erase => self.erase_region,
            Kind::Mosaic | Kind::Blur => self.filter_region,
            _ => return Region::Natural,
        };
        if kind.regions().contains(&chosen) { chosen } else { kind.regions()[0] }
    }

    fn set_region(&mut self, kind: Kind, region: Region) {
        match kind {
            Kind::Highlighter => self.highlight_region = region,
            Kind::Erase => self.erase_region = region,
            Kind::Mosaic | Kind::Blur => self.filter_region = region,
            _ => {}
        }
    }
}

/// 写进数据的范围形状：与该工具原有形态相同时写 `Natural`，旧版本也能读。
fn stored_region(kind: Kind, region: Region) -> Region {
    if kind.regions().first() == Some(&region) { Region::Natural } else { region }
}

/// 按下时的修饰键（宿主按平台换算）：`draw` 强制叠加绘制（Alt），`copy` 拖动复制已有标注（Ctrl/⌘），
/// `shift` 角度、正方形吸附与画笔直线段。
#[derive(Clone, Copy, Debug, Default)]
pub struct Mods {
    pub draw: bool,
    pub copy: bool,
    pub shift: bool,
}

/// 样式条“扇形”按钮的默认参数：从正上方顺时针扫过四分之三圈。
pub const SECTOR_START: f64 = 270.0;
pub const SECTOR_SWEEP: f64 = 270.0;
/// 样式条“圆环”按钮的默认内外半径比。
pub const RING_RATIO: f64 = 0.6;

/// 椭圆的形态。扇形角度与圆环粗细用选中图形上的手柄调整；环形扇区只能由数据得到，样式条上不高亮任何形态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EllipseForm {
    Full,
    Sector,
    Ring,
    /// 扇形与圆环同时开启。
    Both,
}

impl EllipseForm {
    fn of(sweep: f64, inner: f64) -> Self {
        match (sweep > 0.0, inner > 0.0) {
            (false, false) => Self::Full,
            (true, false) => Self::Sector,
            (false, true) => Self::Ring,
            (true, true) => Self::Both,
        }
    }

    /// 切换到该形态后的 `(起始角, 扫角, 半径比)`：已经是扇形或圆环的保留原有角度与粗细。
    fn apply(self, start: f64, sweep: f64, inner: f64) -> (f64, f64, f64) {
        let sector = if sweep > 0.0 { (start, sweep) } else { (SECTOR_START, SECTOR_SWEEP) };
        let ring = if inner > 0.0 { inner } else { RING_RATIO };
        match self {
            Self::Full => (0.0, 0.0, 0.0),
            Self::Sector => (sector.0, sector.1, 0.0),
            Self::Ring => (0.0, 0.0, ring),
            Self::Both => (sector.0, sector.1, ring),
        }
    }
}

impl Default for Style {
    fn default() -> Self {
        Self {
            color: "#ef4444".into(),
            width: 3.0,
            opacity: 1.0,
            magnification: 2.0,
            font_size: 24.0,
            font_family: "sans".into(),
            line_style: LineStyle::Solid,
            arrow_heads: ArrowHeads::End,
            arrow_tip: ArrowTip::Open,
            fill: Fill::None,
            corner_radius: 0.0,
            arc_start: 0.0,
            arc_sweep: 0.0,
            inner_ratio: 0.0,
            text_background: false,
            text_outline: false,
            bold: false,
            italic: false,
            highlight_region: Region::Brush,
            erase_region: Region::Brush,
            filter_region: Region::Rectangle,
            brush: 32.0,
            blend: Blend::Normal,
            smooth: false,
            caps: Caps::Plain,
            number_style: NumberStyle::Decimal,
            badge: Badge::Circle,
        }
    }
}

/// 样式修改；一次只改一项。
#[derive(Clone, Debug, PartialEq)]
pub enum StylePatch {
    Color(String),
    Width(f64),
    Opacity(f64),
    Magnification(f64),
    FontSize(f64),
    FontFamily(String),
    LineStyle(LineStyle),
    ArrowHeads(ArrowHeads),
    ArrowTip(ArrowTip),
    Fill(Fill),
    CornerRadius(f64),
    EllipseForm(EllipseForm),
    /// 旋转角归零。
    ResetRotation,
    TextBackground(bool),
    TextOutline(bool),
    Bold(bool),
    Italic(bool),
    /// 只作用于新画的标注：已有标注换形状要改几何，不在样式条里做。
    Region(Region),
    Brush(f64),
    Blend(Blend),
    Smooth(bool),
    Caps(Caps),
    NumberStyle(NumberStyle),
    Badge(Badge),
}

/// 文字的三种颜色都由颜色板上的一种颜色推导，样式条只需一组色块：
/// 开背景时它填充背景框，字色取黑白中对比更强者（与序号一致），否则它就是字色；描边取字色的对比色。
/// 结果写成显式的字色、背景色、描边色，渲染与导出不依赖这条规则。
pub fn paint_text(shape: &mut Annotation, color: &str, background: bool, outline: bool) {
    if background {
        shape.background = Some(color.to_owned());
        shape.color = annotations::contrast(color);
    } else {
        shape.background = None;
        shape.color = color.to_owned();
    }
    shape.outline = outline.then(|| annotations::contrast(&shape.color));
}

/// 文字输入框的字色与底色（`rgb`、`rgba`）：有背景框时用背景色垫底，输入时就能看清对比色的字；
/// 否则沿用半透明白底。三个宿主（截图、贴图、录屏标注）共用。
pub fn text_input_colors(shape: &Annotation) -> (u32, u32) {
    let parse = |color: &str| u32::from_str_radix(color.trim_start_matches('#'), 16).ok();
    let text = parse(&shape.color).unwrap_or(0xef4444);
    let background = shape.background.as_deref().and_then(parse).map_or(0xffffff18, |c| (c << 8) | 0xff);
    (text, background)
}

/// 文字输入框跟随草稿的粗体、斜体，输入时就能看出效果；导出用合成字形，粗细与倾斜略有差别。
pub fn text_input_font<E: Styled>(element: E, shape: &Annotation) -> E {
    let element = if shape.bold { element.font_weight(FontWeight::BOLD) } else { element };
    if shape.italic { element.italic() } else { element }
}

#[derive(Clone, Copy)]
enum Mode {
    Draw,
    Move,
    Resize(Handle),
    /// Shift 拖动直线或箭头的线身：曲线参数 t 处跟着鼠标弯曲。
    Bend(f64),
    /// Ctrl/⌘ 拖动已有标注：原标注不动，拖出一份副本，松开时追加。
    Copy,
}

struct Gesture {
    start: Point,
    shape: Annotation,
    mode: Mode,
    /// 移动前允许的抖动，避免单击选中时产生 1 像素位移。
    threshold: f64,
    /// 按住 Shift 画直线段时，直线段起点在 `points` 中的下标；松开 Shift 后从直线段终点继续手绘。
    anchor: Option<usize>,
}

/// 正在输入的文字。`shape.start` 为输入框左上角；`index` 为重新编辑的已有文字。
#[derive(Clone)]
pub struct TextDraft {
    /// 每次开始输入递增；界面据此判断现有输入框是否属于当前草稿，避免沿用上一段文字的输入框。
    pub id: u64,
    pub shape: Annotation,
    pub index: Option<usize>,
    /// 箭头文字：先画箭头，再输入文字，两层一起提交。
    pub arrow: Option<Annotation>,
}

/// 栅格化完成后如何写回。
#[derive(Clone)]
enum Target {
    Append,
    Replace(usize),
    /// 箭头文字：箭头与文字一起追加，文字按箭头中点水平居中。
    ArrowText(Annotation),
    /// 修改样式；聚光灯颜色/透明度同步到全部亮区。
    Restyle(usize),
    /// 删除第 `removed` 项序号并补号：`indices` 依次是 `shape` 与 `extra` 在原数组中的下标。
    Renumber { removed: usize, indices: Vec<usize> },
}

/// 交给宿主在后台执行的栅格化任务。
#[derive(Clone)]
pub struct Job {
    generation: u64,
    target: Target,
    pub shape: Annotation,
    /// 同一步里一起栅格化的其他标注（删除后补号的各个序号），与 `shape` 用同一组字体。
    pub extra: Vec<Annotation>,
    pub crop: Bounds,
    pub preserve: bool,
}

/// 栅格化结果：`shape` 与 `extra` 一一对应。
pub struct Done {
    pub shape: Annotation,
    pub extra: Vec<Annotation>,
}

impl From<Annotation> for Done {
    fn from(shape: Annotation) -> Self {
        Self { shape, extra: Vec::new() }
    }
}

impl Job {
    /// 需要读取的字体族（文字）与是否需要粗体（序号）；滤镜不需要字体。
    pub fn fonts(&self) -> Option<(Option<String>, bool)> {
        match self.shape.kind {
            Kind::Text => Some((self.shape.font_family.clone(), false)),
            Kind::Number => Some((None, true)),
            _ => None,
        }
    }

    /// 在后台线程执行：读取字体（需要时）并栅格化。
    pub fn run(&self, source: &RgbaImage, user_font: Option<Vec<u8>>) -> Result<Done, String> {
        let fonts = match self.fonts() {
            Some((family, bold)) => raster::Fonts::system(user_font, family.as_deref(), bold)?,
            None => raster::Fonts {
                sans: Vec::new(),
                serif: None,
                mono: None,
                bold: None,
            },
        };
        let shape = raster::rasterize(&self.shape, source, self.crop, &fonts, self.preserve)?;
        let extra = self
            .extra
            .iter()
            .map(|s| raster::rasterize(s, source, self.crop, &fonts, self.preserve))
            .collect::<Result<_, _>>()?;
        Ok(Done { shape, extra })
    }
}

pub struct Editor {
    history: History,
    pub tool: Tool,
    pub selected: Option<usize>,
    pub style: Style,
    /// 正在绘制或编辑的图形（预览用）。
    pub draft: Option<Annotation>,
    pub text: Option<TextDraft>,
    /// 最近一次文字草稿的编号（见 TextDraft::id）。
    text_serial: u64,
    gesture: Option<Gesture>,
    pub crop: Bounds,
    pub pending: bool,
    pub error: Option<String>,
    /// 撤销历史每次变化加一；预览图层据此判断是否需要重绘。
    pub version: u64,
    /// 草稿每次变化加一。
    pub draft_version: u64,
    /// 丢弃过期的栅格化结果（撤销、取消或重置之后）。
    generation: u64,
    /// 折叠工具栏中展开下拉的分组。
    pub open_group: Option<usize>,
    /// 各分组最近使用的工具。
    group_tools: [Tool; 7],
    /// 吸管：下一次在画面上单击时取该处颜色作为当前颜色，不绘制。
    pub picking: bool,
    /// 色板菜单（添加当前颜色、复制 / 导入色板、恢复默认）是否展开。
    pub palette_open: bool,
}

impl Editor {
    pub fn new(crop: Bounds, shapes: Vec<Annotation>) -> Self {
        Self {
            history: History::new(shapes),
            tool: Tool::Edit,
            selected: None,
            style: Style::default(),
            draft: None,
            text: None,
            gesture: None,
            crop,
            pending: false,
            error: None,
            version: 0,
            draft_version: 0,
            generation: 0,
            text_serial: 0,
            open_group: None,
            group_tools: GROUPS.map(|(_, tools)| tools[0]),
            picking: false,
            palette_open: false,
        }
    }

    pub fn shapes(&self) -> &[Annotation] {
        self.history.present()
    }
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }
    /// 正在绘制、拖动或输入文字。
    pub fn interacting(&self) -> bool {
        self.draft.is_some() || self.text.is_some()
    }
    /// 正在拖动选中的图形（预览时从底层图层中排除它）。
    pub fn editing_index(&self) -> Option<usize> {
        self.gesture
            .as_ref()
            .filter(|g| !matches!(g.mode, Mode::Draw | Mode::Copy))
            .and(self.selected)
    }

    fn touch_draft(&mut self) {
        self.draft_version = self.draft_version.wrapping_add(1);
    }

    fn commit(&mut self, shapes: Vec<Annotation>) {
        if shapes.iter().filter_map(|s| s.raster.as_ref()).map(String::len).sum::<usize>() > 8_000_000 {
            self.error = Some("文字和滤镜数据总量过大，请删除部分标注。".into());
            return;
        }
        self.history.commit(shapes);
        self.version += 1;
    }

    /// 替换全部标注并清空历史（贴图变换后标注坐标已变，旧历史不再适用）。
    pub fn reset(&mut self, shapes: Vec<Annotation>) {
        self.generation += 1;
        self.history = History::new(shapes);
        self.selected = None;
        self.pending = false;
        self.abort();
        self.error = None;
        self.version += 1;
    }

    /// 放弃当前手势与草稿，保留已提交图层。
    pub fn abort(&mut self) {
        self.gesture = None;
        self.draft = None;
        self.text = None;
        self.touch_draft();
    }

    fn locked(&self) -> bool {
        self.pending
    }

    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index.filter(|&i| i < self.shapes().len());
        if let Some(s) = self.selected.map(|i| self.shapes()[i].clone()) {
            // 有背景框的文字，颜色板上选中的是背景色（字色由它推导）。
            self.style.color = s.background.clone().unwrap_or_else(|| s.color.clone());
            self.style.width = s.width;
            self.style.opacity = s.opacity;
            self.style.magnification = s.magnification.unwrap_or(2.0);
            self.style.font_size = s.font_size.unwrap_or(24.0);
            self.style.font_family = s.font_family.clone().unwrap_or_else(|| "sans".into());
            // 线型、箭头、填充等只从带这些属性的图形同步：选中一段文字不会把上次选的虚线清回实线。
            if s.kind.has_line_style() {
                self.style.line_style = s.line_style;
            }
            if s.kind == Kind::Arrow {
                self.style.arrow_heads = s.arrow_heads;
                self.style.arrow_tip = s.arrow_tip;
            }
            if s.kind.has_fill() {
                self.style.fill = s.fill;
            }
            if s.kind == Kind::Rectangle {
                self.style.corner_radius = s.corner_radius;
            }
            if s.kind == Kind::Ellipse {
                (self.style.arc_start, self.style.arc_sweep, self.style.inner_ratio) = (s.arc_start, s.arc_sweep, s.inner_ratio);
            }
            if s.kind == Kind::Text {
                self.style.text_background = s.background.is_some();
                self.style.text_outline = s.outline.is_some();
                (self.style.bold, self.style.italic) = (s.bold, s.italic);
            }
            match s.kind {
                Kind::Highlighter => self.style.blend = s.blend,
                Kind::Polyline => (self.style.smooth, self.style.caps) = (s.smooth, s.caps),
                Kind::Number => (self.style.number_style, self.style.badge) = (s.number_style, s.badge),
                Kind::Mosaic | Kind::Blur if s.brush > 0.0 => self.style.brush = s.brush,
                _ => {}
            }
        }
    }

    /// 切换工具并套用该工具的默认样式（荧光笔宽而半透明、聚光灯沿用已有亮区等）。
    pub fn set_tool(&mut self, tool: Tool) {
        if self.locked() || self.interacting() {
            return;
        }
        self.tool = tool;
        self.selected = None;
        self.error = None;
        self.open_group = None;
        self.picking = false;
        self.palette_open = false;
        self.group_tools[group_of(tool)] = tool;
        match tool {
            Tool::Highlighter => {
                self.style.width = 20.0;
                self.style.opacity = 0.35;
            }
            Tool::Spotlight => {
                let existing = self
                    .shapes()
                    .iter()
                    .find(|s| matches!(s.kind, Kind::Spotlight))
                    .map(|s| (s.color.clone(), s.opacity));
                let (color, opacity) = existing.unwrap_or(("#000000".into(), 0.7));
                self.style.color = color;
                self.style.opacity = opacity;
                self.style.width = 3.0;
            }
            Tool::Erase => {
                self.style.width = 24.0;
                self.style.opacity = 1.0;
            }
            Tool::Mosaic | Tool::Blur => {
                self.style.width = 16.0;
                self.style.opacity = 1.0;
            }
            _ => {
                if matches!(self.style.color.as_str(), "#000000") {
                    self.style.color = Style::default().color;
                }
                self.style.width = 3.0;
                self.style.opacity = 1.0;
            }
        }
        // 按类型记忆的颜色：上次给这类标注选过颜色就沿用（聚光灯沿用已有亮区，遮挡滤镜没有颜色）。
        if let Some(kind) = tool.kind().filter(|k| !matches!(k, Kind::Spotlight | Kind::Mosaic | Kind::Blur | Kind::Erase)) {
            if let Some(color) = prefs().kind_color(kind) {
                self.style.color = color.to_owned();
            }
        }
    }

    /// 记住这类标注最近用的颜色（新画或改色时）。
    fn remember_color(&self, kind: Kind) {
        if matches!(kind, Kind::Spotlight | Kind::Mosaic | Kind::Blur | Kind::Erase) {
            return;
        }
        let color = self.style.color.clone();
        update_prefs(|p| {
            if p.kind_color(kind) == prefs::normalize_color(&color).as_deref() {
                return false;
            }
            p.remember_color(kind, &color);
            true
        });
    }

    /// 吸管取到颜色：设为当前颜色（有选中标注或正在输入文字时一并改它们），退出吸管。
    pub fn pick(&mut self, rgb: [u8; 3]) -> Option<Job> {
        self.picking = false;
        let color = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
        self.style(StylePatch::Color(color))
    }

    /// 选中图形上命中的手柄。`tolerance` 是宿主按约 6 个屏幕像素换算的原图距离，
    /// 旋转手柄离上边四倍于它（约 24 个屏幕像素，与 [`selection_overlay`] 一致）。
    pub fn handle_at(&self, p: Point, tolerance: f64) -> Option<Handle> {
        let shape = self.shapes().get(self.selected?)?;
        let near = |q: Point| (p.x - q.x).abs() <= tolerance && (p.y - q.y).abs() <= tolerance;
        edit::handles(shape, tolerance * 4.0).into_iter().find(|(_, q)| near(*q)).map(|(h, _)| h)
    }

    /// 某点是否落在已有图形上（宿主据此决定交给编辑器还是选区）。
    pub fn hit(&self, p: Point, tolerance: f64) -> Option<usize> {
        edit::hit_test(self.shapes(), p, tolerance, true, true)
    }

    /// 命中的直线或箭头（文字、滤镜等不在此列）。
    fn curve_at(&self, p: Point, tolerance: f64) -> Option<usize> {
        self.hit(p, tolerance).filter(|&i| edit::curved(self.shapes()[i].kind))
    }

    /// 按住 Shift 按下：命中直线或箭头时选中它，随后的拖动从按下处把线身弯成曲线，不必对准弯曲手柄。
    /// 未命中时返回 false，宿主照常处理（绘制、选区等）。
    pub fn begin_bend(&mut self, p: Point, tolerance: f64) -> bool {
        self.open_group = None;
        if self.locked() || self.interacting() {
            return false;
        }
        let p = self.crop.clamp(p);
        let Some(index) = self.curve_at(p, tolerance) else {
            return false;
        };
        self.select(Some(index));
        let shape = self.shapes()[index].clone();
        self.gesture = Some(Gesture {
            start: p,
            mode: Mode::Bend(edit::nearest_t(&shape, p)),
            shape: shape.clone(),
            threshold: 0.0,
            anchor: None,
        });
        self.draft = Some(shape);
        self.touch_draft();
        true
    }

    /// 双击弯曲的直线或箭头恢复为直线（一步历史）；未命中曲线时返回 false，宿主照常处理双击。
    pub fn straighten_at(&mut self, p: Point, tolerance: f64) -> bool {
        if self.locked() || self.interacting() {
            return false;
        }
        let Some(index) = self.curve_at(p, tolerance).filter(|&i| self.shapes()[i].control.is_some()) else {
            return false;
        };
        let shape = edit::straighten(&self.shapes()[index]);
        self.apply(Target::Replace(index), shape);
        self.select(Some(index));
        true
    }

    /// 按下：命中手柄则缩放；选择工具或绘制几何图形时命中已有图形则选中并准备移动；否则开始绘制。
    /// `mods.draw`（Alt）时总是绘制；`mods.copy`（Ctrl/⌘）按在已有标注上时拖出副本。
    /// 整项删除序号后需要补号时返回栅格化任务，宿主照常在后台执行。
    pub fn begin(&mut self, p: Point, tolerance: f64, handle: Option<Handle>, mods: Mods) -> Option<Job> {
        self.open_group = None;
        self.palette_open = false;
        if self.locked() {
            return None;
        }
        let p = self.crop.clamp(p);
        if self.tool == Tool::Polyline {
            if let Some(draft) = self.draft.as_mut() {
                if draft.points.len() < MAX_POINTS {
                    // Shift 让新的一段从上一点按 45° 吸附。
                    let last = draft.points.last().copied().unwrap_or(p);
                    let p = if mods.shift { self.crop.clamp(edit::snap_direction(last, p)) } else { p };
                    draft.points.push(p);
                    draft.end = p;
                }
                self.touch_draft();
                return None;
            }
        }
        if self.interacting() {
            return None;
        }
        let direct = !mods.draw && !self.tool.draws_over();
        let index = if handle.is_some() {
            self.selected
        } else {
            edit::hit_test(
                self.shapes(),
                p,
                tolerance,
                self.tool != Tool::Eraser,
                self.tool != Tool::Eraser,
            )
        };
        // Ctrl/⌘ 按在已有标注上：拖出副本（任何绘制工具下都可以，不必先切到选择工具）。
        let copy = mods.copy && handle.is_none() && self.tool != Tool::Eraser && index.is_some();
        if copy && self.shapes().len() >= MAX_SHAPES {
            self.error = Some("最多支持 100 个标注。".into());
            return None;
        }
        if handle.is_some()
            || copy
            || matches!(self.tool, Tool::Eraser | Tool::Edit)
            || (direct && index.is_some())
        {
            self.select(index);
            let selected = self.selected?;
            if self.tool == Tool::Eraser {
                return self.remove();
            }
            let shape = self.shapes()[selected].clone();
            let mode = match handle {
                Some(handle) => Mode::Resize(handle),
                None if copy => Mode::Copy,
                None => Mode::Move,
            };
            self.gesture = Some(Gesture { start: p, shape: shape.clone(), mode, threshold: tolerance / 2.0, anchor: None });
            self.draft = Some(shape);
            self.touch_draft();
            return None;
        }
        let reserve = if self.tool == Tool::ArrowText { 2 } else { 1 };
        if self.shapes().len() + reserve > MAX_SHAPES {
            self.error = Some("最多支持 100 个标注。".into());
            return None;
        }
        let kind = self.tool.kind()?;
        self.selected = None;
        let mut shape = Annotation {
            kind,
            start: p,
            end: p,
            color: self.style.color.clone(),
            width: self.style.width,
            opacity: self.style.opacity,
            magnification: None,
            points: vec![],
            text: None,
            font_size: None,
            font_family: None,
            raster: None,
            // 波浪线只用于直线、折线与箭头；其他描边图形选了波浪线时按实线画。
            line_style: match self.style.line_style {
                LineStyle::Wavy if !kind.wavy() => LineStyle::Solid,
                style if kind.has_line_style() => style,
                _ => LineStyle::Solid,
            },
            arrow_heads: if kind == Kind::Arrow { self.style.arrow_heads } else { ArrowHeads::End },
            arrow_tip: if kind == Kind::Arrow { self.style.arrow_tip } else { ArrowTip::Open },
            control: None,
            control2: None,
            fill: if kind.has_fill() { self.style.fill } else { Fill::None },
            corner_radius: if kind == Kind::Rectangle { self.style.corner_radius } else { 0.0 },
            rotation: 0.0,
            arc_start: if kind == Kind::Ellipse { self.style.arc_start } else { 0.0 },
            arc_sweep: if kind == Kind::Ellipse { self.style.arc_sweep } else { 0.0 },
            inner_ratio: if kind == Kind::Ellipse { self.style.inner_ratio } else { 0.0 },
            background: None,
            outline: None,
            bold: false,
            italic: false,
            region: stored_region(kind, self.style.region(kind)),
            brush: 0.0,
            blend: if kind == Kind::Highlighter { self.style.blend } else { Blend::Normal },
            smooth: kind == Kind::Polyline && self.style.smooth,
            caps: if kind == Kind::Polyline { self.style.caps } else { Caps::Plain },
            number_style: if kind == Kind::Number { self.style.number_style } else { NumberStyle::Decimal },
            badge: if kind == Kind::Number { self.style.badge } else { Badge::Circle },
        };
        if matches!(kind, Kind::Mosaic | Kind::Blur) && annotations::region(&shape) == Region::Brush {
            shape.brush = self.style.brush.clamp(annotations::MIN_BRUSH, annotations::MAX_BRUSH);
        }
        match kind {
            Kind::Magnify => shape.magnification = Some(self.style.magnification),
            Kind::Number => {
                let c = self.crop;
                let size = 36.0_f64.min(c.width).min(c.height);
                let value = edit::next_number(self.shapes());
                if value > 999 || size < 12.0 {
                    self.error = Some(
                        if value > 999 { "序号最多为 999。" } else { "选区太小，无法放置序号。" }.into(),
                    );
                    return None;
                }
                let x = edit::clamp(p.x - size / 2.0, c.x, c.right() - size);
                let y = edit::clamp(p.y - size / 2.0, c.y, c.bottom() - size);
                shape.start = Point { x, y };
                shape.end = Point { x: x + size, y: y + size };
                shape.text = Some(value.to_string());
            }
            Kind::Text => {
                self.start_text(p, None);
                return None;
            }
            _ if annotations::uses_points(&shape) => shape.points = vec![p],
            _ => {}
        }
        self.remember_color(kind);
        self.draft = Some(shape.clone());
        if kind != Kind::Polyline {
            self.gesture = Some(Gesture { start: p, shape, mode: Mode::Draw, threshold: 0.0, anchor: None });
        }
        self.touch_draft();
        None
    }

    /// 放置空输入框；靠近右/下边缘时让出可输入的空间。
    fn start_text(&mut self, p: Point, arrow: Option<Annotation>) {
        let c = self.crop;
        let line = (self.style.font_size * 1.3 + 4.0).ceil();
        let start = Point {
            x: p.x.min(c.x + (c.width - 120.0).max(0.0)),
            y: p.y.min(c.y + (c.height - line).max(0.0)),
        };
        self.text_serial += 1;
        let color = arrow.as_ref().map_or(self.style.color.clone(), |a| a.color.clone());
        let mut shape = Annotation {
            kind: Kind::Text,
            start,
            end: start,
            color: color.clone(),
            width: self.style.width,
            opacity: self.style.opacity,
            magnification: None,
            points: vec![],
            text: Some(String::new()),
            font_size: Some(self.style.font_size),
            font_family: Some(self.style.font_family.clone()),
            raster: None,
            line_style: LineStyle::Solid,
            arrow_heads: ArrowHeads::End,
            arrow_tip: Default::default(),
            control: None,
            control2: None,
            fill: Fill::None,
            corner_radius: 0.0,
            rotation: 0.0,
            arc_start: 0.0,
            arc_sweep: 0.0,
            inner_ratio: 0.0,
            background: None,
            outline: None,
            bold: false,
            italic: false,
            region: Default::default(),
            brush: 0.0,
            blend: Default::default(),
            smooth: false,
            caps: Default::default(),
            number_style: Default::default(),
            badge: Default::default(),
        };
        paint_text(&mut shape, &color, self.style.text_background, self.style.text_outline);
        (shape.bold, shape.italic) = (self.style.bold, self.style.italic);
        if arrow.is_none() {
            self.remember_color(Kind::Text);
        }
        self.text = Some(TextDraft {
            id: self.text_serial,
            shape,
            index: None,
            arrow,
        });
        self.error = None;
        self.touch_draft();
    }

    /// 重新编辑已有文字（双击）。取消或失败都不改原图层。
    pub fn edit_text(&mut self, index: usize) {
        if self.locked() || self.interacting() {
            return;
        }
        let Some(shape) = self.shapes().get(index).filter(|s| matches!(s.kind, Kind::Text)).cloned() else {
            return;
        };
        self.select(Some(index));
        self.text_serial += 1;
        // 输入框按无装饰文字摆放：起点先移到字形处，提交时 finish_text 再退回同样距离，
        // 有背景框或描边的文字反复编辑也不会逐次向右下漂移。
        let (dx, dy) = raster::decoration_offset(&shape);
        let start = Point { x: shape.start.x + dx, y: shape.start.y + dy };
        self.text = Some(TextDraft {
            id: self.text_serial,
            shape: Annotation { raster: None, start, end: start, ..shape },
            index: Some(index),
            arrow: None,
        });
        self.touch_draft();
    }

    /// 拖动。`shift`：直线与箭头按 45° 吸附，框类图形拖成正方形 / 正圆，画笔类画出吸附角度的直线段。
    pub fn drag(&mut self, p: Point, shift: bool) {
        if self.locked() {
            return;
        }
        let p = self.crop.clamp(p);
        let Some(gesture) = self.gesture.as_mut() else {
            return;
        };
        let Some(draft) = self.draft.as_ref() else {
            return;
        };
        let next = match gesture.mode {
            Mode::Move | Mode::Copy => {
                if (p.x - gesture.start.x).hypot(p.y - gesture.start.y) < gesture.threshold {
                    return;
                }
                edit::move_shape(&gesture.shape, p.x - gesture.start.x, p.y - gesture.start.y, self.crop)
            }
            Mode::Resize(handle) => edit::resize_shape(&gesture.shape, handle, p, self.crop),
            Mode::Bend(t) => edit::bend_shape(&gesture.shape, t, p.x - gesture.start.x, p.y - gesture.start.y),
            // 按住 Shift：从按下 Shift 时的最后一点拉出吸附角度的直线段，随鼠标替换段终点；
            // 松开 Shift 后从段终点继续手绘。
            Mode::Draw if !draft.points.is_empty() && shift => {
                let anchor = *gesture.anchor.get_or_insert(draft.points.len() - 1);
                let mut next = draft.clone();
                next.points.truncate(anchor + 1);
                let end = self.crop.clamp(edit::snap_direction(next.points[anchor], p));
                next.points.push(end);
                next.end = end;
                next
            }
            Mode::Draw if !draft.points.is_empty() => {
                gesture.anchor = None;
                let last = *draft.points.last().unwrap_or(&p);
                if (p.x - last.x).hypot(p.y - last.y) < 1.0 || draft.points.len() >= MAX_POINTS {
                    return;
                }
                let mut next = draft.clone();
                next.points.push(p);
                next.end = p;
                next
            }
            Mode::Draw if matches!(draft.kind, Kind::Number | Kind::Text) => return,
            Mode::Draw if shift && edit::uses_endpoints(draft.kind) => {
                Annotation { end: self.crop.clamp(edit::snap_direction(draft.start, p)), ..draft.clone() }
            }
            Mode::Draw if shift => Annotation { end: self.crop.clamp(edit::snap_square(draft.start, p)), ..draft.clone() },
            Mode::Draw => Annotation { end: p, ..draft.clone() },
        };
        self.draft = Some(next);
        self.touch_draft();
    }

    /// 松开（或 Enter 完成折线）。需要栅格化时返回任务，交给宿主在后台执行。
    pub fn finish(&mut self, polyline: bool) -> Option<Job> {
        if self.text.is_some() {
            self.gesture = None;
            return None;
        }
        if self.locked() || (self.tool == Tool::Polyline && !polyline && self.gesture.is_none()) {
            return None;
        }
        let mut shape = self.draft.clone()?;
        let copying = self.gesture.as_ref().is_some_and(|g| matches!(g.mode, Mode::Copy));
        let editing = self.selected.is_some()
            && self.gesture.as_ref().is_some_and(|g| !matches!(g.mode, Mode::Draw));
        let index = self.selected;
        if editing {
            // 副本没拖动（单击）时不追加，与原标注重合的副本没有意义。
            if let Some(original) = index.and_then(|i| self.shapes().get(i)) {
                if edit::same_shape(&shape, original) {
                    self.gesture = None;
                    self.draft = None;
                    self.touch_draft();
                    return None;
                }
            }
        }
        let dx = (shape.end.x - shape.start.x).abs();
        let dy = (shape.end.y - shape.start.y).abs();
        let pathless = !annotations::uses_points(&shape);
        let area = matches!(
            shape.kind,
            Kind::Rectangle
                | Kind::Ellipse
                | Kind::Text
                | Kind::Number
                | Kind::Spotlight
                | Kind::Magnify
        ) || (pathless && matches!(shape.kind, Kind::Mosaic | Kind::Blur | Kind::Highlighter | Kind::Erase));
        // 单击即可落下的路径：擦除点与画笔形态的遮挡。
        let dot = matches!(shape.kind, Kind::Erase | Kind::Mosaic | Kind::Blur) && !pathless;
        let too_small = if editing {
            area && (dx < 1.0 || dy < 1.0)
        } else if dot {
            false
        } else if !shape.points.is_empty() || shape.kind == Kind::Polyline {
            shape.points.len() < 2
        } else if matches!(shape.kind, Kind::Line | Kind::Arrow) {
            dx.hypot(dy) < 1.0
        } else {
            dx < 1.0 || dy < 1.0
        };
        if too_small {
            self.abort();
            return None;
        }
        // 手绘笔迹松开时平滑一次，去掉手抖（见 edit::smooth_points）。
        if !editing && matches!(shape.kind, Kind::Pen | Kind::Highlighter) && !pathless {
            shape.points = edit::smooth_points(&shape.points);
            shape.end = *shape.points.last().unwrap_or(&shape.end);
        }
        if !editing && self.tool == Tool::ArrowText && shape.kind == Kind::Arrow {
            // 松开箭头后转为文字输入；两层输入完成才统一提交。
            self.gesture = None;
            self.draft = None;
            let mid = Point {
                x: (shape.start.x + shape.end.x) / 2.0 - 90.0_f64.min(self.crop.width / 2.0),
                y: (shape.start.y + shape.end.y) / 2.0 - (self.style.font_size * 1.3 + 4.0).ceil() / 2.0,
            };
            self.start_text(self.crop.clamp(mid), Some(shape));
            return None;
        }
        if !editing && shape.kind == Kind::Magnify {
            match edit::magnifier_lens(edit::bounds(&shape), shape.magnification.unwrap_or(2.0), self.crop) {
                Ok(lens) => shape = edit::with_bounds(&shape, lens),
                Err(error) => {
                    self.error = Some(error);
                    self.abort();
                    return None;
                }
            }
        }
        // 画笔形态的遮挡按笔刷外扩后可能伸出可编辑范围，起止点裁回范围内（录屏实时滤镜按它取样）。
        if !editing && edit::is_raster(shape.kind) {
            let b = edit::bounds(&shape);
            let c = self.crop;
            let (x, y) = (b.x.max(c.x), b.y.max(c.y));
            let clipped = Bounds { x, y, width: (b.right().min(c.right()) - x).max(0.0), height: (b.bottom().min(c.bottom()) - y).max(0.0) };
            shape = edit::with_bounds(&shape, clipped);
        }
        let target = match (editing, index) {
            (true, Some(i)) if !copying => Target::Replace(i),
            _ => Target::Append,
        };
        if raster::needs_raster(&shape, editing) {
            self.gesture = None;
            return Some(self.job(shape, self.crop, false, target));
        }
        self.apply(target, shape);
        self.abort();
        // 副本放下后选中它，可以接着拖动或再复制。
        if copying {
            self.select(Some(self.shapes().len() - 1));
        }
        None
    }

    fn job(&mut self, shape: Annotation, crop: Bounds, preserve: bool, target: Target) -> Job {
        self.pending = true;
        self.error = None;
        Job {
            generation: self.generation,
            target,
            shape,
            extra: Vec::new(),
            crop,
            preserve,
        }
    }

    fn apply(&mut self, target: Target, shape: Annotation) {
        let mut next = self.shapes().to_vec();
        match target {
            Target::Append => next.push(shape),
            Target::Replace(i) if i < next.len() => next[i] = shape,
            Target::Replace(_) => return,
            Target::ArrowText(arrow) => {
                let b = edit::bounds(&shape);
                let c = self.crop;
                let x = edit::clamp((arrow.start.x + arrow.end.x) / 2.0 - b.width / 2.0, c.x, c.right() - b.width);
                next.push(arrow);
                next.push(edit::with_bounds(&shape, Bounds { x, ..b }));
            }
            Target::Restyle(i) if i < next.len() => {
                let spotlight = matches!(next[i].kind, Kind::Spotlight);
                for (j, s) in next.iter_mut().enumerate() {
                    if spotlight && matches!(s.kind, Kind::Spotlight) {
                        s.color = shape.color.clone();
                        s.opacity = shape.opacity;
                    } else if j == i {
                        *s = shape.clone();
                    }
                }
            }
            Target::Restyle(_) | Target::Renumber { .. } => return,
        }
        self.commit(next);
    }

    /// 后台栅格化完成。过期结果（期间撤销、取消或重置）丢弃；失败保留原图层并显示错误。
    pub fn complete(&mut self, job: Job, result: Result<Done, String>) {
        if job.generation != self.generation {
            return;
        }
        self.pending = false;
        match result {
            Ok(Done { shape, extra }) => {
                // 删除序号并补号：换上重新栅格化的序号，再删掉原项，一步历史。
                if let Target::Renumber { removed, indices } = &job.target {
                    let mut next = self.shapes().to_vec();
                    for (&i, s) in indices.iter().zip(std::iter::once(shape).chain(extra)) {
                        if i < next.len() {
                            next[i] = s;
                        }
                    }
                    if *removed < next.len() {
                        next.remove(*removed);
                        self.commit(next);
                    }
                    self.selected = None;
                    self.abort();
                    return;
                }
                let restyle = matches!(job.target, Target::Restyle(_));
                self.apply(job.target, shape);
                if restyle {
                    self.select(self.selected);
                } else {
                    self.abort();
                }
            }
            Err(error) => {
                self.error = Some(error);
                // 文字失败保留输入框，允许修改后重试；其他草稿放弃。
                if self.text.is_none() {
                    self.abort();
                }
            }
        }
    }

    /// 输入完成：空文字时只提交箭头文字的箭头；否则返回栅格化任务。
    pub fn finish_text(&mut self, value: &str) -> Option<Job> {
        if self.locked() {
            return None;
        }
        let draft = self.text.clone()?;
        if value.trim().is_empty() {
            if let Some(arrow) = draft.arrow {
                self.apply(Target::Append, arrow);
            }
            self.abort();
            return None;
        }
        if value.chars().count() > 500 {
            self.error = Some("文字最多 500 个字符。".into());
            return None;
        }
        // 背景框与描边加大了四周留白：起点向左上退回同样距离，字形落在输入框里的位置。
        let c = self.crop;
        let (dx, dy) = raster::decoration_offset(&draft.shape);
        let start = Point {
            x: (draft.shape.start.x - dx).max(c.x),
            y: (draft.shape.start.y - dy).max(c.y),
        };
        let rotated = draft.index.and_then(|i| self.shapes().get(i)).filter(|s| s.rotation != 0.0).cloned();
        let (shape, crop) = if let Some(original) = rotated {
            // 旋转的文字保持原来的中心重新排版（见 raster::rasterize），可用宽度为整个选区。
            let shape = Annotation { text: Some(value.to_owned()), start: original.start, end: original.end, ..draft.shape.clone() };
            (shape, Bounds { width: c.width.min(2048.0), ..c })
        } else {
            let shape = Annotation {
                text: Some(value.to_owned()),
                start,
                end: start,
                ..draft.shape.clone()
            };
            // 文字从输入框左上角起排，可用宽度为到选区右边缘的距离（最多 2048）。
            let crop = Bounds {
                x: shape.start.x,
                y: shape.start.y,
                width: (c.right() - shape.start.x).min(2048.0),
                height: c.bottom() - shape.start.y,
            };
            (shape, crop)
        };
        let target = match (draft.index, draft.arrow) {
            (Some(i), _) => Target::Replace(i),
            (None, Some(arrow)) => Target::ArrowText(arrow),
            (None, None) => Target::Append,
        };
        Some(self.job(shape, crop, false, target))
    }

    /// Esc：放弃输入，保留已提交图层。
    pub fn cancel_text(&mut self) {
        if self.text.is_some() {
            self.generation += 1;
            self.pending = false;
            self.error = None;
            self.abort();
        }
    }

    /// 修改样式：输入中只改草稿；选中图形时改该图形（必要时重新栅格化）；聚光灯同步整组。
    pub fn style(&mut self, patch: StylePatch) -> Option<Job> {
        if self.locked() {
            return None;
        }
        if let StylePatch::Magnification(zoom) = patch {
            if !zoom.is_finite() || !(2.0..=4.0).contains(&zoom) {
                self.error = Some("放大倍数须为 2～4。".into());
                return None;
            }
        }
        let s = &mut self.style;
        match &patch {
            StylePatch::Color(color) => s.color = color.clone(),
            StylePatch::Width(width) => s.width = width.clamp(1.0, 64.0),
            StylePatch::Opacity(opacity) => s.opacity = *opacity,
            StylePatch::Magnification(zoom) => s.magnification = *zoom,
            StylePatch::FontSize(size) => s.font_size = size.clamp(8.0, 128.0),
            StylePatch::FontFamily(family) => s.font_family = family.clone(),
            StylePatch::LineStyle(value) => s.line_style = *value,
            StylePatch::ArrowHeads(value) => s.arrow_heads = *value,
            StylePatch::ArrowTip(value) => s.arrow_tip = *value,
            StylePatch::Fill(value) => s.fill = *value,
            StylePatch::CornerRadius(radius) => s.corner_radius = radius.clamp(0.0, annotations::MAX_CORNER_RADIUS),
            StylePatch::EllipseForm(form) => {
                (s.arc_start, s.arc_sweep, s.inner_ratio) = form.apply(s.arc_start, s.arc_sweep, s.inner_ratio);
            }
            StylePatch::ResetRotation => {}
            StylePatch::TextBackground(on) => s.text_background = *on,
            StylePatch::TextOutline(on) => s.text_outline = *on,
            StylePatch::Bold(on) => s.bold = *on,
            StylePatch::Italic(on) => s.italic = *on,
            StylePatch::Region(region) => {
                if let Some(kind) = self.tool.kind() {
                    s.set_region(kind, *region);
                }
            }
            StylePatch::Brush(size) => s.brush = size.clamp(annotations::MIN_BRUSH, annotations::MAX_BRUSH),
            StylePatch::Blend(value) => s.blend = *value,
            StylePatch::Smooth(on) => s.smooth = *on,
            StylePatch::Caps(value) => s.caps = *value,
            StylePatch::NumberStyle(value) => s.number_style = *value,
            StylePatch::Badge(value) => s.badge = *value,
        }
        if let StylePatch::Color(_) = patch {
            let kind = if self.text.is_some() {
                Some(Kind::Text)
            } else {
                self.selected.and_then(|i| self.shapes().get(i)).map(|s| s.kind).or(self.tool.kind())
            };
            if let Some(kind) = kind {
                self.remember_color(kind);
            }
        }
        let style = self.style.clone();
        let crop = self.crop;
        // 只改图形支持的属性；不支持时图形不变，随后的 same_shape 判断会直接返回，不产生空的历史步骤。
        let restyle = |shape: &mut Annotation| match &patch {
            StylePatch::Color(_) | StylePatch::TextBackground(_) | StylePatch::TextOutline(_)
                if shape.kind == Kind::Text =>
            {
                paint_text(shape, &style.color, style.text_background, style.text_outline)
            }
            StylePatch::Color(_) => shape.color = style.color.clone(),
            StylePatch::Width(_) => shape.width = style.width,
            StylePatch::Opacity(_) => shape.opacity = style.opacity,
            StylePatch::Magnification(_) => shape.magnification = Some(style.magnification),
            StylePatch::FontSize(_) => shape.font_size = Some(style.font_size),
            StylePatch::FontFamily(_) => shape.font_family = Some(style.font_family.clone()),
            StylePatch::LineStyle(LineStyle::Wavy) if !shape.kind.wavy() => {}
            StylePatch::LineStyle(_) if shape.kind.has_line_style() => shape.line_style = style.line_style,
            // 笔刷变粗变细后范围随之变化，起止点重新按笔迹外扩（滤镜随后重新取样）。
            StylePatch::Brush(_) if shape.brush > 0.0 => {
                shape.brush = style.brush;
                *shape = edit::with_bounds(shape, edit::bounds(shape));
            }
            StylePatch::Blend(_) if shape.kind == Kind::Highlighter => shape.blend = style.blend,
            StylePatch::Smooth(_) if shape.kind == Kind::Polyline => shape.smooth = style.smooth,
            StylePatch::Caps(_) if shape.kind == Kind::Polyline => shape.caps = style.caps,
            StylePatch::NumberStyle(_) if shape.kind == Kind::Number => shape.number_style = style.number_style,
            StylePatch::Badge(_) if shape.kind == Kind::Number => shape.badge = style.badge,
            StylePatch::ArrowHeads(_) if shape.kind == Kind::Arrow => shape.arrow_heads = style.arrow_heads,
            StylePatch::ArrowTip(_) if shape.kind == Kind::Arrow => shape.arrow_tip = style.arrow_tip,
            StylePatch::Fill(_) if shape.kind.has_fill() => shape.fill = style.fill,
            StylePatch::CornerRadius(_) if shape.kind == Kind::Rectangle => shape.corner_radius = style.corner_radius,
            // 选中的扇形改回扇形时保留它自己的角度，而不是套用样式里的默认值。
            StylePatch::EllipseForm(form) if shape.kind == Kind::Ellipse => {
                (shape.arc_start, shape.arc_sweep, shape.inner_ratio) =
                    form.apply(shape.arc_start, shape.arc_sweep, shape.inner_ratio);
            }
            StylePatch::Bold(_) if shape.kind == Kind::Text => shape.bold = style.bold,
            StylePatch::Italic(_) if shape.kind == Kind::Text => shape.italic = style.italic,
            StylePatch::ResetRotation if shape.kind.rotatable() => {
                shape.rotation = 0.0;
                *shape = edit::fit_unrotated(shape, crop);
            }
            StylePatch::LineStyle(_)
            | StylePatch::ArrowHeads(_)
            | StylePatch::ArrowTip(_)
            | StylePatch::Fill(_)
            | StylePatch::CornerRadius(_)
            | StylePatch::EllipseForm(_)
            | StylePatch::ResetRotation
            | StylePatch::TextBackground(_)
            | StylePatch::TextOutline(_)
            | StylePatch::Bold(_)
            | StylePatch::Italic(_)
            | StylePatch::Region(_)
            | StylePatch::Brush(_)
            | StylePatch::Blend(_)
            | StylePatch::Smooth(_)
            | StylePatch::Caps(_)
            | StylePatch::NumberStyle(_)
            | StylePatch::Badge(_) => {}
        };
        if let Some(text) = self.text.as_mut() {
            if self.gesture.is_none() {
                restyle(&mut text.shape);
                self.error = None;
                self.touch_draft();
            }
            return None;
        }
        if self.interacting() {
            return None;
        }
        let Some(index) = self.selected.filter(|&i| i < self.shapes().len()) else {
            // 未选中时聚光灯工具的颜色/透明度直接作用于已有亮区（一步历史）。
            if self.tool == Tool::Spotlight
                && matches!(patch, StylePatch::Color(_) | StylePatch::Opacity(_))
                && self.shapes().iter().any(|s| matches!(s.kind, Kind::Spotlight))
            {
                let next = self
                    .shapes()
                    .iter()
                    .cloned()
                    .map(|mut s| {
                        if matches!(s.kind, Kind::Spotlight) {
                            s.color = style.color.clone();
                            s.opacity = style.opacity;
                        }
                        s
                    })
                    .collect();
                self.commit(next);
            }
            return None;
        };
        let original = self.shapes()[index].clone();
        // 遮挡滤镜固定不透明；序号/聚光灯没有线宽。
        if matches!(original.kind, Kind::Mosaic | Kind::Blur | Kind::Erase)
            && matches!(patch, StylePatch::Color(_) | StylePatch::Opacity(_))
        {
            return None;
        }
        let mut shape = original.clone();
        restyle(&mut shape);
        if original.kind != Kind::Magnify {
            shape.magnification = original.magnification;
        }
        if original.kind != Kind::Text {
            shape.font_size = original.font_size;
            shape.font_family = original.font_family.clone();
        }
        if edit::same_shape(&shape, &original) {
            return None;
        }
        if original.kind == Kind::Magnify {
            if let StylePatch::Magnification(zoom) = patch {
                // 改倍率时保持被放大的内容不变，由它重新展开镜框。
                match edit::magnifier_source(&original)
                    .and_then(|source| edit::magnifier_lens(source, zoom, self.crop))
                {
                    Ok(lens) => shape = edit::with_bounds(&shape, lens),
                    Err(error) => {
                        self.error = Some(error);
                        return None;
                    }
                }
            }
        }
        // 粗体、斜体改变字形与排版，和字号、字体一样要重新排版，不能只换色。
        let font = matches!(
            patch,
            StylePatch::FontSize(_) | StylePatch::FontFamily(_) | StylePatch::Bold(_) | StylePatch::Italic(_)
        );
        // 有装饰的文字三层颜色烤在同一张图里，开关装饰或改色都要重新排版（见 raster::rasterize）。
        let decorated = shape.kind == Kind::Text && (raster::decorated(&original) || raster::decorated(&shape));
        let mut crop = self.crop;
        // 旋转的文字由栅格化以中心为锚点重新摆放（见 raster::rasterize），不按留白平移起点。
        if shape.kind == Kind::Text && shape.rotation == 0.0 {
            // 字形停在原处：装饰或字号改变了四周留白时，起点反向移动同样距离，框和描边向四周展开或收回。
            let (ox, oy) = raster::decoration_offset(&original);
            let (nx, ny) = raster::decoration_offset(&shape);
            shape = edit::map_shape(&shape, |p| Point { x: p.x + ox - nx, y: p.y + oy - ny });
            if decorated && !font {
                // 只改颜色或装饰时从原起点换行：多行文字不会因为可用宽度变大而重排、整体左移。
                let x = shape.start.x.max(crop.x);
                crop = Bounds { x, width: crop.right() - x, ..crop };
            }
        }
        let needs = match shape.kind {
            // 不透明度在合成时才乘上，旋转在合成时才转动字形，文字图片都不必重画。
            Kind::Text => !matches!(patch, StylePatch::Opacity(_) | StylePatch::ResetRotation),
            Kind::Number => matches!(patch, StylePatch::Color(_) | StylePatch::NumberStyle(_) | StylePatch::Badge(_)),
            Kind::Mosaic | Kind::Blur | Kind::Magnify => true,
            _ => false,
        };
        if needs {
            return Some(self.job(shape, crop, !(font || decorated), Target::Restyle(index)));
        }
        self.apply(Target::Restyle(index), shape);
        self.select(Some(index));
        None
    }

    /// 工具栏自身的界面状态（分组下拉、展开/折叠、吸管、色板与笔尖）。
    /// 笔尖与滚轮调不透明度会改选中标注，需要重新栅格化时返回任务。
    pub fn ui(&mut self, action: UiAction) -> Option<Job> {
        match action {
            UiAction::OpenGroup(index) => {
                self.open_group = if self.open_group == Some(index) { None } else { Some(index) };
            }
            UiAction::ToggleExpanded => {
                EXPANDED.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                self.open_group = None;
            }
            UiAction::Pick => {
                if !self.locked() {
                    self.picking = !self.picking;
                    self.palette_open = false;
                }
            }
            UiAction::Palette => {
                self.palette_open = !self.palette_open;
                self.picking = false;
            }
            UiAction::UseTip(index) => {
                if let Some(width) = prefs().tips.get(index).copied() {
                    return self.style(StylePatch::Width(width));
                }
            }
            UiAction::SaveTip(index) => {
                let width = self.style.width;
                update_prefs(|p| match p.tips.get_mut(index) {
                    Some(tip) if *tip != width => {
                        *tip = width;
                        true
                    }
                    _ => false,
                });
            }
            UiAction::AddColor => {
                let color = self.style.color.clone();
                if !update_prefs(|p| p.add_color(&color)) {
                    // 色板上限见 prefs::MAX_COLORS（16 色）。
                    self.error = Some("色板已有该颜色或已满（最多 16 色）。".into());
                }
                self.palette_open = false;
            }
            UiAction::RemoveColor(index) => {
                update_prefs(|p| p.remove_color(index));
            }
            UiAction::MoveColor(from, to) => {
                update_prefs(|p| p.move_color(from, to));
            }
            UiAction::ResetPalette => {
                update_prefs(|p| {
                    let colors = Prefs::default().colors;
                    let changed = p.colors != colors;
                    p.colors = colors;
                    changed
                });
                self.palette_open = false;
            }
            UiAction::ImportPalette(text) => {
                match prefs::parse_palette(&text) {
                    Ok(colors) => {
                        update_prefs(|p| {
                            let changed = p.colors != colors;
                            p.colors = colors;
                            changed
                        });
                        self.error = None;
                    }
                    Err(error) => self.error = Some(error),
                }
                self.palette_open = false;
            }
            UiAction::OpacityStep(step) => {
                // 滚轮微调不透明度：每格 5%，范围与校验一致（5%～100%）。
                let next = ((self.style.opacity + step) * 20.0).round() / 20.0;
                return self.style(StylePatch::Opacity(next.clamp(0.05, 1.0)));
            }
        }
        None
    }

    /// 删除选中的标注。删的是序号且后面还有更大的序号时补号：返回栅格化任务，
    /// 完成后删除与补号作为一步历史提交（见 [`Editor::complete`]）。
    pub fn remove(&mut self) -> Option<Job> {
        if self.locked() || self.interacting() {
            return None;
        }
        let index = self.selected.take()?;
        let mut next = self.shapes().to_vec();
        if index >= next.len() {
            return None;
        }
        let mut renumbered = edit::renumber_after_removal(&next, index);
        if renumbered.is_empty() {
            next.remove(index);
            self.commit(next);
            return None;
        }
        let (indices, mut shapes): (Vec<usize>, Vec<Annotation>) = renumbered.drain(..).unzip();
        let first = shapes.remove(0);
        let mut job = self.job(first, self.crop, false, Target::Renumber { removed: index, indices });
        job.extra = shapes;
        Some(job)
    }

    pub fn clear(&mut self) {
        if self.locked() || self.interacting() || self.shapes().is_empty() {
            return;
        }
        self.commit(Vec::new());
        self.selected = None;
    }

    /// 追加一组已校验的标注，作为一步撤销（贴图把选中的文字转成荧光笔时使用）；返回是否已提交。
    pub fn append(&mut self, shapes: Vec<Annotation>) -> bool {
        if self.locked() || self.interacting() || shapes.is_empty() {
            return false;
        }
        let mut next = self.shapes().to_vec();
        next.extend(shapes);
        let version = self.version;
        self.commit(next);
        self.selected = None;
        self.version != version
    }

    pub fn undo(&mut self) {
        if !self.locked() && !self.interacting() && self.history.undo() {
            self.selected = None;
            self.version += 1;
        }
    }

    pub fn redo(&mut self) {
        if !self.locked() && !self.interacting() && self.history.redo() {
            self.selected = None;
            self.version += 1;
        }
    }

    /// 方向键平移选中图形 1 像素（Shift 10 像素）；返回是否处理（需要重新取样的滤镜返回任务）。
    pub fn nudge(&mut self, dx: f64, dy: f64) -> (bool, Option<Job>) {
        let Some(index) = self.selected.filter(|&i| i < self.shapes().len()) else {
            return (false, None);
        };
        if self.locked() || self.interacting() {
            return (true, None);
        }
        let shape = self.shapes()[index].clone();
        self.gesture = Some(Gesture {
            start: shape.start,
            shape: shape.clone(),
            mode: Mode::Move,
            threshold: 0.0,
            anchor: None,
        });
        self.draft = Some(edit::move_shape(&shape, dx, dy, self.crop));
        (true, self.finish(false))
    }
}

/// 预览图层：底层（已提交、未在拖动的图形）缓存到历史变化为止；草稿只在其外接范围内绘制。
/// 聚光灯与局部擦除影响整层，拖动时与底层合并重绘。被替换的图像放进 `retired`，
/// 由宿主调用 `cx.drop_image` 释放 GPU 纹理。
#[derive(Default)]
pub struct Layers {
    base: Option<(LayerKey, Layer)>,
    draft: Option<(u64, Layer)>,
    retired: Vec<Arc<RenderImage>>,
    /// 标注所在的底图（与标注同一套原图坐标）：正片叠底的荧光笔据此算出与导出一致的颜色。
    /// 录屏标注下面是实时画面，没有底图，正片叠底预览按普通叠加显示（录像里仍按实际画面相乘）。
    backdrop: Option<Arc<RgbaImage>>,
}

#[derive(Clone, PartialEq)]
struct LayerKey {
    version: u64,
    excluded: Option<usize>,
    crop: (i64, i64, u32, u32),
    /// 合并草稿时为草稿版本。
    merged: Option<u64>,
    /// 见 [`Layers::backdrop_key`]。
    backdrop: Option<usize>,
}

/// 一张预览图与其在原图中的位置（物理像素）。
#[derive(Clone)]
pub struct Layer {
    pub image: Arc<RenderImage>,
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
}

fn pixel_rect(b: Bounds) -> (i64, i64, u32, u32) {
    let x = b.x.floor() as i64;
    let y = b.y.floor() as i64;
    let right = b.right().ceil() as i64;
    let bottom = b.bottom().ceil() as i64;
    (x, y, (right - x).max(0) as u32, (bottom - y).max(0) as u32)
}

fn to_layer(mut image: RgbaImage, rect: (i64, i64, u32, u32)) -> Layer {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Layer {
        image: Arc::new(RenderImage::new(vec![image::Frame::new(image)])),
        x: rect.0,
        y: rect.1,
        width: rect.2,
        height: rect.3,
    }
}

fn draw(shapes: &[Annotation], rect: (i64, i64, u32, u32), backdrop: Option<&RgbaImage>) -> Option<RgbaImage> {
    if rect.2 == 0 || rect.3 == 0 || shapes.is_empty() {
        return None;
    }
    let mut image = RgbaImage::new(rect.2, rect.3);
    let origin = Point { x: rect.0 as f64, y: rect.1 as f64 };
    // 只有正片叠底需要底图；层上 (x, y) 对应底图 (x + rect.x, y + rect.y)。
    let multiply = shapes.iter().any(|s| s.blend == Blend::Multiply);
    let result = match backdrop.filter(|_| multiply) {
        Some(image_below) => {
            let backdrop = annotations::Backdrop { image: image_below, dx: rect.0, dy: rect.1 };
            annotations::render_over(&mut image, shapes, origin, backdrop)
        }
        None => annotations::render(&mut image, shapes, origin),
    };
    match result {
        Ok(()) => Some(image),
        Err(error) => {
            crate::logging::event("gpui.annotation_preview_failed").message(&error).warn();
            None
        }
    }
}

/// 栅格类草稿还没有像素数据（刚拖出的马赛克区域等）时不能交给 render，改画虚线框。
pub fn drawable(shape: &Annotation) -> bool {
    !edit::is_raster(shape.kind) || shape.raster.is_some()
}

impl Layers {
    pub fn base(&self) -> Option<&Layer> {
        self.base.as_ref().map(|(_, layer)| layer)
    }
    pub fn draft(&self) -> Option<&Layer> {
        self.draft.as_ref().map(|(_, layer)| layer)
    }
    pub fn take_retired(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.retired)
    }

    pub fn with_backdrop(image: Arc<RgbaImage>) -> Self {
        Self { backdrop: Some(image), ..Self::default() }
    }

    /// 设置底图（宿主打开或替换图片时调用）。只有含正片叠底的底层依赖它，下次 `update` 时才按新底图重绘。
    pub fn set_backdrop(&mut self, image: Option<Arc<RgbaImage>>) {
        self.backdrop = image;
    }

    /// 底层键里的底图标识：底层含正片叠底时为底图地址，换底图即重绘；不含时为 None，换底图不重绘。
    fn backdrop_key(&self, multiply: bool) -> Option<usize> {
        self.backdrop.as_ref().filter(|_| multiply).map(|image| Arc::as_ptr(image) as usize)
    }

    /// 按编辑器状态更新图层；未变化时不重绘。
    pub fn update(&mut self, editor: &Editor) {
        let crop = pixel_rect(editor.crop);
        let excluded = editor.editing_index();
        let draft = editor.draft.as_ref().filter(|d| drawable(d));
        // 正片叠底的草稿要压在已有标注上相乘，和聚光灯、擦除一样与底层合并重绘。
        let merged = draft.filter(|d| matches!(d.kind, Kind::Spotlight | Kind::Erase) || d.blend == Blend::Multiply);
        let multiply = merged.is_some_and(|d| d.blend == Blend::Multiply)
            || editor.shapes().iter().any(|s| s.blend == Blend::Multiply);
        let key = LayerKey {
            version: editor.version,
            excluded,
            crop,
            merged: merged.map(|_| editor.draft_version),
            backdrop: self.backdrop_key(multiply),
        };
        if self.base.as_ref().map(|(k, _)| k) != Some(&key) {
            let mut shapes: Vec<Annotation> = editor
                .shapes()
                .iter()
                .enumerate()
                // 录制中的实时滤镜不带像素（编码线程逐帧取样），预览跳过，由宿主画范围框。
                .filter(|(i, s)| Some(*i) != excluded && drawable(s))
                .map(|(_, s)| s.clone())
                .collect();
            if let Some(d) = merged {
                shapes.push(d.clone());
            }
            let layer = draw(&shapes, crop, self.backdrop.as_deref()).map(|image| to_layer(image, crop));
            if let Some((_, old)) = self.base.take() {
                self.retired.push(old.image);
            }
            self.base = layer.map(|layer| (key, layer));
        }
        let wanted = draft.filter(|_| merged.is_none());
        if wanted.is_none() {
            if let Some((_, old)) = self.draft.take() {
                self.retired.push(old.image);
            }
            return;
        }
        if self.draft.as_ref().is_some_and(|(v, _)| *v == editor.draft_version) {
            return;
        }
        let shape = wanted.expect("checked above");
        // 线宽与箭头翼会超出外接矩形；按线宽外扩后裁到可编辑范围。
        let b = edit::bounds(shape);
        let pad = shape.width * 4.0 + 12.0;
        let grown = Bounds {
            x: (b.x - pad).max(editor.crop.x),
            y: (b.y - pad).max(editor.crop.y),
            width: 0.0,
            height: 0.0,
        };
        let grown = Bounds {
            width: ((b.right() + pad).min(editor.crop.right()) - grown.x).max(0.0),
            height: ((b.bottom() + pad).min(editor.crop.bottom()) - grown.y).max(0.0),
            ..grown
        };
        let rect = pixel_rect(grown);
        let layer = draw(std::slice::from_ref(shape), rect, self.backdrop.as_deref()).map(|image| to_layer(image, rect));
        if let Some((_, old)) = self.draft.take() {
            self.retired.push(old.image);
        }
        self.draft = layer.map(|layer| (editor.draft_version, layer));
    }

    /// 宿主关闭时释放全部纹理。
    pub fn clear(&mut self) {
        if let Some((_, layer)) = self.base.take() {
            self.retired.push(layer.image);
        }
        if let Some((_, layer)) = self.draft.take() {
            self.retired.push(layer.image);
        }
    }
}

/// 工具栏与样式条发出的操作。
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Tool(Tool),
    Ui(UiAction),
    Undo,
    Redo,
    Delete,
    Clear,
    Style(StylePatch),
}

#[derive(Clone, Debug, PartialEq)]
pub enum UiAction {
    OpenGroup(usize),
    ToggleExpanded,
    /// 开关吸管。
    Pick,
    /// 开关色板菜单。
    Palette,
    /// 单击笔尖：用它的粗细；右键：把当前粗细存进该笔尖。
    UseTip(usize),
    SaveTip(usize),
    AddColor,
    RemoveColor(usize),
    /// 拖动色块排序：从第一个位置移到第二个位置。
    MoveColor(usize, usize),
    ResetPalette,
    /// 导入分享的色板文本（宿主从剪贴板读出）。
    ImportPalette(String),
    /// 滚轮微调不透明度，正数更不透明。
    OpacityStep(f64),
}

const OPACITIES: [f64; 4] = [1.0, 0.7, 0.35, 0.15];

/// 界面色随主题变化（见 `theme.rs`）。
pub fn surface() -> u32 {
    crate::theme::c().surface
}
pub fn border() -> u32 {
    crate::theme::c().border
}
pub fn text() -> u32 {
    crate::theme::c().text
}
pub fn muted() -> u32 {
    crate::theme::c().muted
}
pub fn hover() -> u32 {
    crate::theme::c().hover
}
pub fn active_bg() -> u32 {
    crate::theme::c().active_bg
}
pub fn active_fg() -> u32 {
    crate::theme::c().active_fg
}
/// 工具行与样式条高度（逻辑像素）。
pub const ROW_HEIGHT: f32 = 40.0;
pub const OPTIONS_HEIGHT: f32 = 36.0;

pub fn icon(data: &'static [u8], color: u32) -> Icon {
    Icon::default().data(data).size_4().text_color(rgb(color))
}

/// 图标按钮；`pressed` 为选中态，`disabled` 时不响应点击。
pub fn icon_button(
    id: impl Into<ElementId>,
    data: &'static [u8],
    tooltip: String,
    pressed: bool,
    disabled: bool,
) -> Stateful<Div> {
    let color = if pressed { active_fg() } else { text() };
    let mut button = div()
        .id(id)
        .size(px(30.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .child(icon(data, color))
        .tooltip(move |_, cx| cx.new(|_| Tooltip(tooltip.clone().into())).into());
    if pressed {
        button = button.bg(rgb(active_bg()));
    }
    if disabled {
        button = button.opacity(0.4);
    } else {
        button = button.cursor_pointer().hover(|s| s.bg(rgb(hover())));
    }
    button
}

/// 极简悬停提示视图。
pub struct Tooltip(pub SharedString);
impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // 提示框：浅色主题深底浅字，深色主题反过来。
        let (bg, fg) = if crate::theme::dark() { (0xf6f8faf2, 0x1f2328) } else { (0x1f2328f2, 0xf6f8fa) };
        div()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(rgba(bg))
            .shadow_md()
            .text_size(px(12.0))
            .line_height(relative(1.45))
            .text_color(rgb(fg))
            .child(self.0.clone())
    }
}

pub fn divider() -> Div {
    div().flex_none().w(px(1.0)).h(px(18.0)).mx(px(5.0)).bg(rgb(border()))
}

fn text_button(id: impl Into<ElementId>, label: String, pressed: bool) -> Stateful<Div> {
    let mut b = div()
        .id(id)
        .h(px(24.0))
        .px(px(6.0))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .text_xs()
        .text_color(rgb(if pressed { active_fg() } else { text() }))
        .hover(|s| s.bg(rgb(hover())))
        .child(label);
    if pressed {
        b = b.bg(rgb(active_bg()));
    }
    b
}

/// 样张按钮：用小块示意图表示线型、箭头、填充与圆角，名称放在悬停提示里，样式条不必逐项加文字标签。
fn sample_button(id: impl Into<ElementId>, tooltip: String, pressed: bool, sample: impl IntoElement) -> Stateful<Div> {
    let mut button = div()
        .id(id)
        .size(px(24.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(hover())))
        .child(sample)
        .tooltip(move |_, cx| cx.new(|_| Tooltip(tooltip.clone().into())).into());
    if pressed {
        button = button.bg(rgb(active_bg()));
    }
    button
}

/// 折线“两端圆点”样张：两个圆点夹一段线。
fn caps_dots_sample(color: u32) -> Div {
    let dot = || div().size(px(5.0)).rounded_full().bg(rgb(color));
    div().flex().items_center().child(dot()).child(div().w(px(6.0)).h(px(2.0)).bg(rgb(color))).child(dot())
}

/// 序号外观样张。
fn badge_sample(badge: Badge, color: u32) -> Div {
    let base = div().size(px(13.0)).flex().items_center().justify_center();
    match badge {
        Badge::Circle => base.rounded_full().bg(rgb(color)),
        Badge::Square => base.rounded(px(3.0)).bg(rgb(color)),
        Badge::Ring => base.rounded_full().border_2().border_color(rgb(color)),
        Badge::Bare => base.text_xs().text_color(rgb(color)).child("1"),
    }
}

/// 线型样张：一条实线、三段短划、四个圆点、“划 点 划”或上下错开的短线（波浪），宽度相近，按钮排在一起时对齐。
fn line_sample(style: LineStyle, color: u32) -> Div {
    if style == LineStyle::Wavy {
        return div().flex().items_center().gap(px(0.0)).children(
            [-2.0_f32, 2.0, -2.0, 2.0].into_iter().map(move |dy| div().w(px(3.5)).h(px(2.0)).mt(px(dy)).rounded(px(1.0)).bg(rgb(color))),
        );
    }
    let lengths: &[f32] = match style {
        LineStyle::Solid => &[14.0],
        LineStyle::Dashed => &[4.0, 4.0, 4.0],
        LineStyle::Dotted => &[2.0, 2.0, 2.0, 2.0],
        LineStyle::DashDot | LineStyle::Wavy => &[5.0, 2.0, 5.0],
    };
    div()
        .flex()
        .items_center()
        .gap(px(2.0))
        .children(lengths.iter().map(move |&length| div().w(px(length)).h(px(2.0)).rounded(px(1.0)).bg(rgb(color))))
}

/// 填充与圆角样张：12 像素小方框，填充用底色深浅表示，圆角用方框圆角表示。
fn box_sample(fill: Fill, radius: f32, color: u32) -> Div {
    let square = div().size(px(12.0)).rounded(px(radius)).border_1().border_color(rgb(color));
    match fill {
        Fill::None => square,
        Fill::Translucent => square.bg(rgba((color << 8) | 0x55)),
        Fill::Solid => square.bg(rgb(color)),
    }
}

/// 工具栏所需的上下文：翻译函数与是否禁用。
pub struct ToolbarProps<'a> {
    pub editor: &'a Editor,
    /// `active` 为假时只高亮宿主的“移动/调整选区”按钮（截图的选区模式、贴图的移动模式）。
    pub active: bool,
    pub disabled: bool,
    /// 贴图单行工具栏省去删除/清空按钮（仍可用 Delete 与“图片处理”菜单）。
    pub compact: bool,
    /// 按用途分组显示；`collapsible` 时可切换为全部工具（截图），否则总是分组（贴图）。
    pub grouped: bool,
    pub collapsible: bool,
    /// 分组下拉向上弹出（工具栏在内容下方、下方空间不足时）。
    pub popover_up: bool,
    /// 宿主能在单击处取到画面颜色时显示吸管（录屏标注下面是实时画面，没有可取色的底图）。
    pub can_pick: bool,
    pub text: &'a dyn Fn(&'static str) -> String,
}

type Dispatch<T> = fn(&mut T, Action, &mut Window, &mut Context<T>);

/// 宿主视图与当前窗口：用 `Window::listener_for` 构造点击回调，宿主在渲染时可同时借用自身状态。
pub struct Host<'a, T: 'static> {
    pub view: &'a Entity<T>,
    pub window: &'a Window,
    pub dispatch: Dispatch<T>,
}

fn on<T: 'static>(element: Stateful<Div>, action: Action, enabled: bool, host: &Host<T>) -> Stateful<Div> {
    if !enabled {
        return element;
    }
    let dispatch = host.dispatch;
    element.on_click(host.window.listener_for(host.view, move |this, _: &ClickEvent, window, cx| {
        dispatch(this, action.clone(), window, cx);
    }))
}

/// 点击时才决定发出的操作（需要读写剪贴板的色板分享）；返回 None 时不发出。
fn on_app<T: 'static>(
    element: Stateful<Div>,
    make: impl Fn(&mut App) -> Option<Action> + 'static,
    enabled: bool,
    host: &Host<T>,
) -> Stateful<Div> {
    if !enabled {
        return element;
    }
    let dispatch = host.dispatch;
    element.on_click(host.window.listener_for(host.view, move |this, _: &ClickEvent, window, cx| {
        if let Some(action) = make(cx) {
            dispatch(this, action, window, cx);
        }
    }))
}

/// 右键按下时发出操作（删除色块、保存笔尖）；同时截住事件，不弹出宿主的右键菜单。
fn on_right<T: 'static>(element: Stateful<Div>, action: Action, enabled: bool, host: &Host<T>) -> Stateful<Div> {
    if !enabled {
        return element;
    }
    let dispatch = host.dispatch;
    element.on_mouse_down(
        MouseButton::Right,
        host.window.listener_for(host.view, move |this, _: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            dispatch(this, action.clone(), window, cx);
        }),
    )
}

/// 滚轮微调不透明度（色板与不透明度两组上都可以滚）：向上更不透明，每格 5%。
fn on_opacity_wheel<T: 'static>(element: Div, enabled: bool, host: &Host<T>) -> Div {
    if !enabled {
        return element;
    }
    let dispatch = host.dispatch;
    element.on_scroll(host.window.listener_for(host.view, move |this, event: &ScrollEvent, window, cx| {
        let dy = f32::from(event.delta.pixel_delta(px(20.0)).y);
        if dy.abs() < 1.0 {
            return;
        }
        cx.stop_propagation();
        let step = if dy > 0.0 { 0.05 } else { -0.05 };
        dispatch(this, Action::Ui(UiAction::OpacityStep(step)), window, cx);
    }))
}

/// 拖动色块排序时携带的原位置。
#[derive(Clone, Copy)]
struct SwatchDrag(usize);

/// 拖动中跟随鼠标的色块。
struct SwatchGhost(u32);
impl Render for SwatchGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(18.0)).rounded_full().border_2().border_color(rgb(active_fg())).bg(rgb(self.0))
    }
}

fn hex_color(color: &str) -> u32 {
    u32::from_str_radix(color.trim_start_matches('#'), 16).unwrap_or(0)
}

/// 颜色组：标签、色板（单击取色，右键移出色板，拖动排序，滚轮调不透明度）、吸管与色板菜单。
fn palette_group<T: 'static>(props: &ToolbarProps, host: &Host<T>, enabled: bool) -> Div {
    let e = props.editor;
    let colors = prefs().colors;
    let removable = colors.len() > 1;
    let tip = (props.text)("单击使用；拖动排序；右键移出色板；滚轮调不透明度");
    let mut group = div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .child(div().flex_none().text_xs().text_color(rgb(muted())).child((props.text)("颜色")));
    for (index, color) in colors.iter().enumerate() {
        let current = e.style.color.eq_ignore_ascii_case(color);
        let value = hex_color(color);
        let tip = format!("{color} · {tip}");
        let mut swatch = div()
            .id(("annotation-color", index))
            .size(px(18.0))
            .flex_none()
            .rounded_full()
            .border_2()
            .border_color(rgb(if current { active_fg() } else { border() }))
            .bg(rgb(value))
            .cursor_pointer()
            .tooltip(move |_, cx| cx.new(|_| Tooltip(tip.clone().into())).into());
        if enabled {
            let dispatch = host.dispatch;
            swatch = swatch
                .on_drag(SwatchDrag(index), move |_, _, _, cx| cx.new(|_| SwatchGhost(value)))
                .drag_over::<SwatchDrag>(|style, _, _, _| style.border_color(rgb(active_fg())))
                .on_drop(host.window.listener_for(host.view, move |this, drag: &SwatchDrag, window, cx| {
                    dispatch(this, Action::Ui(UiAction::MoveColor(drag.0, index)), window, cx);
                }));
        }
        let swatch = on(swatch, Action::Style(StylePatch::Color(color.clone())), enabled, host);
        group = group.child(on_right(swatch, Action::Ui(UiAction::RemoveColor(index)), enabled && removable, host));
    }
    if props.can_pick {
        let pick = icon_button("annotation-pick", icons::PIPETTE, (props.text)("吸管：单击画面取色"), e.picking, !enabled).size(px(24.0));
        group = group.child(on(pick, Action::Ui(UiAction::Pick), enabled, host));
    }
    let menu_button = icon_button("annotation-palette", icons::PALETTE, (props.text)("色板"), e.palette_open, !enabled).size(px(24.0));
    group = group.child(on(menu_button, Action::Ui(UiAction::Palette), enabled, host));
    if e.palette_open && enabled {
        let item = |id: &'static str, name: &'static str| {
            div()
                .id(id)
                .h(px(28.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(hover())))
                .text_xs()
                .text_color(rgb(text()))
                .whitespace_nowrap()
                .child((props.text)(name))
        };
        let shared = prefs::format_palette(&colors);
        let menu = div()
            .absolute()
            .right(px(0.0))
            .p(px(4.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(border()))
            .bg(rgb(surface()))
            .shadow_lg()
            .child(on(item("annotation-palette-add", "把当前颜色加入色板"), Action::Ui(UiAction::AddColor), true, host))
            .child(on_app(
                item("annotation-palette-copy", "复制色板（分享给他人）"),
                move |cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(shared.clone()));
                    Some(Action::Ui(UiAction::Palette))
                },
                true,
                host,
            ))
            .child(on_app(
                item("annotation-palette-paste", "从剪贴板导入色板"),
                |cx| {
                    let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                    Some(Action::Ui(UiAction::ImportPalette(text)))
                },
                true,
                host,
            ))
            .child(on(item("annotation-palette-reset", "恢复默认色板"), Action::Ui(UiAction::ResetPalette), true, host));
        let menu = if props.popover_up { menu.bottom(px(30.0)) } else { menu.top(px(30.0)) };
        // 与工具分组下拉一样延后绘制并截住按下，菜单在最上层且不会把按下漏给截图浮层。
        let menu = menu.occlude().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        group = group.child(deferred(menu).with_priority(1));
    }
    on_opacity_wheel(group, enabled, host)
}

/// 笔尖组：5 个保存的粗细，圆点大小示意粗细；单击使用，右键把当前粗细存进该笔尖。
fn tips_group<T: 'static>(props: &ToolbarProps, host: &Host<T>, enabled: bool) -> Div {
    let tips = prefs().tips;
    let width = props.editor.style.width;
    let mut group = div().flex().flex_none().items_center().gap(px(1.0));
    for (index, tip) in tips.into_iter().enumerate() {
        let pressed = (width - tip).abs() < 0.01;
        let dot = (tip as f32).clamp(2.0, 14.0);
        let name = format!("{} {} · {}px · {}", (props.text)("笔尖"), index + 1, tip, (props.text)("右键保存当前粗细"));
        let color = if pressed { active_fg() } else { text() };
        let b = sample_button(("annotation-tip", index), name, pressed, div().size(px(dot)).rounded_full().bg(rgb(color)));
        let b = on(b, Action::Ui(UiAction::UseTip(index)), enabled, host);
        group = group.child(on_right(b, Action::Ui(UiAction::SaveTip(index)), enabled, host));
    }
    group
}

/// 工具行：全部工具 + 撤销/重做/删除/清空；`leading`、`trailing` 由宿主追加（移动按钮、导出动作等）。
pub fn tool_row<T: 'static>(
    props: &ToolbarProps,
    leading: Vec<AnyElement>,
    trailing: Vec<AnyElement>,
    host: &Host<T>,
) -> Div {
    let e = props.editor;
    let locked = props.disabled || e.pending || e.interacting();
    let mut row = div()
        .h(px(ROW_HEIGHT))
        .px(px(5.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(rgb(border()))
        .bg(rgb(surface()))
        .shadow_lg()
        .children(leading);
    if props.grouped {
        for (index, (name, tools)) in GROUPS.into_iter().enumerate() {
            let current = if tools.contains(&e.tool) { e.tool } else { e.group_tools[index] };
            let pressed = props.active && tools.contains(&e.tool);
            let button = icon_button(("annotation-group", index), current.icon(), (props.text)(current.label()), pressed, locked);
            let mut group = div().relative().flex().flex_none().items_center().child(on(button, Action::Tool(current), !locked, host));
            if tools.len() > 1 {
                let trigger = div()
                    .id(("annotation-group-trigger", index))
                    .w(px(14.0))
                    .h(px(30.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .child(icon(if props.popover_up { icons::CHEVRON_UP } else { icons::CHEVRON_DOWN }, muted()).size(px(12.0)))
                    .tooltip({
                        let name = (props.text)(name);
                        move |_, cx| cx.new(|_| Tooltip(name.clone().into())).into()
                    });
                let trigger = if locked { trigger } else { trigger.cursor_pointer().hover(|s| s.bg(rgb(hover()))) };
                group = group.child(on(trigger, Action::Ui(UiAction::OpenGroup(index)), !locked, host));
                if e.open_group == Some(index) && !locked {
                    let mut menu = div()
                        .absolute()
                        .left(px(0.0))
                        .p(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgb(border()))
                        .bg(rgb(surface()))
                        .shadow_lg();
                    menu = if props.popover_up { menu.bottom(px(36.0)) } else { menu.top(px(36.0)) };
                    for (position, tool) in tools.iter().copied().enumerate() {
                        let item = div()
                            .id(("annotation-group-item", index * 8 + position))
                            .h(px(30.0))
                            .px(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(hover())))
                            .bg(rgb(if props.active && e.tool == tool { active_bg() } else { surface() }))
                            .child(icon(tool.icon(), if props.active && e.tool == tool { active_fg() } else { text() }))
                            .child(div().text_xs().text_color(rgb(text())).whitespace_nowrap().child((props.text)(tool.label())));
                        menu = menu.child(on(item, Action::Tool(tool), true, host));
                    }
                    // 下拉向下展开时会盖住紧随其后绘制的样式栏：延后绘制并遮挡下层，保证菜单在最上层且能点到。
                    // 菜单项在松开时触发；按下必须在菜单内截住，否则落到截图浮层上，在选区外会开始重新框选。
                    let menu = menu.occlude().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                    group = group.child(deferred(menu).with_priority(1));
                }
            }
            row = row.child(group);
        }
    } else {
        for (index, tool) in Tool::ALL.into_iter().enumerate() {
            let pressed = props.active && e.tool == tool;
            let button = icon_button(("annotation-tool", index), tool.icon(), (props.text)(tool.label()), pressed, locked);
            row = row.child(on(button, Action::Tool(tool), !locked, host));
        }
    }
    if props.collapsible {
        let label = if props.grouped { "展开全部工具" } else { "折叠相似工具" };
        let toggle = div()
            .id("annotation-expand")
            .w(px(30.0))
            .h(px(30.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(hover())))
            // 双箭头横向指示整行变长/变短，与各工具旁的单箭头下拉区分。
            .child(icon(if props.grouped { icons::CHEVRONS_RIGHT } else { icons::CHEVRONS_LEFT }, text()))
            .tooltip({
                let label = (props.text)(label);
                move |_, cx| cx.new(|_| Tooltip(label.clone().into())).into()
            });
        row = row.child(on(toggle, Action::Ui(UiAction::ToggleExpanded), !locked, host));
    }
    row = row.child(divider());
    let undo = icon_button("annotation-undo", icons::UNDO, (props.text)("撤销 Ctrl/⌘+Z"), false, locked || !e.can_undo());
    row = row.child(on(undo, Action::Undo, !locked && e.can_undo(), host));
    let redo = icon_button("annotation-redo", icons::REDO, (props.text)("重做 Ctrl/⌘+Shift+Z"), false, locked || !e.can_redo());
    row = row.child(on(redo, Action::Redo, !locked && e.can_redo(), host));
    if !props.compact {
    let delete_ok = !locked && e.selected.is_some();
    let delete = icon_button("annotation-delete", icons::TRASH, (props.text)("删除选中标注 Delete"), false, !delete_ok);
    row = row.child(on(delete, Action::Delete, delete_ok, host));
    let clear_ok = !locked && !e.shapes().is_empty();
    let clear = icon_button("annotation-clear", icons::ERASER, (props.text)("清空标注，可撤销恢复"), false, !clear_ok)
        .w_auto()
        .px(px(6.0))
        .gap(px(4.0))
        .child(div().text_size(px(13.0)).text_color(rgb(text())).child((props.text)("清空")));
    row = row.child(on(clear, Action::Clear, clear_ok, host));
    }
    if !trailing.is_empty() {
        row = row.child(divider()).children(trailing);
    }
    row
}

/// 样式条：颜色、粗细/直径/边框、线型、箭头、填充与圆角、倍率、不透明度、字号、字体与文字装饰，
/// 末尾的 info 图标悬停显示当前工具的操作提示；选择工具且未选中图形时返回 None。
/// 只列出当前图形支持的项；贴图工具栏窗口按 [`options_width`] 的估算加宽。
pub fn options_row<T: 'static>(props: &ToolbarProps, host: &Host<T>) -> Option<Div> {
    let e = props.editor;
    if !props.active || (e.tool == Tool::Edit && e.selected.is_none()) {
        return None;
    }
    // 输入文字时样式只作用于文字草稿（箭头文字的箭头已经画好），样式条按文字显示。
    let kind = if e.text.is_some() {
        Some(Kind::Text)
    } else {
        e.selected.and_then(|i| e.shapes().get(i)).map(|s| s.kind).or(e.tool.kind())
    };
    let text_mode = matches!(kind, Some(Kind::Text));
    let filter = matches!(kind, Some(Kind::Mosaic | Kind::Blur | Kind::Erase));
    let number = matches!(kind, Some(Kind::Number));
    let spotlight = matches!(kind, Some(Kind::Spotlight));
    let magnify = matches!(kind, Some(Kind::Magnify));
    let enabled = !props.disabled && !e.pending && (!e.interacting() || e.text.is_some());
    let label = |text: String| div().flex_none().text_xs().text_color(rgb(muted())).child(text);
    let mut row = div()
        .h(px(OPTIONS_HEIGHT))
        .px(px(10.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(rgb(border()))
        .bg(rgb(surface()))
        .shadow_lg();
    if !filter {
        row = row.child(palette_group(props, host, enabled));
    }
    let width_control = |name: &'static str| {
        let width = e.style.width;
        let step = if width >= 10.0 { 4.0 } else { 1.0 };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .child(label((props.text)(name)))
            .child(on(text_button("annotation-width-down", "−".into(), false), Action::Style(StylePatch::Width((width - step).max(1.0))), enabled, host))
            .child(div().w(px(22.0)).flex().justify_center().text_xs().text_color(rgb(text())).child(format!("{width}")))
            .child(on(text_button("annotation-width-up", "+".into(), false), Action::Style(StylePatch::Width((width + step).min(64.0))), enabled, host))
    };
    // 文字的粗细是描边宽度，放在“描边”开关旁边，只在开启描边时出现。
    if !number && !spotlight && !text_mode {
        let name = if magnify {
            "边框"
        } else if matches!(kind, Some(Kind::Erase)) {
            "直径"
        } else {
            "粗细"
        };
        row = row.child(width_control(name));
    }
    let sample = |pressed: bool| if pressed { active_fg() } else { text() };
    let selected = e.selected.and_then(|i| e.shapes().get(i));
    // 线条、形状与笔刷类有 5 个笔尖可存取常用粗细。
    if kind.is_some_and(|k| {
        matches!(k, Kind::Rectangle | Kind::Ellipse | Kind::Line | Kind::Arrow | Kind::Polyline | Kind::Pen | Kind::Highlighter | Kind::Erase)
    }) {
        row = row.child(tips_group(props, host, enabled));
    }
    // 荧光笔、擦除、马赛克与模糊的范围形状，只作用于接下来新画的标注。
    if let Some(kind) = kind.filter(|k| !k.regions().is_empty() && selected.is_none()) {
        let current = e.style.region(kind);
        let mut group = div().flex().flex_none().items_center().gap(px(2.0));
        for (index, value) in kind.regions().iter().copied().enumerate() {
            let (name, data) = match value {
                Region::Rectangle => ("矩形范围", icons::SQUARE),
                Region::Ellipse => ("椭圆范围", icons::CIRCLE),
                _ => ("画笔涂抹", icons::BRUSH),
            };
            let pressed = current == value;
            let b = sample_button(("annotation-region", index), (props.text)(name), pressed, icon(data, sample(pressed)));
            group = group.child(on(b, Action::Style(StylePatch::Region(value)), enabled, host));
        }
        row = row.child(group);
    }
    // 画笔形态的马赛克、模糊另有笔刷直径（“粗细”仍是块大小 / 模糊半径）。
    let brushed = match selected {
        Some(s) => s.brush > 0.0,
        None => kind.is_some_and(|k| matches!(k, Kind::Mosaic | Kind::Blur) && e.style.region(k) == Region::Brush),
    };
    if brushed {
        let size = e.style.brush;
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .child(label((props.text)("笔刷")))
                .child(on(text_button("annotation-brush-down", "−".into(), false), Action::Style(StylePatch::Brush(size - 8.0)), enabled, host))
                .child(div().w(px(26.0)).flex().justify_center().text_xs().text_color(rgb(text())).child(format!("{size}")))
                .child(on(text_button("annotation-brush-up", "+".into(), false), Action::Style(StylePatch::Brush(size + 8.0)), enabled, host)),
        );
    }
    if kind == Some(Kind::Highlighter) {
        let multiply = e.style.blend == Blend::Multiply;
        let value = if multiply { Blend::Normal } else { Blend::Multiply };
        let b = text_button("annotation-blend", (props.text)("正片叠底"), multiply)
            .tooltip({
                let tip = (props.text)("深色文字保持原样，只给浅色底面染色");
                move |_, cx| cx.new(|_| Tooltip(tip.clone().into())).into()
            });
        row = row.child(on(b, Action::Style(StylePatch::Blend(value)), enabled, host));
    }
    if let Some(kind) = kind.filter(|k| k.has_line_style()) {
        let mut group = div().flex().flex_none().items_center().gap(px(2.0));
        let mut styles = vec![(LineStyle::Solid, "实线"), (LineStyle::Dashed, "虚线"), (LineStyle::Dotted, "点线"), (LineStyle::DashDot, "点划线")];
        if kind.wavy() {
            styles.push((LineStyle::Wavy, "波浪线"));
        }
        for (index, (value, name)) in styles.into_iter().enumerate() {
            let pressed = e.style.line_style == value;
            let b = sample_button(("annotation-line-style", index), (props.text)(name), pressed, line_sample(value, sample(pressed)));
            group = group.child(on(b, Action::Style(StylePatch::LineStyle(value)), enabled, host));
        }
        if kind == Kind::Polyline {
            group = group.child(divider());
            let smooth = e.style.smooth;
            group = group.child(on(text_button("annotation-smooth", (props.text)("平滑"), smooth), Action::Style(StylePatch::Smooth(!smooth)), enabled, host));
            group = group.child(divider());
            for (index, (value, name)) in [(Caps::Plain, "无端点"), (Caps::End, "终点箭头"), (Caps::Both, "两端箭头"), (Caps::Dots, "两端圆点")].into_iter().enumerate() {
                let pressed = e.style.caps == value;
                let color = sample(pressed);
                let glyph = match value {
                    Caps::Plain => icon(icons::MINUS, color).into_any_element(),
                    Caps::End => icon(icons::ARROW_END, color).into_any_element(),
                    Caps::Both => icon(icons::ARROW_BOTH, color).into_any_element(),
                    Caps::Dots => caps_dots_sample(color).into_any_element(),
                };
                let b = sample_button(("annotation-caps", index), (props.text)(name), pressed, glyph);
                group = group.child(on(b, Action::Style(StylePatch::Caps(value)), enabled, host));
            }
        }
        if kind == Kind::Arrow {
            group = group.child(divider());
            for (index, (value, name, data)) in [
                (ArrowHeads::End, "单向箭头", icons::ARROW_END),
                (ArrowHeads::Start, "反向箭头", icons::ARROW_START),
                (ArrowHeads::Both, "双向箭头", icons::ARROW_BOTH),
                (ArrowHeads::Dimension, "尺寸标注线", icons::ARROW_DIMENSION),
            ].into_iter().enumerate() {
                let pressed = e.style.arrow_heads == value;
                let b = sample_button(("annotation-arrow-heads", index), (props.text)(name), pressed, icon(data, sample(pressed)));
                group = group.child(on(b, Action::Style(StylePatch::ArrowHeads(value)), enabled, host));
            }
            group = group.child(divider());
            for (index, (value, name, data)) in [
                (ArrowTip::Open, "线条箭头", icons::ARROW_TIP_OPEN),
                (ArrowTip::Solid, "实心箭头", icons::ARROW_TIP_SOLID),
                (ArrowTip::Outline, "轮廓箭头", icons::ARROW_TIP_OUTLINE),
            ].into_iter().enumerate() {
                let pressed = e.style.arrow_tip == value;
                let b = sample_button(("annotation-arrow-tip", index), (props.text)(name), pressed, icon(data, sample(pressed)));
                group = group.child(on(b, Action::Style(StylePatch::ArrowTip(value)), enabled, host));
            }
        }
        row = row.child(group);
    }
    if let Some(kind) = kind.filter(|k| k.has_fill()) {
        let mut group = div().flex().flex_none().items_center().gap(px(2.0));
        for (index, (value, name)) in [(Fill::None, "无填充"), (Fill::Translucent, "半透明填充"), (Fill::Solid, "实心填充")].into_iter().enumerate() {
            let pressed = e.style.fill == value;
            let b = sample_button(("annotation-fill", index), (props.text)(name), pressed, box_sample(value, 2.0, sample(pressed)));
            group = group.child(on(b, Action::Style(StylePatch::Fill(value)), enabled, host));
        }
        if kind == Kind::Rectangle {
            group = group.child(divider());
            for (index, (radius, name)) in [(0.0, "直角矩形"), (ROUNDED_RADIUS, "圆角矩形")].into_iter().enumerate() {
                let pressed = (e.style.corner_radius > 0.0) == (radius > 0.0);
                let b = sample_button(("annotation-corner", index), (props.text)(name), pressed, box_sample(Fill::None, if radius > 0.0 { 5.0 } else { 0.0 }, sample(pressed)));
                group = group.child(on(b, Action::Style(StylePatch::CornerRadius(radius)), enabled, host));
            }
        }
        if kind == Kind::Ellipse {
            group = group.child(divider());
            let form = e.style.ellipse_form();
            for (index, (value, name, data)) in [
                (EllipseForm::Full, "完整椭圆", icons::CIRCLE),
                (EllipseForm::Sector, "扇形", icons::SECTOR),
                (EllipseForm::Ring, "圆环", icons::RING),
            ].into_iter().enumerate() {
                let pressed = form == value;
                let b = sample_button(("annotation-ellipse-form", index), (props.text)(name), pressed, icon(data, sample(pressed)));
                group = group.child(on(b, Action::Style(StylePatch::EllipseForm(value)), enabled, host));
            }
        }
        row = row.child(group);
    }
    // 选中已旋转的矩形、椭圆时显示角度，并可一键转回水平。
    if let Some(rotation) = e.selected.and_then(|i| e.shapes().get(i)).filter(|s| s.kind.rotatable() && s.rotation != 0.0).map(|s| s.rotation) {
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .child(label(format!("{} {}°", (props.text)("旋转"), rotation.round())))
                .child(on(text_button("annotation-rotation-reset", (props.text)("归零"), false), Action::Style(StylePatch::ResetRotation), enabled, host)),
        );
    }
    if magnify {
        let mut zoom = div().flex().flex_none().items_center().gap(px(2.0)).child(label((props.text)("倍率")));
        for value in [2.0, 3.0, 4.0] {
            let b = text_button(("annotation-zoom", value as usize), format!("{value}×"), e.style.magnification == value);
            zoom = zoom.child(on(b, Action::Style(StylePatch::Magnification(value)), enabled, host));
        }
        row = row.child(zoom);
    }
    if number {
        let mut group = div().flex().flex_none().items_center().gap(px(2.0));
        for (index, (value, glyph, name)) in [
            (NumberStyle::Decimal, "1", "阿拉伯数字"),
            (NumberStyle::Roman, "Ⅰ", "罗马数字"),
            (NumberStyle::Letter, "A", "字母"),
            (NumberStyle::Chinese, "一", "中文数字"),
        ]
        .into_iter()
        .enumerate()
        {
            let pressed = e.style.number_style == value;
            let b = sample_button(("annotation-number-style", index), (props.text)(name), pressed, div().text_xs().text_color(rgb(sample(pressed))).child(glyph));
            group = group.child(on(b, Action::Style(StylePatch::NumberStyle(value)), enabled, host));
        }
        group = group.child(divider());
        for (index, (value, name)) in [(Badge::Circle, "实心圆"), (Badge::Square, "实心方块"), (Badge::Ring, "圆环"), (Badge::Bare, "无底板")].into_iter().enumerate() {
            let pressed = e.style.badge == value;
            let b = sample_button(("annotation-badge", index), (props.text)(name), pressed, badge_sample(value, sample(pressed)));
            group = group.child(on(b, Action::Style(StylePatch::Badge(value)), enabled, host));
        }
        row = row.child(group);
    }
    if !filter {
        let current = e.style.opacity;
        let preset = OPACITIES.iter().any(|v| (current - v).abs() < 0.001);
        let mut opacity = div().flex().flex_none().items_center().gap(px(2.0)).child(label((props.text)("不透明度")));
        // 滚轮调到预设之外的值时显示当前百分比，不让人以为没有生效。
        if !preset {
            opacity = opacity.child(div().text_xs().text_color(rgb(active_fg())).child(format!("{}%", (current * 100.0).round())));
        }
        for (index, value) in OPACITIES.into_iter().enumerate() {
            let b = text_button(("annotation-opacity", index), format!("{}%", (value * 100.0).round()), (current - value).abs() < 0.001);
            opacity = opacity.child(on(b, Action::Style(StylePatch::Opacity(value)), enabled, host));
        }
        let opacity = on_opacity_wheel(opacity, enabled, host);
        row = row.child(opacity);
    }
    if text_mode {
        let size = e.style.font_size;
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .child(label((props.text)("字号")))
                .child(on(text_button("annotation-font-down", "−".into(), false), Action::Style(StylePatch::FontSize((size - 2.0).max(8.0))), enabled, host))
                .child(div().w(px(24.0)).flex().justify_center().text_xs().text_color(rgb(text())).child(format!("{size}")))
                .child(on(text_button("annotation-font-up", "+".into(), false), Action::Style(StylePatch::FontSize((size + 2.0).min(128.0))), enabled, host)),
        );
        let mut family = div().flex().flex_none().items_center().gap(px(2.0));
        for (index, (value, name)) in [("sans", "无衬线"), ("serif", "衬线"), ("mono", "等宽")].into_iter().enumerate() {
            let b = text_button(("annotation-family", index), (props.text)(name), e.style.font_family == value);
            family = family.child(on(b, Action::Style(StylePatch::FontFamily(value.into())), enabled, host));
        }
        row = row.child(family);
        let background = e.style.text_background;
        let outline = e.style.text_outline;
        let mut decoration = div().flex().flex_none().items_center().gap(px(2.0));
        decoration = decoration.child(on(text_button("annotation-text-background", (props.text)("背景"), background), Action::Style(StylePatch::TextBackground(!background)), enabled, host));
        decoration = decoration.child(on(text_button("annotation-text-outline", (props.text)("描边"), outline), Action::Style(StylePatch::TextOutline(!outline)), enabled, host));
        row = row.child(decoration);
        let (bold, italic) = (e.style.bold, e.style.italic);
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .child(on(text_button("annotation-text-bold", (props.text)("粗体"), bold), Action::Style(StylePatch::Bold(!bold)), enabled, host))
                .child(on(text_button("annotation-text-italic", (props.text)("斜体"), italic), Action::Style(StylePatch::Italic(!italic)), enabled, host)),
        );
        if outline {
            row = row.child(width_control("粗细"));
        }
    }
    let hint = if text_mode {
        "Ctrl+Enter 或点击输入框外完成；Esc 取消；双击文字重新编辑，拖动上方圆点旋转"
    } else if e.tool == Tool::Erase {
        "拖动擦除已有标注并露出底图；可撤销"
    } else if spotlight {
        "拖框保留亮区，框外覆盖遮罩"
    } else if magnify {
        "拖框放大中心底图；移动后重新取样"
    } else if number {
        "点击连续放置序号；选择 / 编辑可移动和缩放"
    } else if e.tool == Tool::Polyline {
        "逐点点击，Enter 完成；按住 Shift 点击按 45° 吸附"
    } else if matches!(e.tool, Tool::Pen | Tool::Highlighter) {
        "松开时自动平滑；按住 Shift 拖出 45° 吸附的直线段；Ctrl/⌘ 拖动已有标注复制"
    } else if kind.is_some_and(edit::curved) {
        "拖动方块手柄弯曲，Shift 拖动线身调整弧度，双击曲线恢复直线；画线时按住 Shift 按 45° 吸附；Ctrl/⌘ 拖动复制，Alt 拖动叠加绘制"
    } else if kind.is_some_and(|k| k.rotatable()) {
        "单击标注拖动；拖动上方圆点旋转，扇形与圆环拖动方块调整；Shift 拖出正方形 / 正圆；Ctrl/⌘ 拖动复制，Alt 拖动叠加绘制"
    } else {
        "单击标注拖动；Ctrl/⌘ 拖动复制；Alt 拖动叠加绘制"
    };
    // 操作提示收进 info 图标（AGENTS.md：次要说明用 info 图标与悬停提示，不常驻），给样式控件让出宽度。
    let hint = (props.text)(hint);
    let info = div()
        .id("annotation-hint")
        .size(px(24.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .hover(|s| s.bg(rgb(hover())))
        .child(icon(icons::INFO, muted()))
        .tooltip(move |_, cx| cx.new(|_| Tooltip(hint.clone().into())).into());
    Some(row.child(info))
}

/// 样式条的估算宽度（逻辑像素），每组按英文文案留余量。贴图工具栏是贴在图片外的独立小窗口，
/// 按它加宽以免末尾控件被裁掉；截图与录屏标注的浮层足够宽，不需要。分组规则与 [`options_row`] 一致，增删控件时同步。
pub fn options_width(editor: &Editor) -> f32 {
    let kind = if editor.text.is_some() {
        Some(Kind::Text)
    } else {
        editor.selected.and_then(|i| editor.shapes().get(i)).map(|s| s.kind).or(editor.tool.kind())
    };
    // 提示图标总在。
    let mut groups = vec![26.0_f32];
    if !matches!(kind, Some(Kind::Mosaic | Kind::Blur | Kind::Erase)) {
        // 色板（标签、每色 22、吸管与色板菜单）与不透明度（滚轮调出非预设值时多一个百分比）。
        groups.extend([40.0 + 22.0 * prefs().colors.len() as f32 + 56.0, 240.0]);
    }
    let selected = editor.selected.and_then(|i| editor.shapes().get(i));
    if let Some(kind) = kind {
        if matches!(kind, Kind::Rectangle | Kind::Ellipse | Kind::Line | Kind::Arrow | Kind::Polyline | Kind::Pen | Kind::Highlighter | Kind::Erase) {
            groups.push(130.0);
        }
        if !kind.regions().is_empty() && selected.is_none() {
            groups.push(80.0);
        }
        let brushed = match selected {
            Some(s) => s.brush > 0.0,
            None => matches!(kind, Kind::Mosaic | Kind::Blur) && editor.style.region(kind) == Region::Brush,
        };
        if brushed {
            groups.push(100.0);
        }
        match kind {
            Kind::Highlighter => groups.push(110.0),
            // 波浪线一格，折线另有平滑与四种端点。
            Kind::Line | Kind::Arrow => groups.push(26.0),
            Kind::Polyline => groups.push(26.0 + 70.0 + 120.0),
            Kind::Number => groups.push(230.0),
            _ => {}
        }
    }
    match kind {
        Some(Kind::Text) => {
            // 字号、字体、背景与描边、粗体与斜体；开启描边时多一组粗细，旋转过的多一组角度。
            groups.extend([120.0, 190.0, 140.0, 110.0]);
            if editor.style.text_outline {
                groups.push(100.0);
            }
            if editor.selected.and_then(|i| editor.shapes().get(i)).is_some_and(|s| s.rotation != 0.0) {
                groups.push(130.0);
            }
        }
        Some(Kind::Number | Kind::Spotlight) => {}
        Some(kind) => {
            groups.push(100.0);
            if kind.has_line_style() {
                // 箭头另有头部位置与头部形状两组。
                groups.push(if kind == Kind::Arrow { 200.0 } else { 80.0 });
            }
            if kind.has_fill() {
                // 矩形另有直角/圆角，椭圆另有完整/扇形/圆环。
                groups.push(match kind {
                    Kind::Rectangle => 140.0,
                    Kind::Ellipse => 170.0,
                    _ => 80.0,
                });
            }
            let rotated = editor.selected.and_then(|i| editor.shapes().get(i)).is_some_and(|s| s.rotation != 0.0);
            if rotated {
                groups.push(130.0);
            }
            if kind == Kind::Magnify {
                groups.push(130.0);
            }
        }
        None => groups.push(100.0),
    }
    // 组间距 10，左右内边距与边框 22。
    groups.iter().sum::<f32>() + 10.0 * (groups.len() - 1) as f32 + 22.0
}

/// 错误提示条。
pub fn error_row(message: String) -> Div {
    div()
        .max_w(px(640.0))
        .px_2()
        .py_1()
        .rounded(px(6.0))
        .bg(rgb(surface()))
        .text_xs()
        .text_color(rgb(0xfb7185))
        .child(message)
}

/// 由宿主选中图形在屏幕上的外接框与手柄（逻辑像素）。`map` 把原图像素换算为窗口坐标。
pub fn selection_overlay(editor: &Editor, map: &dyn Fn(Point) -> gpui_kit::Point<Pixels>) -> Vec<AnyElement> {
    let mut elements = Vec::new();
    let shape = match (editor.draft.as_ref(), editor.selected) {
        (Some(draft), Some(_)) if editor.editing_index().is_some() => draft,
        (None, Some(i)) => match editor.shapes().get(i) {
            Some(shape) => shape,
            None => return elements,
        },
        _ => {
            // 栅格类草稿尚无像素时画虚线框表示范围。
            if let Some(draft) = editor.draft.as_ref().filter(|d| !drawable(d)) {
                let b = edit::bounds(draft);
                let (a, c) = (map(Point { x: b.x, y: b.y }), map(Point { x: b.right(), y: b.bottom() }));
                elements.push(
                    div()
                        .absolute()
                        .left(a.x)
                        .top(a.y)
                        .w(c.x - a.x)
                        .h(c.y - a.y)
                        .border_1()
                        .border_dashed()
                        .border_color(rgb(0x2f80ff))
                        .into_any_element(),
                );
            }
            return elements;
        }
    };
    // 原图一像素对应的屏幕长度：旋转手柄离图形 24 个屏幕像素（与 Editor::handle_at 一致）。
    let origin = map(Point { x: 0.0, y: 0.0 });
    let unit = f64::from((map(Point { x: 1.0, y: 0.0 }).x - origin.x) / px(1.0)).abs().max(1e-6);
    let handles = edit::handles(shape, 24.0 / unit);
    if shape.kind.rotatable() && shape.rotation != 0.0 {
        // 旋转后的外框画成跟随图形的多边形；div 边框只能画轴对齐矩形。
        let corners: Vec<_> = edit::corners(shape).iter().map(|p| map(*p)).collect();
        elements.push(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let points: Vec<_> = corners.iter().map(|p| *p + bounds.origin).collect();
                    let mut path = PathBuilder::stroke(px(1.0));
                    path.add_polygon(&points, true);
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(0x2f80ff));
                    }
                },
            )
            .absolute()
            .size_full()
            .into_any_element(),
        );
    } else {
        let b = edit::bounds(shape);
        let (a, c) = (map(Point { x: b.x, y: b.y }), map(Point { x: b.right(), y: b.bottom() }));
        elements.push(
            div()
                .absolute()
                .left(a.x - px(2.0))
                .top(a.y - px(2.0))
                .w(c.x - a.x + px(4.0))
                .h(c.y - a.y + px(4.0))
                .border_1()
                .border_dashed()
                .border_color(rgb(0x2f80ff))
                .into_any_element(),
        );
    }
    // 旋转手柄与上边中点之间的连线。
    if let (Some((_, top)), Some((_, knob))) = (
        handles.iter().find(|(h, _)| *h == Handle::N),
        handles.iter().find(|(h, _)| *h == Handle::Rotate),
    ) {
        let (top, knob) = (map(*top), map(*knob));
        elements.push(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let mut path = PathBuilder::stroke(px(1.0));
                    path.add_polygon(&[top + bounds.origin, knob + bounds.origin], false);
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(0x2f80ff));
                    }
                },
            )
            .absolute()
            .size_full()
            .into_any_element(),
        );
    }
    for (handle, p) in handles {
        let q = map(p);
        let knob = div().absolute().left(q.x - px(4.0)).top(q.y - px(4.0)).size(px(8.0)).border_1();
        // 位置、大小手柄为白色圆点；弯曲、扇形与圆环手柄是实心小方块；旋转手柄是实心圆点。
        let knob = match handle {
            Handle::Bend1 | Handle::Bend2 | Handle::ArcStart | Handle::ArcEnd | Handle::Inner => {
                knob.rounded_sm().bg(rgb(0x2f80ff)).border_color(rgb(0xffffff))
            }
            Handle::Rotate => knob.rounded_full().bg(rgb(0x2f80ff)).border_color(rgb(0xffffff)),
            _ => knob.rounded_full().bg(rgb(0xffffff)).border_color(rgb(0x2f80ff)),
        };
        elements.push(knob.into_any_element());
    }
    elements
}

/// “通用设置”中下载或选择的导出字体；文字标注与文字贴图共用。
pub fn user_font() -> Option<Vec<u8>> {
    let path = snap_core::paths::data_dir()?.join("resources").join("export-font.ttf");
    let bytes = std::fs::read(path).ok()?;
    ab_glyph::FontRef::try_from_slice(&bytes).is_ok().then_some(bytes)
}

#[cfg(test)]
mod tests {
    // 不能 `use super::*`：gpui 的 `test` 宏会遮蔽标准库 #[test]。
    use super::{
        ArrowHeads, ArrowTip, Bounds, EllipseForm, Editor, Fill, Handle, Kind, Layers, LineStyle, Mods, Point, RING_RATIO, ROUNDED_RADIUS,
        RgbaImage, SECTOR_START, SECTOR_SWEEP, StylePatch, Tool, UiAction, annotations, edit, options_width, prefs, raster, text_input_colors,
    };
    use snap_core::annotations::{Blend, Caps, NumberStyle, Region};

    const CROP: Bounds = Bounds { x: 0.0, y: 0.0, width: 200.0, height: 100.0 };
    fn p(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    #[test]
    fn drawing_a_rectangle_commits_one_history_step() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Rectangle);
        e.begin(p(10.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(30.0, 40.0), false);
        e.drag(p(50.0, 60.0), false);
        assert!(e.finish(false).is_none());
        assert_eq!(e.shapes().len(), 1);
        assert_eq!((e.shapes()[0].end.x, e.shapes()[0].end.y), (50.0, 60.0));
        assert!(e.can_undo() && !e.interacting());
        // 单击（无拖动）不产生图形。
        e.set_tool(Tool::Ellipse);
        e.begin(p(150.0, 80.0), 6.0, None, Mods::default());
        e.finish(false);
        assert_eq!(e.shapes().len(), 1);
        e.undo();
        assert!(e.shapes().is_empty());
        e.redo();
        assert_eq!(e.shapes().len(), 1);
    }

    #[test]
    fn geometry_tools_select_existing_shapes_and_move_them_within_crop() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Rectangle);
        e.begin(p(10.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(50.0, 50.0), false);
        e.finish(false);
        // 矩形工具点在已有矩形上 → 选中并移动，而不是新画一个。
        e.begin(p(30.0, 30.0), 6.0, None, Mods::default());
        assert_eq!(e.selected, Some(0));
        e.drag(p(500.0, 30.0), false);
        e.finish(false);
        assert_eq!(e.shapes().len(), 1);
        assert_eq!(e.shapes()[0].end.x, 200.0);
        // Alt 叠加绘制。
        e.begin(p(170.0, 20.0), 6.0, None, Mods { draw: true, ..Mods::default() });
        e.drag(p(190.0, 40.0), false);
        e.finish(false);
        assert_eq!(e.shapes().len(), 2);
        // 手柄缩放与删除。
        e.select(Some(1));
        let handle = e.handle_at(p(190.0, 40.0), 4.0);
        assert_eq!(handle, Some(Handle::SE));
        e.begin(p(190.0, 40.0), 6.0, handle, Mods::default());
        e.drag(p(195.0, 90.0), false);
        e.finish(false);
        assert_eq!(e.shapes()[1].end.y, 90.0);
        e.select(Some(1));
        e.remove();
        assert_eq!(e.shapes().len(), 1);
    }

    #[test]
    fn pen_polyline_and_eraser_semantics() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Pen);
        e.begin(p(10.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(10.2, 10.2), false);
        e.drag(p(20.0, 20.0), false);
        e.drag(p(30.0, 10.0), false);
        assert_eq!(e.draft.as_ref().unwrap().points.len(), 3, "不足 1 像素的移动不记点");
        e.finish(false);
        // 松开时平滑：拐角变圆，两端不动。
        let pen = &e.shapes()[0];
        assert_eq!((pen.points[0].x, pen.end.x, pen.end.y), (10.0, 30.0, 10.0));
        e.set_tool(Tool::Polyline);
        e.begin(p(50.0, 50.0), 6.0, None, Mods::default());
        assert!(e.finish(false).is_none());
        assert!(e.interacting(), "折线松开后继续添加点");
        e.begin(p(80.0, 60.0), 6.0, None, Mods::default());
        e.begin(p(90.0, 90.0), 6.0, None, Mods::default());
        e.finish(true);
        assert_eq!(e.shapes()[1].points.len(), 3);
        e.set_tool(Tool::Eraser);
        e.begin(p(20.0, 20.0), 6.0, None, Mods::default());
        assert_eq!(e.shapes().len(), 1);
        assert!(matches!(e.shapes()[0].kind, Kind::Polyline));
    }

    #[test]
    fn filters_and_numbers_go_through_raster_jobs() {
        let source = RgbaImage::from_pixel(200, 100, image::Rgba([10, 200, 30, 255]));
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Mosaic);
        e.begin(p(10.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(60.0, 50.0), false);
        let job = e.finish(false).expect("mosaic needs raster");
        assert!(e.pending && job.fonts().is_none());
        // 栅格化期间锁定，不响应新的绘制。
        e.begin(p(100.0, 10.0), 6.0, None, Mods::default());
        assert!(e.draft.as_ref().is_some_and(|d| matches!(d.kind, Kind::Mosaic)));
        let result = job.run(&source, None);
        e.complete(job, result);
        assert!(!e.pending && !e.interacting());
        assert!(e.shapes()[0].raster.is_some() && e.shapes()[0].opacity == 1.0);
        annotations::validate(e.shapes(), 200, 100).unwrap();
        // 序号从 1 起连续编号。
        e.set_tool(Tool::Number);
        e.begin(p(150.0, 50.0), 6.0, None, Mods::default());
        let job = e.finish(false).expect("number needs raster");
        assert_eq!(job.shape.text.as_deref(), Some("1"));
        assert_eq!(job.fonts(), Some((None, true)));
        // 撤销期间（generation 变化）完成的任务被丢弃。
        e.cancel_text();
        e.reset(e.shapes().to_vec());
        e.complete(job, Err("stale".into()));
        assert!(e.error.is_none());
    }

    #[test]
    fn arrow_text_commits_arrow_alone_when_text_is_empty() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::ArrowText);
        e.begin(p(10.0, 50.0), 6.0, None, Mods::default());
        e.drag(p(120.0, 50.0), false);
        assert!(e.finish(false).is_none());
        assert!(e.text.as_ref().is_some_and(|t| t.arrow.is_some()));
        assert!(e.finish_text("  ").is_none());
        assert_eq!(e.shapes().len(), 1);
        assert!(matches!(e.shapes()[0].kind, Kind::Arrow));
        // 有文字时返回栅格化任务，提交后两层一起追加。
        e.begin(p(10.0, 80.0), 6.0, None, Mods { draw: true, ..Mods::default() });
        e.drag(p(120.0, 80.0), false);
        e.finish(false);
        let job = e.finish_text("说明").expect("text needs raster");
        assert_eq!(job.fonts(), Some((Some("sans".into()), false)));
        let mut text = job.shape.clone();
        text.end = Point { x: text.start.x + 40.0, y: text.start.y + 20.0 };
        text.raster = Some("x".into());
        e.complete(job, Ok((text).into()));
        assert_eq!(e.shapes().len(), 3);
        let t = &e.shapes()[2];
        assert!(((t.start.x + t.end.x) / 2.0 - 65.0).abs() < 1e-9, "文字按箭头中点居中");
    }

    #[test]
    fn styling_selected_shapes_and_spotlight_group() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Spotlight);
        for x in [10.0, 100.0] {
            e.begin(p(x, 10.0), 6.0, None, Mods::default());
            e.drag(p(x + 40.0, 50.0), false);
            e.finish(false);
        }
        assert_eq!(e.style.color, "#000000");
        assert!(e.style(StylePatch::Opacity(0.35)).is_none());
        assert!(e.shapes().iter().all(|s| s.opacity == 0.35));
        e.set_tool(Tool::Line);
        e.begin(p(10.0, 90.0), 6.0, None, Mods::default());
        e.drag(p(100.0, 90.0), false);
        e.finish(false);
        e.select(Some(2));
        assert!(e.style(StylePatch::Width(8.0)).is_none());
        assert_eq!(e.shapes()[2].width, 8.0);
        assert!(e.style(StylePatch::Magnification(5.0)).is_none());
        assert!(e.error.is_some());
    }

    #[test]
    fn layers_render_committed_and_draft_shapes_separately() {
        let mut e = Editor::new(Bounds { x: 100.0, y: 50.0, width: 200.0, height: 100.0 }, vec![]);
        let mut layers = Layers::default();
        layers.update(&e);
        assert!(layers.base().is_none() && layers.draft().is_none());
        e.set_tool(Tool::Line);
        e.begin(p(120.0, 60.0), 6.0, None, Mods::default());
        e.drag(p(180.0, 90.0), false);
        layers.update(&e);
        let draft = layers.draft().expect("draft layer");
        assert!(draft.x >= 100 && draft.width <= 200);
        e.finish(false);
        layers.update(&e);
        assert!(layers.draft().is_none());
        let base = layers.base().expect("base layer");
        assert_eq!((base.x, base.y, base.width, base.height), (100, 50, 200, 100));
        assert!(!layers.take_retired().is_empty());
        // 未变化时不重绘。
        layers.update(&e);
        assert!(layers.take_retired().is_empty());
    }

    #[test]
    fn groups_remember_last_tool_and_dropdown_closes_on_choice() {
        let mut e = Editor::new(CROP, vec![]);
        assert_eq!(e.group_tools[2], Tool::Arrow);
        e.ui(UiAction::OpenGroup(2));
        assert_eq!(e.open_group, Some(2));
        e.ui(UiAction::OpenGroup(2));
        assert_eq!(e.open_group, None);
        e.ui(UiAction::OpenGroup(5));
        e.set_tool(Tool::Blur);
        assert_eq!(e.open_group, None);
        assert_eq!(e.group_tools[5], Tool::Blur);
        e.ui(UiAction::OpenGroup(1));
        e.begin(p(5.0, 5.0), 6.0, None, Mods::default());
        assert_eq!(e.open_group, None, "在画布上按下关闭下拉");
    }

    #[test]
    fn spotlight_previews_while_dragging() {
        let mut e = Editor::new(Bounds { x: 0.0, y: 0.0, width: 200.0, height: 100.0 }, vec![]);
        let mut layers = Layers::default();
        e.set_tool(Tool::Spotlight);
        e.begin(p(20.0, 20.0), 6.0, None, Mods::default());
        e.drag(p(80.0, 60.0), false);
        layers.update(&e);
        let base = layers.base().expect("拖动中应有聚光灯预览");
        assert_eq!((base.width, base.height), (200, 100));
        // 继续拖动时预览跟着更新。
        let before = std::sync::Arc::as_ptr(&base.image);
        e.drag(p(120.0, 80.0), false);
        layers.update(&e);
        assert_ne!(std::sync::Arc::as_ptr(&layers.base().expect("预览").image), before);
    }

    #[test]
    fn each_text_draft_gets_a_new_id_even_before_the_previous_one_is_rasterized() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Text);
        e.begin(p(10.0, 10.0), 6.0, None, Mods::default());
        let first = e.text.as_ref().expect("text draft").id;
        // 提交后栅格化尚未完成，草稿仍在；完成后结束草稿。
        let job = e.finish_text("123").expect("raster job");
        assert_eq!(e.text.as_ref().map(|t| t.id), Some(first));
        let shape = job.shape.clone();
        e.complete(job, Ok((shape).into()));
        assert!(e.text.is_none());        e.begin(p(40.0, 40.0), 6.0, None, Mods::default());
        let second = e.text.as_ref().expect("second text draft");
        assert_ne!(second.id, first, "新文字草稿必须换新输入框");
        assert_eq!(second.shape.text.as_deref(), Some(""));
    }

    #[test]
    fn line_style_fill_corners_and_arrow_heads_apply_where_supported_with_undo() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Rectangle);
        assert!(e.style(StylePatch::LineStyle(LineStyle::Dashed)).is_none());
        assert!(e.style(StylePatch::Fill(Fill::Translucent)).is_none());
        e.begin(p(10.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(60.0, 50.0), false);
        e.finish(false);
        let rect = &e.shapes()[0];
        assert_eq!((rect.line_style, rect.fill, rect.corner_radius), (LineStyle::Dashed, Fill::Translucent, 0.0));
        // 选中后改圆角是一步历史，可撤销、重做。
        e.set_tool(Tool::Edit);
        e.select(Some(0));
        assert!(e.style(StylePatch::CornerRadius(ROUNDED_RADIUS)).is_none());
        assert_eq!(e.shapes()[0].corner_radius, ROUNDED_RADIUS);
        e.undo();
        assert_eq!(e.shapes()[0].corner_radius, 0.0);
        e.redo();
        assert_eq!(e.shapes()[0].corner_radius, ROUNDED_RADIUS);
        // 箭头沿用线型，填充与圆角不写入不支持的类型。
        e.set_tool(Tool::Arrow);
        e.style(StylePatch::ArrowHeads(ArrowHeads::Both));
        e.begin(p(100.0, 80.0), 6.0, None, Mods::default());
        e.drag(p(180.0, 80.0), false);
        e.finish(false);
        let arrow = &e.shapes()[1];
        assert_eq!((arrow.line_style, arrow.arrow_heads, arrow.fill, arrow.corner_radius), (LineStyle::Dashed, ArrowHeads::Both, Fill::None, 0.0));
        annotations::validate(e.shapes(), 200, 100).unwrap();
        // 选中矩形不清掉上次的箭头选择；对矩形改箭头不产生历史步骤。
        e.set_tool(Tool::Edit);
        e.select(Some(0));
        assert_eq!(e.style.arrow_heads, ArrowHeads::Both);
        let version = e.version;
        assert!(e.style(StylePatch::ArrowHeads(ArrowHeads::End)).is_none());
        assert_eq!(e.version, version);
        // 选中箭头改为实线只影响它。
        e.select(Some(1));
        e.style(StylePatch::LineStyle(LineStyle::Solid));
        assert_eq!((e.shapes()[0].line_style, e.shapes()[1].line_style), (LineStyle::Dashed, LineStyle::Solid));
        // 贴图工具栏按样式条估算宽度加宽：矩形比画笔宽。
        e.set_tool(Tool::Rectangle);
        let rectangle = options_width(&e);
        e.set_tool(Tool::Pen);
        assert!(rectangle > options_width(&e));
    }

    #[test]
    fn ellipse_forms_rotation_handle_and_reset_each_take_one_history_step() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Ellipse);
        assert!(e.style(StylePatch::EllipseForm(EllipseForm::Sector)).is_none());
        assert_eq!(e.style.ellipse_form(), EllipseForm::Sector);
        e.begin(p(20.0, 20.0), 6.0, None, Mods::default());
        e.drag(p(80.0, 80.0), false);
        e.finish(false);
        let pie = &e.shapes()[0];
        assert_eq!((pie.arc_start, pie.arc_sweep, pie.inner_ratio), (SECTOR_START, SECTOR_SWEEP, 0.0));
        // 选中后拖扇形终点；再切回扇形时保留拖出的角度，切到圆环清掉角度。
        e.set_tool(Tool::Edit);
        e.select(Some(0));
        let end = edit::handles(&e.shapes()[0], 24.0).into_iter().find(|(h, _)| *h == Handle::ArcEnd).unwrap().1;
        assert_eq!(e.handle_at(end, 6.0), Some(Handle::ArcEnd));
        e.begin(end, 6.0, Some(Handle::ArcEnd), Mods::default());
        e.drag(p(80.0, 51.0), false);
        e.finish(false);
        assert_eq!(e.shapes()[0].arc_sweep, 90.0);
        e.style(StylePatch::EllipseForm(EllipseForm::Sector));
        assert_eq!(e.shapes()[0].arc_sweep, 90.0);
        e.style(StylePatch::EllipseForm(EllipseForm::Ring));
        assert_eq!((e.shapes()[0].arc_sweep, e.shapes()[0].inner_ratio), (0.0, RING_RATIO));
        assert_eq!(e.style.ellipse_form(), EllipseForm::Ring);
        // 旋转手柄在上边中点上方 4 倍容差处；拖动一次是一步历史，归零也是一步。
        let knob = p(50.0, 20.0 - 24.0);
        assert_eq!(e.handle_at(knob, 6.0), Some(Handle::Rotate));
        e.begin(knob, 6.0, Some(Handle::Rotate), Mods::default());
        e.drag(p(80.0, 50.0), false);
        e.drag(p(90.0, 50.0), false);
        e.finish(false);
        assert_eq!(e.shapes()[0].rotation, 90.0);
        annotations::validate(e.shapes(), 200, 100).unwrap();
        e.select(Some(0));
        let wider = options_width(&e);
        assert!(e.style(StylePatch::ResetRotation).is_none());
        assert_eq!(e.shapes()[0].rotation, 0.0);
        assert!(options_width(&e) < wider, "归零后不再显示旋转角度");
        e.undo();
        assert_eq!(e.shapes()[0].rotation, 90.0);
        // 其他图形不接受形态与归零。
        e.set_tool(Tool::Rectangle);
        e.begin(p(120.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(150.0, 40.0), false);
        e.finish(false);
        assert_eq!((e.shapes()[1].arc_sweep, e.shapes()[1].inner_ratio), (0.0, 0.0));
        annotations::validate(e.shapes(), 200, 100).unwrap();
    }

    #[test]
    fn arrow_tip_style_applies_and_bend_handles_shift_drag_and_double_click_shape_the_curve() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Arrow);
        e.style(StylePatch::ArrowTip(ArrowTip::Solid));
        e.begin(p(20.0, 60.0), 6.0, None, Mods::default());
        e.drag(p(110.0, 60.0), false);
        e.finish(false);
        assert_eq!(e.shapes()[0].arrow_tip, ArrowTip::Solid);
        // 两个弯曲手柄在三等分点；拖第一个弯曲，一步历史。
        e.set_tool(Tool::Edit);
        e.select(Some(0));
        assert_eq!(e.handle_at(p(50.0, 60.0), 6.0), Some(Handle::Bend1));
        assert_eq!(e.handle_at(p(80.0, 60.0), 6.0), Some(Handle::Bend2));
        assert_eq!(e.handle_at(p(110.0, 60.0), 6.0), Some(Handle::End));
        e.begin(p(50.0, 60.0), 6.0, Some(Handle::Bend1), Mods::default());
        e.drag(p(50.0, 30.0), false);
        e.finish(false);
        let [m1, _] = edit::curve_handles(&e.shapes()[0]);
        assert!((m1.x - 50.0).abs() < 1e-9 && (m1.y - 30.0).abs() < 1e-9);
        annotations::validate(e.shapes(), 200, 100).unwrap();
        e.undo();
        assert!(e.shapes()[0].control.is_none());
        // Shift 按在线身上：不必对准手柄，拖动即弯曲；未命中直线或箭头时交还宿主。
        assert!(!e.begin_bend(p(150.0, 20.0), 6.0));
        assert!(e.begin_bend(p(65.0, 60.0), 6.0));
        assert_eq!(e.selected, Some(0));
        e.drag(p(65.0, 90.0), false);
        e.finish(false);
        let bent = &e.shapes()[0];
        assert!(bent.control.is_some() && bent.control2.is_some());
        let lowest = edit::curve_points(bent).iter().map(|q| q.y).fold(f64::MIN, f64::max);
        assert!((lowest - 90.0).abs() < 0.5, "曲线经过拖到的位置：{lowest}");
        // 双击曲线恢复直线（一步历史）；双击直的箭头不处理。
        let version = e.version;
        assert!(e.straighten_at(p(65.0, 90.0), 6.0));
        assert!(e.shapes()[0].control.is_none() && e.version == version + 1);
        assert!(!e.straighten_at(p(65.0, 60.0), 6.0));
        e.undo();
        assert!(e.shapes()[0].control.is_some());
    }

    #[test]
    fn text_background_keeps_glyphs_in_place_and_restyles_by_relayout() {
        let near = |a: Point, b: Point| (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9;
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Text);
        e.style(StylePatch::TextBackground(true));
        e.begin(p(40.0, 30.0), 6.0, None, Mods::default());
        let draft = e.text.as_ref().expect("text draft").shape.clone();
        // 颜色板上的颜色填充背景，字色取对比色；输入框用背景色垫底。
        assert_eq!((draft.background.as_deref(), draft.color.as_str()), (Some("#ef4444"), "#ffffff"));
        assert_eq!(text_input_colors(&draft), (0xffffff, 0xef4444ff));
        let (dx, dy) = raster::decoration_offset(&draft);
        assert!(dx > 0.0 && dy > 0.0);
        let job = e.finish_text("Hi").expect("raster job");
        // 起点向左上退回装饰留白，字形停在输入框里的位置。
        assert!(near(job.shape.start, p(draft.start.x - dx, draft.start.y - dy)));
        let mut done = job.shape.clone();
        done.end = Point { x: done.start.x + 60.0, y: done.start.y + 40.0 };
        done.raster = Some("x".into());
        e.complete(job, Ok((done).into()));
        let before = e.shapes()[0].start;
        e.set_tool(Tool::Edit);
        e.select(Some(0));
        assert!(e.style.text_background && e.style.color == "#ef4444");
        // 关闭背景要重新排版（不能只换色），起点移回字形处。
        let job = e.style(StylePatch::TextBackground(false)).expect("relayout job");
        assert!(!job.preserve);
        assert!(job.shape.background.is_none() && job.shape.color == "#ef4444");
        assert!(near(job.shape.start, p(before.x + dx, before.y + dy)));
        e.complete(job, Err("stop".into()));
        // 不透明度在合成时生效，不重画文字图片。
        assert!(e.style(StylePatch::Opacity(0.7)).is_none());
        assert_eq!(e.shapes()[0].opacity, 0.7);
        // 开启描边：描边色为字色的对比色，同样重新排版。
        let job = e.style(StylePatch::TextOutline(true)).expect("outline job");
        assert_eq!(job.shape.outline.as_deref(), Some("#111827"));
        e.complete(job, Err("stop".into()));
        // 重新编辑：输入框回到字形处，提交时退回同样距离，不会逐次漂移。
        e.edit_text(0);
        let draft = e.text.as_ref().expect("edit draft").shape.clone();
        assert!(near(draft.start, p(before.x + dx, before.y + dy)));
        let job = e.finish_text("Hi there").expect("raster job");
        assert!(near(job.shape.start, before));
    }

    #[test]
    fn bold_italic_relayout_and_rotated_text_keeps_its_center_when_reedited() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Text);
        e.style(StylePatch::Bold(true));
        e.begin(p(40.0, 30.0), 6.0, None, Mods::default());
        assert!(e.text.as_ref().expect("text draft").shape.bold);
        let job = e.finish_text("Hi").expect("raster job");
        let mut done = job.shape.clone();
        done.end = Point { x: done.start.x + 60.0, y: done.start.y + 40.0 };
        done.raster = Some("x".into());
        e.complete(job, Ok((done).into()));
        e.set_tool(Tool::Edit);
        e.select(Some(0));
        assert!(e.style.bold && !e.style.italic);
        // 斜体改变排版：重新栅格化而不是只换色。
        let job = e.style(StylePatch::Italic(true)).expect("relayout job");
        assert!(!job.preserve && job.shape.italic && job.shape.bold);
        e.complete(job, Err("stop".into()));
        // 文字也有旋转手柄；转过的文字重新编辑后以原中心排版，可用宽度为整个选区。
        let shape = e.shapes()[0].clone();
        assert!(edit::handles(&shape, 10.0).iter().any(|(h, _)| *h == Handle::Rotate));
        let turned = annotations::Annotation { rotation: 30.0, ..shape };
        let mut e = Editor::new(CROP, vec![turned.clone()]);
        e.edit_text(0);
        let job = e.finish_text("Hi there").expect("raster job");
        assert_eq!((job.shape.start.x, job.shape.end.y, job.shape.rotation), (turned.start.x, turned.end.y, 30.0));
        assert_eq!(job.crop.width, CROP.width);
        e.complete(job, Err("stop".into()));
        // 归零：转回水平并收回选区内（先关掉排版失败后保留的输入框）。
        e.cancel_text();
        e.select(Some(0));
        assert!(e.style(StylePatch::ResetRotation).is_none());
        assert_eq!(e.shapes()[0].rotation, 0.0);
    }

    #[test]
    fn shift_snaps_lines_squares_and_pen_segments() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Line);
        e.begin(p(10.0, 10.0), 6.0, None, Mods { shift: true, ..Mods::default() });
        e.drag(p(60.0, 14.0), true);
        e.finish(false);
        assert_eq!(e.shapes()[0].end.y, 10.0, "接近水平时吸附成水平线");
        e.set_tool(Tool::Rectangle);
        e.begin(p(100.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(130.0, 50.0), true);
        e.finish(false);
        let r = &e.shapes()[1];
        assert_eq!((r.end.x - r.start.x, r.end.y - r.start.y), (40.0, 40.0), "Shift 拖出正方形");
        // 画笔：手绘几笔后按住 Shift，拉出一段水平直线；松开时平滑但端点不变。
        e.set_tool(Tool::Pen);
        e.begin(p(10.0, 60.0), 6.0, None, Mods::default());
        e.drag(p(14.0, 62.0), false);
        e.drag(p(18.0, 60.0), false);
        e.drag(p(60.0, 63.0), true);
        e.drag(p(90.0, 61.0), true);
        let draft = e.draft.clone().unwrap();
        assert_eq!(draft.points.len(), 4, "直线段只保留起点与随鼠标替换的终点");
        assert_eq!(*draft.points.last().map(|q| (q.x, q.y)).as_ref().unwrap(), (90.0, 60.0));
        e.finish(false);
        let pen = &e.shapes()[2];
        assert_eq!((pen.points[0].x, pen.points[0].y), (10.0, 60.0));
        assert_eq!((pen.end.x, pen.end.y), (90.0, 60.0));
        annotations::validate(e.shapes(), 200, 100).unwrap();
    }

    #[test]
    fn copy_drag_appends_a_moved_copy_and_keeps_the_original() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Rectangle);
        e.begin(p(10.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(40.0, 40.0), false);
        e.finish(false);
        let copy = Mods { copy: true, ..Mods::default() };
        // 单击不复制。
        e.begin(p(25.0, 25.0), 6.0, None, copy);
        e.finish(false);
        assert_eq!(e.shapes().len(), 1);
        e.begin(p(25.0, 25.0), 6.0, None, copy);
        assert_eq!(e.editing_index(), None, "拖动副本时原标注仍画在底层");
        e.drag(p(85.0, 35.0), false);
        e.finish(false);
        assert_eq!(e.shapes().len(), 2);
        assert_eq!(e.shapes()[0].start.x, 10.0);
        assert_eq!(e.shapes()[1].start.x, 70.0);
        assert_eq!(e.selected, Some(1));
        e.undo();
        assert_eq!(e.shapes().len(), 1);
    }

    #[test]
    fn deleting_a_number_renumbers_the_rest_in_one_step() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Number);
        e.style(StylePatch::NumberStyle(NumberStyle::Roman));
        for x in [20.0, 60.0, 100.0] {
            let job = e.begin(p(x, 50.0), 6.0, None, Mods::default());
            assert!(job.is_none());
            let job = e.finish(false).expect("number raster");
            assert_eq!(job.shape.number_style, NumberStyle::Roman);
            let done = annotations::Annotation { raster: Some("x".into()), ..job.shape.clone() };
            e.complete(job, Ok(done.into()));
        }
        e.select(Some(0));
        let job = e.remove().expect("renumber job");
        assert_eq!(job.shape.text.as_deref(), Some("1"));
        assert_eq!(job.extra.len(), 1);
        assert_eq!(job.extra[0].text.as_deref(), Some("2"));
        let version = e.version;
        let done = annotations::Annotation { raster: Some("y".into()), ..job.shape.clone() };
        let extra = annotations::Annotation { raster: Some("z".into()), ..job.extra[0].clone() };
        e.complete(job, Ok(super::Done { shape: done, extra: vec![extra] }));
        let values: Vec<_> = e.shapes().iter().map(|s| s.text.clone().unwrap()).collect();
        assert_eq!(values, vec!["1", "2"]);
        assert_eq!(e.version, version + 1, "删除与补号是一步历史");
        e.undo();
        assert_eq!(e.shapes().len(), 3);
    }

    #[test]
    fn regions_brushes_blend_and_polyline_ends_apply_to_new_shapes() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Highlighter);
        e.style(StylePatch::Region(Region::Ellipse));
        e.style(StylePatch::Blend(Blend::Multiply));
        e.begin(p(10.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(60.0, 40.0), false);
        e.finish(false);
        let h = &e.shapes()[0];
        assert!(h.points.is_empty() && h.region == Region::Ellipse && h.blend == Blend::Multiply);
        // 画笔马赛克：单击就落一笔，范围按笔刷外扩并裁在选区内，交给栅格化。
        e.set_tool(Tool::Mosaic);
        e.style(StylePatch::Region(Region::Brush));
        e.style(StylePatch::Brush(20.0));
        e.begin(p(5.0, 50.0), 6.0, None, Mods::default());
        let job = e.finish(false).expect("filter raster");
        assert_eq!((job.shape.brush, job.shape.start.x, job.shape.end.x), (20.0, 0.0, 15.0));
        e.complete(job, Err("stop".into()));
        // 范围形状按工具分别记住：马赛克换成画笔不影响荧光笔。
        assert_eq!(e.style.region(Kind::Highlighter), Region::Ellipse);
        assert_eq!(e.style.region(Kind::Blur), Region::Brush);
        e.set_tool(Tool::Polyline);
        e.style(StylePatch::Smooth(true));
        e.style(StylePatch::Caps(Caps::Both));
        e.style(StylePatch::LineStyle(LineStyle::Wavy));
        e.begin(p(10.0, 80.0), 6.0, None, Mods::default());
        e.begin(p(50.0, 60.0), 6.0, None, Mods::default());
        e.begin(p(90.0, 66.0), 6.0, None, Mods { shift: true, ..Mods::default() });
        e.finish(true);
        let line = e.shapes().last().unwrap();
        assert!(line.smooth && line.caps == Caps::Both && line.line_style == LineStyle::Wavy);
        assert_eq!(line.points[2].y, 60.0, "Shift 点击按 45° 吸附成水平");
        // 波浪线不套用到矩形。
        e.set_tool(Tool::Rectangle);
        e.begin(p(120.0, 10.0), 6.0, None, Mods::default());
        e.drag(p(150.0, 30.0), false);
        e.finish(false);
        assert_eq!(e.shapes().last().unwrap().line_style, LineStyle::Solid);
        annotations::validate(&e.shapes()[..1], 200, 100).unwrap();
        annotations::validate(&e.shapes()[1..], 200, 100).unwrap();
    }

    #[test]
    fn picker_tips_palette_and_color_memory() {
        let mut e = Editor::new(CROP, vec![]);
        e.set_tool(Tool::Arrow);
        e.ui(UiAction::Pick);
        assert!(e.picking);
        assert!(e.pick([0x12, 0x34, 0x56]).is_none());
        assert!(!e.picking && e.style.color == "#123456");
        // 箭头记住了这个颜色：换到画笔再回来仍是它。
        e.set_tool(Tool::Pen);
        e.style(StylePatch::Color("#22c55e".into()));
        e.set_tool(Tool::Arrow);
        assert_eq!(e.style.color, "#123456");
        e.set_tool(Tool::Pen);
        assert_eq!(e.style.color, "#22c55e");
        // 笔尖：单击使用，右键保存当前粗细。
        e.ui(UiAction::UseTip(3));
        assert_eq!(e.style.width, super::prefs().tips[3]);
        e.style(StylePatch::Width(7.0));
        e.ui(UiAction::SaveTip(0));
        assert_eq!(super::prefs().tips[0], 7.0);
        // 色板：导入分享文本、拖动排序、加入当前颜色。
        e.ui(UiAction::ImportPalette("#111111, #222222, #333333".into()));
        e.ui(UiAction::MoveColor(2, 0));
        assert_eq!(super::prefs().colors, vec!["#333333", "#111111", "#222222"]);
        e.ui(UiAction::AddColor);
        assert_eq!(super::prefs().colors.last().map(String::as_str), Some("#22c55e"));
        e.ui(UiAction::ImportPalette("no colors".into()));
        assert!(e.error.is_some());
        e.ui(UiAction::ResetPalette);
        assert_eq!(super::prefs().colors, prefs::Prefs::default().colors);
        // 滚轮按 5% 调不透明度。
        e.ui(UiAction::OpacityStep(-0.05));
        assert!((e.style.opacity - 0.95).abs() < 1e-9);
    }}
