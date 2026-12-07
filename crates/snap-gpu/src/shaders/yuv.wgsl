// 解码得到的 NV12（BT.601 有限范围）→ BGRA 录制画面纹理，每帧合成前画一遍。
// 与 snap-core recording/decoder.rs 的 nv12_to_bgra 同一整数公式：色度按 2×2 块取最近值，结果逐位一致。

@group(0) @binding(0) var luma_tex: texture_2d<f32>;
@group(0) @binding(1) var chroma_tex: texture_2d<f32>;

@vertex
fn vs_full(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

// 8 位归一化值还原成字节。
fn byte_of(v: f32) -> i32 {
    return i32(round(v * 255.0));
}

// 与 CPU 相同的 ((v + 128) >> 8) 并夹到 0–255；写入 8 位归一化目标时还原为同一字节。
fn channel(v: i32) -> f32 {
    return f32(clamp((v + 128) >> 8u, 0, 255)) / 255.0;
}

@fragment
fn fs_yuv(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(floor(pos.xy));
    let c = 298 * (byte_of(textureLoad(luma_tex, p, 0).r) - 16);
    let uv = textureLoad(chroma_tex, p / 2, 0).rg;
    let d = byte_of(uv.x) - 128;
    let e = byte_of(uv.y) - 128;
    // 目标为 BGRA 纹理，着色器按 RGBA 输出。
    return vec4<f32>(channel(c + 409 * e), channel(c - 100 * d - 208 * e), channel(c + 516 * d), 1.0);
}
