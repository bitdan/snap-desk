// CPU 栅格化的文字类叠加层（按键提示等）：纹理已是预乘 BGRA，按像素一一对应贴到画布上，
// 混合方式为 One / OneMinusSrcAlpha。内容不变时不重新上传。

struct Overlay {
    // 叠加层左上角 x, y 与宽、高（输出像素）。
    rect: vec4<f32>,
    // 画布宽、高。
    canvas: vec4<f32>,
}

@group(0) @binding(0) var<uniform> o: Overlay;
@group(0) @binding(1) var overlay_tex: texture_2d<f32>;

@vertex
fn vs_overlay(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let right = vertex == 1u || vertex == 4u || vertex == 5u;
    let down = vertex == 2u || vertex == 3u || vertex == 5u;
    let x = select(o.rect.x, o.rect.x + o.rect.z, right);
    let y = select(o.rect.y, o.rect.y + o.rect.w, down);
    return vec4<f32>(x / o.canvas.x * 2.0 - 1.0, 1.0 - y / o.canvas.y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_overlay(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let local = vec2<i32>(floor(pos.xy - o.rect.xy));
    return textureLoad(overlay_tex, local, 0);
}
