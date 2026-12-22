//! 可选颜色圆点：标注工具栏的色板、贴图阴影颜色、录屏美化的点击颜色共用。
//!
//! 不在带底色的圆形上直接加 `border_*`：GPUI 先按整圆铺底色，再单独叠一层边框，两层在同一条外边缘上
//! 各做一次抗锯齿，底色会从浅色边框外侧漏出一圈杂边，看起来发虚。这里把色块与选中圈拆成两个大小不同的
//! 圆，中间留空隙，每条边缘只画一次。
use gpui_kit::*;

/// 圆点占位（含选中圈）的边长。取 4 的倍数，125%、150% 缩放下仍是整数物理像素。
const SIZE: f32 = 20.0;
/// 未选中、选中时色块的直径；选中时缩小，与外圈隔开 2px，色块与外圈同色时也分得清。
const DOT: f32 = 16.0;
const DOT_SELECTED: f32 = 12.0;
/// 色块与面板底色的对比度低于此值时补一圈细描边（浅色主题的白、深色主题的黑）。
const OUTLINE_BELOW: f32 = 1.5;

/// 颜色圆点；`ring` 为选中圈颜色。外框始终留着 2px 边框位置，调用方可在拖动经过时只改 `border_color`。
pub fn color_dot(color: u32, ring: u32, selected: bool) -> Div {
    let palette = crate::theme::c();
    let mut dot = div().flex_none().size(px(if selected { DOT_SELECTED } else { DOT })).rounded_full().bg(rgb(color));
    if contrast(color, palette.surface) < OUTLINE_BELOW {
        // 只有色块与面板颜色相近时才描边，漏出的底色本来就看不出来。
        dot = dot.border_1().border_color(rgba((palette.muted << 8) | 0x99));
    }
    let frame = div().flex().flex_none().items_center().justify_center().size(px(SIZE)).rounded_full().border_2().child(dot);
    if selected { frame.border_color(rgb(ring)) } else { frame }
}

/// WCAG 对比度（1–21）。
fn contrast(a: u32, b: u32) -> f32 {
    let luminance = |color: u32| {
        let channel = |shift: u32| {
            let value = ((color >> shift) & 0xff) as f32 / 255.0;
            if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::{contrast, OUTLINE_BELOW};
    use crate::theme::{DARK_PALETTE, LIGHT_PALETTE};

    #[test]
    fn only_colors_close_to_the_surface_get_an_outline() {
        let outlined = |color, surface| contrast(color, surface) < OUTLINE_BELOW;
        assert!(outlined(0xffffff, LIGHT_PALETTE.surface));
        assert!(!outlined(0x000000, LIGHT_PALETTE.surface));
        assert!(!outlined(0xef4444, LIGHT_PALETTE.surface));
        assert!(outlined(0x000000, DARK_PALETTE.surface));
        assert!(outlined(0x18181b, DARK_PALETTE.surface));
        assert!(!outlined(0xffffff, DARK_PALETTE.surface));
        assert!(!outlined(0x3b5bdb, DARK_PALETTE.surface));
    }
}
