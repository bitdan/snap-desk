//! 贴图右键菜单：菜单项与分组、独立的弹出窗口、选中后的分发。
use super::*;

/// 右键菜单尺寸（逻辑像素）；打开时窗口临时扩大以容纳菜单，关闭后恢复。
pub(super) const MENU_WIDTH: f32 = 284.0;
pub(super) const ITEM_HEIGHT: f32 = 28.0;
pub(super) const SEPARATOR_HEIGHT: f32 = 9.0;
pub(super) const OPACITIES: [f32; 4] = [1.0, 0.8, 0.6, 0.4];

/// 右键菜单项；文案是词典键（中文原文）。
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Item {
    Recognize(crate::recognition::Mode),
    /// 进入 / 退出选择文字模式。
    SelectText,
    /// 有选中文字时才出现在菜单顶部。
    CopyText,
    HighlightText,
    Copy,
    Save,
    Topmost,
    Lock,
    Toolbar,
    ClickThrough,
    /// 只显示此贴图（其他贴图已被隐藏时为“显示所有贴图”）。
    Solo,
    HideAll,
    Transform(Transform),
    Opacity(usize),
    ClearAnnotations,
    /// 动态贴图才出现：播放 / 暂停。
    Animation,
    /// 画中画才出现：实时更新 / 暂停。
    Mirror,
    Close,
    Separator,
    /// 一行里的一组相似操作（分段按钮），见 [`Row`]。
    Row(Row),
}

/// 菜单里合并成一行的相似操作：左侧是组名，右侧每个操作一个分段按钮，菜单因此短得多。
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Row {
    Recognize,
    Pins,
    Transform,
    Adjust,
    Opacity,
}

impl Row {
    pub(super) fn title(self) -> &'static str {
        match self {
            Row::Recognize => "识别",
            Row::Pins => "贴图",
            Row::Transform => "旋转/翻转",
            Row::Adjust => "调整",
            Row::Opacity => "不透明度",
        }
    }

    pub(super) fn items(self) -> &'static [Item] {
        match self {
            Row::Recognize => &[
                Item::Recognize(crate::recognition::Mode::Ocr),
                Item::Recognize(crate::recognition::Mode::Qr),
                Item::Recognize(crate::recognition::Mode::Translate),
            ],
            Row::Pins => &[Item::Solo, Item::HideAll],
            Row::Transform => &[
                Item::Transform(Transform::RotateLeft),
                Item::Transform(Transform::RotateRight),
                Item::Transform(Transform::FlipHorizontal),
                Item::Transform(Transform::FlipVertical),
            ],
            Row::Adjust => &[Item::Transform(Transform::Grayscale), Item::Transform(Transform::Invert), Item::Transform(Transform::Reset)],
            Row::Opacity => &[Item::Opacity(0), Item::Opacity(1), Item::Opacity(2), Item::Opacity(3)],
        }
    }
}

/// 一行分段按钮里的一个按钮。
pub(super) struct Segment {
    pub(super) item: Item,
    pub(super) label: String,
    pub(super) checked: bool,
}

pub(super) const MENU: [Item; 18] = [
    Item::Row(Row::Recognize),
    Item::SelectText,
    Item::Separator,
    Item::Copy,
    Item::Save,
    Item::Separator,
    Item::Topmost,
    Item::Lock,
    Item::Toolbar,
    Item::ClickThrough,
    Item::Row(Row::Pins),
    Item::Separator,
    Item::Row(Row::Transform),
    Item::Row(Row::Adjust),
    Item::Row(Row::Opacity),
    Item::Separator,
    Item::ClearAnnotations,
    Item::Close,
];

/// 右键菜单配色。
pub(super) struct MenuColors {
    pub(super) bg: u32,
    pub(super) text: u32,
    pub(super) border: u32,
    pub(super) hover_bg: u32,
    pub(super) hover_text: u32,
    pub(super) separator: u32,
}

impl MenuColors {
    /// 右键菜单：浅色白底、悬停浅蓝；深色主题深灰底。
    pub(super) fn current() -> Self {
        if crate::theme::dark() {
            MenuColors { bg: 0x20252c, text: 0xe6edf3, border: 0x39424e, hover_bg: 0x303f56, hover_text: 0xe6edf3, separator: 0x39424e }
        } else {
            MenuColors { bg: 0xffffff, text: 0x1f2328, border: 0xe4e4e7, hover_bg: 0xeff6ff, hover_text: 0x2563eb, separator: 0xe4e4e7 }
        }
    }
}

