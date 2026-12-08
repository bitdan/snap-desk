// GIF 调色：在 GPU 上把画面量化成 256 色（k-means），再把每个像素映射成调色板序号。
// 调色板跨帧保留：下一帧从上一帧的结果开始迭代，几轮就收敛，颜色也不会逐帧跳动。
// 用不上的颜色（这一轮没有像素选中）改用误差最大的像素的颜色，补上画面里没被覆盖的颜色。
//
// 缓冲：palette 为 256 个 0x00BBGGRR；sums 为每色 (r, g, b, 像素数) 的累加，之后 256 个“最差像素”
// （高 8 位为量化后的误差，低 24 位为颜色），最后一个字是迭代计数；indices 每个字装 4 个相邻像素的序号。

// size：画面宽、高、序号字数、每行调用数（展开二维调度用）；
// sample：统计取样的字数（每 SAMPLE 个字取一个）、统计通道每行调用数。
struct Params {
    size: vec4<u32>,
    sample: vec4<u32>,
}
@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var frame: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> palette: array<u32, 256>;
@group(0) @binding(3) var<storage, read_write> sums: array<atomic<u32>, 1281>;
@group(0) @binding(4) var<storage, read_write> indices: array<u32>;

const WORST: u32 = 1024u;
const COUNTER: u32 = 1280u;
// 统计只取每 8 个字（32 个像素）中的一个，k-means 的均值不需要全部像素。
const SAMPLE: u32 = 8u;

var<workgroup> colors: array<vec3<i32>, 256>;
var<workgroup> bins: array<atomic<u32>, 1024>;

fn unpack(color: u32) -> vec3<i32> {
    return vec3<i32>(i32(color & 255u), i32((color >> 8u) & 255u), i32((color >> 16u) & 255u));
}

fn pack(color: vec3<i32>) -> u32 {
    let c = vec3<u32>(clamp(color, vec3<i32>(0), vec3<i32>(255)));
    return c.x | (c.y << 8u) | (c.z << 16u);
}

fn pixel(index: u32) -> vec3<i32> {
    let x = index % params.size.x;
    let y = index / params.size.x;
    let t = textureLoad(frame, vec2<i32>(i32(x), i32(y)), 0);
    return vec3<i32>(round(t.rgb * 255.0));
}

// 最近的调色板颜色：返回 (序号, 距离平方)；相同距离取序号小的，结果确定。
fn nearest(color: vec3<i32>) -> vec2<u32> {
    var best = 0u;
    var best_distance = 0x7fffffffu;
    for (var i = 0u; i < 256u; i += 1u) {
        let d = color - colors[i];
        let distance = u32(dot(d, d));
        if (distance < best_distance) {
            best_distance = distance;
            best = i;
            if (distance == 0u) {
                break;
            }
        }
    }
    return vec2<u32>(best, best_distance);
}

fn load_palette(local: u32) {
    for (var i = local * 4u; i < local * 4u + 4u; i += 1u) {
        colors[i] = unpack(palette[i]);
    }
}

fn word_index(global: vec3<u32>, row: u32) -> u32 {
    return global.y * row + global.x;
}

// 首帧：按画面等距取 256 个像素作初值。
@compute @workgroup_size(256)
fn cs_seed(@builtin(local_invocation_index) local: u32) {
    let total = params.size.x * params.size.y;
    let index = min(total - 1u, (local * 2u + 1u) * total / 512u);
    palette[local] = pack(pixel(index));
}

fn add_run(bin: u32, sum: vec3<u32>, count: u32) {
    atomicAdd(&bins[bin * 4u], sum.x);
    atomicAdd(&bins[bin * 4u + 1u], sum.y);
    atomicAdd(&bins[bin * 4u + 2u], sum.z);
    atomicAdd(&bins[bin * 4u + 3u], count);
}

