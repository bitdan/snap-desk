// BGRA → NV12（BT.601 有限范围），与 snap-core recording/encoder/pixels.rs 的整数公式逐位一致：
// 每个 2×2 块的四个像素各算一个 Y，色度取四个像素 RGB 的平均（四舍五入）后只算一次。
// 每个调用处理 4×2 个像素（两个 2×2 块），正好写满 Y 平面两行各一个 u32 和 UV 平面一个 u32，
// 不同调用之间不会写同一个字，无需原子操作。行宽（stride）按 4 字节对齐，超出画面的补边按黑色计算。

// 画面宽、高、行宽（字节，4 的倍数）、未用。
@group(0) @binding(0) var<uniform> size: vec4<u32>;
@group(0) @binding(1) var frame: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> words: array<u32>;

fn rgb_at(x: u32, y: u32) -> vec3<i32> {
    if (x >= size.x || y >= size.y) {
        return vec3<i32>(0);
    }
    let t = textureLoad(frame, vec2<i32>(i32(x), i32(y)), 0);
    return vec3<i32>(round(t.rgb * 255.0));
}

fn luma(p: vec3<i32>) -> u32 {
    return u32(clamp(((66 * p.r + 129 * p.g + 25 * p.b + 128) >> 8u) + 16, 16, 235));
}

@compute @workgroup_size(8, 8)
fn cs_nv12(@builtin(global_invocation_id) id: vec3<u32>) {
    let stride = size.z;
    let column = id.x;
    let pair = id.y;
    if (column * 4u >= stride || pair * 2u >= size.y) {
        return;
    }
    let y0 = pair * 2u;
    var top = 0u;
    var bottom = 0u;
    var chroma = 0u;
    for (var k = 0u; k < 2u; k += 1u) {
        let x = column * 4u + k * 2u;
        let a = rgb_at(x, y0);
        let b = rgb_at(x + 1u, y0);
        let c = rgb_at(x, y0 + 1u);
        let d = rgb_at(x + 1u, y0 + 1u);
        let shift = 16u * k;
        top = top | ((luma(a) | (luma(b) << 8u)) << shift);
        bottom = bottom | ((luma(c) | (luma(d) << 8u)) << shift);
        let m = (a + b + c + d + vec3<i32>(2)) / 4;
        let cb = u32(clamp(((-38 * m.r - 74 * m.g + 112 * m.b + 128) >> 8u) + 128, 16, 240));
        let cr = u32(clamp(((112 * m.r - 94 * m.g - 18 * m.b + 128) >> 8u) + 128, 16, 240));
        chroma = chroma | ((cb | (cr << 8u)) << shift);
    }
    let row = stride / 4u;
    words[y0 * row + column] = top;
    words[(y0 + 1u) * row + column] = bottom;
    words[(size.y + pair) * row + column] = chroma;
}