/// 打开菜单时的一项（文案与勾选状态在打开时确定）。
pub(super) struct Entry {
    pub(super) item: Item,
    pub(super) label: String,
    pub(super) checked: bool,
    pub(super) shortcut: &'static str,
    /// 合并行的分段按钮；普通菜单项为空。
    pub(super) segments: Vec<Segment>,
}

/// 贴图右键菜单窗口：失去焦点、Esc 或选中一项后关闭，选中项交回所属贴图执行。
pub(super) struct PinMenu {
    pub(super) pin: WindowHandle<Pin>,
    pub(super) entries: Vec<Entry>,
    pub(super) focus: FocusHandle,
}

impl PinMenu {
    pub(super) fn new(pin: WindowHandle<Pin>, entries: Vec<Entry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::native::frameless(window);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.observe_window_activation(window, |_, window, _| {
            if !window.is_window_active() {
                window.remove_window();
            }
        })
        .detach();
        Self { pin, entries, focus }
    }
}

impl Render for PinMenu {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let menu = MenuColors::current();
        let mut list = div()
            .id("pin-menu")
            .track_focus(&self.focus)
            .size_full()
            .p(px(5.0))
            .flex()
            .flex_col()
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(menu.border))
            .bg(rgb(menu.bg))
            .text_size(px(12.0))
            .text_color(rgb(menu.text))
            .on_key_down(|event: &KeyDownEvent, window, _| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                }
            });
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.item == Item::Separator {
                list = list.child(div().h(px(SEPARATOR_HEIGHT)).px(px(4.0)).flex().items_center().child(div().h(px(1.0)).w_full().bg(rgb(menu.separator))));
                continue;
            }
            let (hover_bg, hover_text) = (menu.hover_bg, menu.hover_text);
            let (item, pin) = (entry.item, self.pin);
            if !entry.segments.is_empty() {
                let recognize = item == Item::Row(Row::Recognize);
                let segments = div().flex_1().flex();
                let mut segments = if recognize {
                    segments.gap(px(4.0)).h(px(24.0))
                } else {
                    segments.gap(px(2.0)).h(px(ITEM_HEIGHT - 6.0))
                };
                for (position, segment) in entry.segments.iter().enumerate() {
                    let item = segment.item;
                    let mut button = div()
                        .id(("pin-menu-segment", index * 8 + position))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(rgb(menu.separator))
                        .text_size(px(11.0))
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .hover(move |style| style.bg(rgb(hover_bg)).text_color(rgb(hover_text)))
                        .child(segment.label.clone())
                        .on_click(move |_, window, cx| {
                            window.remove_window();
                            let _ = pin.update(cx, |pin, window, cx| {
                                pin.menu = None;
                                pin.select(item, window, cx);
                            });
                        });
                    // 识别操作的英文长度差异较大，按各自的文字宽度分配空间。
                    button = if recognize {
                        button.flex_grow(1.0).px(px(3.0))
                    } else {
                        button.flex_1().min_w_0()
                    };
                    if segment.checked {
                        button = button.border_color(rgb(0x2563eb)).text_color(rgb(0x2563eb));
                    }
                    segments = segments.child(button);
                }
                list = list.child(
                    div()
                        .h(px(ITEM_HEIGHT))
                        .flex_none()
                        .pl(px(8.0))
                        .pr(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().w(px(12.0)))
                        .child(div().w(px(64.0)).flex_none().whitespace_nowrap().child(entry.label.clone()))
                        .child(segments),
                );
                continue;
            }
            list = list.child(
                div()
                    .id(("pin-menu-item", index))
                    .h(px(ITEM_HEIGHT))
                    .flex_none()
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(hover_bg)).text_color(rgb(hover_text)))
                    .child(div().w(px(12.0)).text_color(rgb(0x2563eb)).child(if entry.checked { "✓" } else { "" }))
                    .child(div().flex_1().child(entry.label.clone()))
                    .child(div().text_size(px(10.0)).text_color(rgb(0xa1a1aa)).child(entry.shortcut))
                    .on_click(move |_, window, cx| {
                        window.remove_window();
                        let _ = pin.update(cx, |pin, window, cx| {
                            pin.menu = None;
                            pin.select(item, window, cx);
                        });
                    }),
            );
        }
        list
    }
}

