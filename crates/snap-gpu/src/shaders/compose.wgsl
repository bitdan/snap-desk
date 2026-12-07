// 画面合成：底图（背景 + 阴影）→ 按镜头视野双线性采样录制画面（圆角遮罩，多视野平均即运动模糊）→ 聚光压暗。
// 与 CPU 合成器（snap-core recording/polish/compose.rs）逐像素同一算法；像素坐标以输出像素为单位，
// 片元位置 pos.xy 是像素中心（x + 0.5, y + 0.5），与 CPU 端的 `x as f64 + 0.5` 一致。

struct Compose {
    // 画面内框：x, y, 宽, 高（输出像素）。
    inner: vec4<f32>,
    // 内框所在的整像素范围 x0, y0, x1, y1（左闭右开），视野与聚光只作用在这里。
    clip: vec4<f32>,
    // 圆角半径、视野个数、录制画面宽、高。
    params: vec4<f32>,
    // 聚光圆心 x, y、半径、强度（0–1）；强度小于 0.01 时不画。
    spot: vec4<f32>,
    // 每个视野：左上角 x, y（录制画面像素）与横、纵向比例（视野宽 / 内框宽）。
    views: array<vec4<f32>, 8>,
}

@group(0) @binding(0) var<uniform> u: Compose;
@group(0) @binding(1) var base_tex: texture_2d<f32>;
@group(0) @binding(2) var source_tex: texture_2d<f32>;

// 覆盖整个画布的大三角形，不需要顶点缓冲。
@vertex
fn vs_full(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

fn edge(v: f32, lo: f32, hi: f32) -> f32 {
    return clamp(min(v - lo + 0.5, hi - v + 0.5), 0.0, 1.0);
}

// 圆角矩形在像素中心的覆盖率（0–1），边缘抗锯齿；与 CPU 的 Layout::coverage 相同。
fn coverage(p: vec2<f32>) -> f32 {
    let ix = u.inner.x;
    let iy = u.inner.y;
    let iw = u.inner.z;
    let ih = u.inner.w;
    let r = u.params.x;
    let inside = min(edge(p.x, ix, ix + iw), edge(p.y, iy, iy + ih));
    if (r <= 0.0 || inside <= 0.0) {
        return inside;
    }
    let c = vec2<f32>(clamp(p.x, ix + r, ix + iw - r), clamp(p.y, iy + r, iy + ih - r));
    return min(inside, clamp(r - distance(p, c) + 0.5, 0.0, 1.0));
}

fn texel(x: i32, y: i32) -> vec3<f32> {
    return textureLoad(source_tex, vec2<i32>(x, y), 0).rgb;
}

// 一个视野下的双线性采样；越界的采样点夹到画面边缘（与 CPU 的 clamp 相同）。
fn sample_view(p: vec2<f32>, view: vec4<f32>) -> vec3<f32> {
    let limit_x = i32(u.params.z) - 1;
    let limit_y = i32(u.params.w) - 1;
    let sx = view.x + (p.x - u.inner.x) * view.z - 0.5;
    let sy = view.y + (p.y - u.inner.y) * view.w - 0.5;
    let fx = floor(sx);
    let fy = floor(sy);
    let wx = sx - fx;
    let wy = sy - fy;
    let x0 = clamp(i32(fx), 0, limit_x);
    let x1 = clamp(i32(fx) + 1, 0, limit_x);
    let y0 = clamp(i32(fy), 0, limit_y);
    let y1 = clamp(i32(fy) + 1, 0, limit_y);
    let top = mix(texel(x0, y0), texel(x1, y0), wx);
    let bottom = mix(texel(x0, y1), texel(x1, y1), wx);
    return mix(top, bottom, wy);
}

@fragment
fn fs_compose(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = pos.xy;
    var color = textureLoad(base_tex, vec2<i32>(floor(p)), 0).rgb;
    let in_clip = p.x > u.clip.x && p.x < u.clip.z && p.y > u.clip.y && p.y < u.clip.w;
    let count = i32(u.params.y);
    if (in_clip && count > 0) {
        let cover = coverage(p);
        if (cover > 0.0) {
            var sum = vec3<f32>(0.0);
            for (var i = 0; i < count; i += 1) {
                sum += sample_view(p, u.views[i]);
            }
            color = mix(color, sum / f32(count), cover);
        }
    }
    let radius = u.spot.z;
    if (in_clip && u.spot.w >= 0.01 && radius > 0.0) {
        let d = distance(p, u.spot.xy);
        if (d > radius) {
            // 圈外按 smoothstep 过渡（羽化宽度为半径的 35%），最多压暗 55%。
            let t = min((d - radius) / (radius * 0.35), 1.0);
            let mask = t * t * (3.0 - 2.0 * t);
            color = color * (1.0 - 0.55 * u.spot.w * mask);
        }
    }
    return vec4<f32>(color, 1.0);
}
