// 光标：按缩放与倾斜做逆映射，热点对准光标位置；光标图像按预乘 alpha 双线性采样（图像外为透明），
// 与 CPU 端 draw_cursor / sprite_sample 相同。输出预乘颜色，混合方式为 One / OneMinusSrcAlpha。

struct Cursor {
    // 热点的输出位置 x, y、倍率。
    place: vec4<f32>,
    // 倾斜角的 cos、sin，热点在光标图像中的 x, y。
    turn: vec4<f32>,
    // 实例矩形 x0, y0, x1, y1（输出像素）。
    bounds: vec4<f32>,
    // 画布宽、高。
    canvas: vec4<f32>,
}

@group(0) @binding(0) var<uniform> c: Cursor;
@group(0) @binding(1) var cursor_tex: texture_2d<f32>;

@vertex
fn vs_cursor(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let right = vertex == 1u || vertex == 4u || vertex == 5u;
    let down = vertex == 2u || vertex == 3u || vertex == 5u;
    let x = select(c.bounds.x, c.bounds.z, right);
    let y = select(c.bounds.y, c.bounds.w, down);
    return vec4<f32>(x / c.canvas.x * 2.0 - 1.0, 1.0 - y / c.canvas.y * 2.0, 0.0, 1.0);
}

// 光标纹理存原始 RGBA，取样时预乘，等价于 CPU 先预乘再插值。
fn premultiplied(x: i32, y: i32) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(cursor_tex));
    if (x < 0 || y < 0 || x >= size.x || y >= size.y) {
        return vec4<f32>(0.0);
    }
    let t = textureLoad(cursor_tex, vec2<i32>(x, y), 0);
    return vec4<f32>(t.rgb * t.a, t.a);
}

@fragment
fn fs_cursor(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let d = pos.xy - c.place.xy;
    let scale = c.place.z;
    let ux = (d.x * c.turn.x + d.y * c.turn.y) / scale + c.turn.z - 0.5;
    let uy = (-d.x * c.turn.y + d.y * c.turn.x) / scale + c.turn.w - 0.5;
    let fx = floor(ux);
    let fy = floor(uy);
    let tx = ux - fx;
    let ty = uy - fy;
    let x0 = i32(fx);
    let y0 = i32(fy);
    let top = mix(premultiplied(x0, y0), premultiplied(x0 + 1, y0), tx);
    let bottom = mix(premultiplied(x0, y0 + 1), premultiplied(x0 + 1, y0 + 1), tx);
    let color = mix(top, bottom, ty);
    if (color.a <= 0.0) {
        discard;
    }
    return color;
}
