// 键鼠特效：移动尾迹 / 拖动轨迹 / 滚轮箭头（抗锯齿线段）与点击波纹（圆环）。
// 每个特效画成一个矩形实例，片元里按距离算覆盖率；按提交顺序做 alpha 混合，
// 与 CPU 端 draw_segment / draw_ripple 的“颜色 × 覆盖率 + 原色 × (1 − 覆盖率)”一致。

struct Mark {
    // 线段：起点 x, y、终点 x, y；波纹：圆心 x, y、半径、半个环宽。
    a: vec4<f32>,
    // x：线段半宽；y：透明度；z：类型（0 线段，1 波纹）。
    b: vec4<f32>,
    // RGB（0–1）。
    color: vec4<f32>,
    // 实例矩形 x0, y0, x1, y1（输出像素）。
    bounds: vec4<f32>,
}

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
}

@group(0) @binding(0) var<storage, read> marks: array<Mark>;
// 画布宽、高（输出像素）。
@group(0) @binding(1) var<uniform> canvas: vec4<f32>;

// 两个三角形组成的矩形：顶点 1、4、5 在右边，2、3、5 在下边。
fn quad_corner(bounds: vec4<f32>, vertex: u32) -> vec4<f32> {
    let right = vertex == 1u || vertex == 4u || vertex == 5u;
    let down = vertex == 2u || vertex == 3u || vertex == 5u;
    let x = select(bounds.x, bounds.z, right);
    let y = select(bounds.y, bounds.w, down);
    return vec4<f32>(x / canvas.x * 2.0 - 1.0, 1.0 - y / canvas.y * 2.0, 0.0, 1.0);
}

@vertex
fn vs_mark(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> VertexOut {
    var out: VertexOut;
    out.pos = quad_corner(marks[instance].bounds, vertex);
    out.index = instance;
    return out;
}

@fragment
fn fs_mark(v: VertexOut) -> @location(0) vec4<f32> {
    let m = marks[v.index];
    let p = v.pos.xy;
    var cover = 0.0;
    if (m.b.z < 0.5) {
        let p0 = m.a.xy;
        let delta = m.a.zw - p0;
        let length2 = dot(delta, delta);
        var t = 0.0;
        if (length2 > 0.0) {
            t = clamp(dot(p - p0, delta) / length2, 0.0, 1.0);
        }
        cover = clamp(m.b.x + 0.5 - distance(p, p0 + t * delta), 0.0, 1.0) * m.b.y;
    } else {
        let d = distance(p, m.a.xy);
        cover = clamp(1.0 - abs(d - m.a.z) / m.a.w, 0.0, 1.0) * m.b.y;
    }
    if (cover <= 0.0) {
        discard;
    }
    return vec4<f32>(m.color.rgb, cover);
}