// 统计取样像素最近的颜色：同一调用里连续同色的像素先合并，再在工作组内累加、并到全局，
// 大片同色（背景）时原子操作的争用少得多。
@compute @workgroup_size(64)
fn cs_accumulate(@builtin(global_invocation_id) global: vec3<u32>, @builtin(local_invocation_index) local: u32, @builtin(workgroup_id) group: vec3<u32>) {
    load_palette(local);
    for (var i = local * 16u; i < local * 16u + 16u; i += 1u) {
        atomicStore(&bins[i], 0u);
    }
    workgroupBarrier();
    let sample = word_index(global, params.sample.y);
    // 每 SAMPLE 个字取一个，取哪个随序号错开，各列都能取到。
    let word = sample * SAMPLE + sample % SAMPLE;
    let total = params.size.x * params.size.y;
    var worst = 0u;
    if (sample < params.sample.x && word < params.size.z) {
        var last = vec3<i32>(-1);
        var bin = 0u;
        var sum = vec3<u32>(0u);
        var count = 0u;
        for (var k = 0u; k < 4u; k += 1u) {
            let index = word * 4u + k;
            if (index >= total) {
                break;
            }
            let color = pixel(index);
            if (any(color != last)) {
                let found = nearest(color);
                if (count > 0u && found.x != bin) {
                    add_run(bin, sum, count);
                    sum = vec3<u32>(0u);
                    count = 0u;
                }
                bin = found.x;
                last = color;
                // 误差最大 3 × 255²，右移 10 位后放进高 8 位。
                worst = max(worst, (min(found.y >> 10u, 255u) << 24u) | pack(color));
            }
            sum += vec3<u32>(color);
            count += 1u;
        }
        if (count > 0u) {
            add_run(bin, sum, count);
        }
    }
    workgroupBarrier();
    for (var i = local * 16u; i < local * 16u + 16u; i += 1u) {
        let value = atomicLoad(&bins[i]);
        if (value != 0u) {
            atomicAdd(&sums[i], value);
        }
    }
    if (worst >= (1u << 24u)) {
        let groups = params.sample.y / 64u;
        atomicMax(&sums[WORST + (group.y * groups + group.x + local) % 256u], worst);
    }
}

// 每种颜色移到选中它的像素的平均值；没被选中的换成误差最大的像素颜色（没有时保持不变）。累加清零，供下一轮使用。
@compute @workgroup_size(256)
fn cs_update(@builtin(local_invocation_index) local: u32) {
    let bin = local * 4u;
    let count = atomicLoad(&sums[bin + 3u]);
    if (count > 0u) {
        let half = count / 2u;
        let mean = vec3<u32>(atomicLoad(&sums[bin]) + half, atomicLoad(&sums[bin + 1u]) + half, atomicLoad(&sums[bin + 2u]) + half) / count;
        palette[local] = pack(vec3<i32>(mean));
    } else {
        // 不同的空色取不同的“最差像素”：按迭代计数错开，避免都挤到同一个颜色上。
        let round = atomicLoad(&sums[COUNTER]);
        let worst = atomicLoad(&sums[WORST + (local * 37u + round * 11u) % 256u]);
        if (worst >= (1u << 24u)) {
            palette[local] = worst & 0xffffffu;
        }
    }
    atomicStore(&sums[bin], 0u);
    atomicStore(&sums[bin + 1u], 0u);
    atomicStore(&sums[bin + 2u], 0u);
    atomicStore(&sums[bin + 3u], 0u);
    storageBarrier();
    workgroupBarrier();
    atomicStore(&sums[WORST + local], 0u);
    if (local == 0u) {
        atomicAdd(&sums[COUNTER], 1u);
    }
}

// 按最终调色板写出每个像素的序号；与前一个像素同色时直接沿用。
@compute @workgroup_size(64)
fn cs_map(@builtin(global_invocation_id) global: vec3<u32>, @builtin(local_invocation_index) local: u32) {
    load_palette(local);
    workgroupBarrier();
    let word = word_index(global, params.size.w);
    if (word >= params.size.z) {
        return;
    }
    let total = params.size.x * params.size.y;
    var packed = 0u;
    var last = vec3<i32>(-1);
    var found = 0u;
    for (var k = 0u; k < 4u; k += 1u) {
        let index = word * 4u + k;
        if (index < total) {
            let color = pixel(index);
            if (any(color != last)) {
                found = nearest(color).x;
                last = color;
            }
            packed = packed | (found << (8u * k));
        }
    }
    indices[word] = packed;
}