pub(super) fn menu_height(items: &[Item]) -> f32 {
    items
        .iter()
        .map(|item| if *item == Item::Separator { SEPARATOR_HEIGHT } else { ITEM_HEIGHT })
        .sum::<f32>()
        + 12.0
}

impl Pin {
    pub(super) fn close_menu(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            let _ = menu.update(cx, |_, window, _| window.remove_window());
            cx.notify();
        }
    }

    /// 在贴图内 `position`（窗口逻辑坐标）处打开右键菜单：独立的弹出窗口，放不下时向上/向左挪进屏幕。
    pub(super) fn open_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        let Some(pin) = window.window_handle().downcast::<Pin>() else {
            return;
        };
        let mut items = Vec::with_capacity(MENU.len() + 3);
        if self.selected_text().is_some() {
            items.extend([Item::CopyText, Item::HighlightText, Item::Separator]);
        }
        if self.animation.is_some() {
            items.extend([Item::Animation, Item::Separator]);
        }
        if self.mirror.is_some() {
            items.extend([Item::Mirror, Item::Separator]);
        }
        items.extend(MENU);
        let height = menu_height(&items);
        let others_hidden = !user_hidden(cx).is_empty();
        let entries: Vec<Entry> = items
            .into_iter()
            .map(|item| {
                let (label, checked) = match item {
                    Item::Solo if others_hidden => (self.text("显示所有贴图"), false),
                    _ => self.label(item),
                };
                let segments = match item {
                    Item::Row(row) => row
                        .items()
                        .iter()
                        .map(|&item| {
                            let (label, checked) = self.segment_label(item, others_hidden);
                            Segment { item, label, checked }
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                Entry { item, label, checked, shortcut: Self::shortcut(item), segments }
            })
            .collect();
        let size = size(px(MENU_WIDTH + 2.0), px(height + 2.0));
        let origin = window.bounds().origin + position;
        let screen = window.display(cx).map(|d| d.bounds());
        let mut at = origin;
        if let Some(screen) = screen {
            if at.y + size.height > screen.origin.y + screen.size.height {
                at.y = (at.y - size.height).max(screen.origin.y);
            }
            if at.x + size.width > screen.origin.x + screen.size.width {
                at.x = (at.x - size.width).max(screen.origin.x);
            }
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(at, size))),
            display_id: window.display(cx).map(|d| d.id()),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let exclude = self.excluded_from_capture();
        match cx.open_window(options, |window, cx| {
            if exclude {
                let _ = crate::native::exclude_from_capture(window);
            }
            cx.new(|cx| PinMenu::new(pin, entries, window, cx))
        }) {
            Ok(handle) => {
                let handle: AnyWindowHandle = handle.into();
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                self.menu = Some(handle);
            }
            Err(error) => crate::logging::event("gpui.pin_menu_failed").message(&error).warn(),
        }
        cx.notify();
    }

    pub(super) fn select(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        match item {
            Item::Recognize(crate::recognition::Mode::Translate) => self.translate(cx),
            Item::Recognize(mode) => self.recognize(mode, cx),
            Item::SelectText => self.toggle_text_select(window, cx),
            Item::CopyText => self.copy_text(cx),
            Item::HighlightText => self.highlight_text(window, cx),
            Item::Copy => self.copy(window, cx),
            Item::Save => self.save(window, cx),
            Item::Topmost => match crate::native::set_topmost(window, !self.topmost) {
                Ok(()) => self.topmost = !self.topmost,
                Err(error) => crate::logging::event("gpui.pin_topmost_failed").message(&error).warn(),
            },
            Item::Lock => {
                self.locked = !self.locked;
                if self.locked {
                    self.annotating = false;
                    self.editor.abort();
                }
            }
            Item::Toolbar => self.toggle_toolbar(window, cx),
            Item::ClickThrough => self.set_click_through(!self.click_through, window, cx),
            Item::Solo => {
                let keep = window.window_handle();
                cx.defer(move |cx| solo(cx, keep));
            }
            Item::HideAll => cx.defer(toggle_all),
            Item::Transform(action) => self.transform(action, cx),
            Item::Opacity(index) => self.opacity = OPACITIES[index],
            Item::ClearAnnotations => {
                self.editor.clear();
                self.after_edit(window, cx);
            }
            Item::Animation => self.toggle_animation(cx),
            Item::Mirror => self.toggle_mirror(cx),
            Item::Close => window.remove_window(),
            Item::Separator | Item::Row(_) => {}
        }
        cx.notify();
    }

    pub(super) fn label(&self, item: Item) -> (String, bool) {
        match item {
            Item::Recognize(mode) => (
                self.text(match mode {
                    crate::recognition::Mode::Ocr => "识别文字",
                    crate::recognition::Mode::Qr => "识别二维码 / 条形码",
                    crate::recognition::Mode::Translate => "翻译图片",
                }),
                false,
            ),
            Item::SelectText => (self.text("选择文字"), self.text_select.is_some()),
            Item::CopyText => (self.text("复制所选文字"), false),
            Item::HighlightText => (self.text("高亮所选文字"), false),
            Item::Copy => (self.text("复制图片"), false),
            Item::Save => (self.text("保存图片"), false),
            Item::Topmost => (self.text("窗口置顶"), self.topmost),
            Item::Lock => (self.text("锁定贴图"), self.locked),
            Item::Toolbar => (self.text("显示工具栏"), self.toolbar),
            Item::ClearAnnotations => (self.text("清空标注"), false),
            Item::ClickThrough => (self.text("鼠标穿透"), self.click_through),
            Item::Solo => (self.text("只显示此贴图"), false),
            Item::HideAll => (self.text("隐藏所有贴图"), false),
            Item::Transform(action) => (
                self.text(match action {
                    Transform::RotateLeft => "左转",
                    Transform::RotateRight => "右转",
                    Transform::FlipHorizontal => "水平翻转",
                    Transform::FlipVertical => "垂直翻转",
                    Transform::Grayscale => "灰度",
                    Transform::Invert => "反色",
                    Transform::Reset => "恢复原图",
                }),
                false,
            ),
            Item::Opacity(index) => (
                format!("{} {}%", self.text("不透明度"), (OPACITIES[index] * 100.0) as u32),
                (self.opacity - OPACITIES[index]).abs() < 0.001,
            ),
            Item::Animation => (self.text("播放动画"), self.animation.as_ref().is_some_and(|a| a.playing)),
            Item::Mirror => (self.text("实时更新"), self.mirror.as_ref().is_some_and(|m| m.running)),
            Item::Close => (self.text("关闭贴图"), false),
            Item::Separator => (String::new(), false),
            Item::Row(row) => (self.text(row.title()), false),
        }
    }

    /// 合并行里分段按钮的短文案与选中状态。
    pub(super) fn segment_label(&self, item: Item, others_hidden: bool) -> (String, bool) {
        let key = match item {
            Item::Recognize(crate::recognition::Mode::Ocr) => "文字",
            Item::Recognize(crate::recognition::Mode::Qr) => "扫码",
            Item::Recognize(crate::recognition::Mode::Translate) => "翻译",
            Item::Solo if others_hidden => "显示全部",
            Item::Solo => "仅显示此张",
            Item::HideAll => "全部隐藏",
            Item::Transform(Transform::RotateLeft) => "向左",
            Item::Transform(Transform::RotateRight) => "向右",
            Item::Transform(Transform::FlipHorizontal) => "水平",
            Item::Transform(Transform::FlipVertical) => "垂直",
            Item::Transform(Transform::Grayscale) => "灰度",
            Item::Transform(Transform::Invert) => "反相",
            Item::Transform(Transform::Reset) => "还原",
            Item::Opacity(index) => return (format!("{}%", (OPACITIES[index] * 100.0) as u32), self.label(item).1),
            _ => return self.label(item),
        };
        (self.text(key), false)
    }

    pub(super) fn shortcut(item: Item) -> &'static str {
        match item {
            Item::SelectText => "T",
            Item::CopyText => "Ctrl+C",
            Item::HighlightText => "H",
            Item::Copy => "Ctrl+C",
            Item::Save => "Ctrl+S",
            Item::ClickThrough => "Ctrl+Alt+P",
            Item::Toolbar => "Space",
            Item::Close => "Esc",
            _ => "",
        }
    }
}
