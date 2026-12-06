//! 录屏画质测量（手动运行，默认忽略）：
//! `cargo test --release -p snap-core quality_bench -- --ignored --nocapture`
//!
//! 生成 1080p 的“屏幕内容”（白底细字、彩色界面块，先静止再滚动），按“均衡”画质的码率编码，
//! 再解码回 BGRA，逐帧计算与原图的 PSNR（dB，越高越接近原图；40 以上肉眼基本看不出差别）。
//! 分别报告硬件（自动编码）与软件编码，以及静止段、滚动段的平均值和最差帧。
use super::*;
use crate::{
    capture::Rect,
    recording::{
        config::{RecorderConfig, RecordingQuality},
        decoder::{Decoder, Packet},
    },
};

const SIZE: (u32, u32) = (1920, 1080);
const FPS: u32 = 60;
const STILL: u32 = 60;
const SCROLL: u32 = 120;
/// 滚动段每帧向上移动的像素。
const SPEED: u32 = 14;

/// 一页“文档”：白底，深色 1–2 像素笔画组成的字行，夹几块彩色按钮与彩色字。`offset` 为滚动距离。
fn frame(offset: u32, colored: bool) -> BgraImage {
    let (w, h) = SIZE;
    let mut image = BgraImage::new(w, h);
    for y in 0..h {
        let page_y = y + offset;
        let line = page_y / 22;
        let in_text_row = page_y % 22 >= 5 && page_y % 22 < 17;
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let mut px = [255u8, 255, 255, 255];
            // 左侧彩色侧栏与按钮块。
            if x < 220 {
                px = if colored { [0xf4, 0xf0, 0xec, 255] } else { [0xf0, 0xf0, 0xf0, 255] };
                if colored && line % 4 == 0 && (16..200).contains(&x) && in_text_row {
                    px = [0xe8, 0x6a, 0x3b, 255];
                }
            } else if in_text_row && (260..w - 80).contains(&x) {
                // 伪随机“字形”：每 8 像素一个字，竖笔、横笔按哈希决定，模拟抗锯齿的灰边。
                let glyph = (x - 260) / 8;
                let seed = (glyph.wrapping_mul(2_654_435_761) ^ line.wrapping_mul(40_503)) as u64;
                let gx = (x - 260) % 8;
                let gy = page_y % 22 - 5;
                let vertical = gx == (seed % 5) as u32 + 1;
                let horizontal = gy == ((seed >> 3) % 10) as u32 + 1 && gx < 6;
                let gap = (seed >> 7) % 7 == 0;
                if !gap && (vertical || horizontal) {
                    // 每 6 行有一行彩色链接字。
                    px = if colored && line % 6 == 3 { [0xd0, 0x60, 0x20, 255] } else { [0x20, 0x20, 0x20, 255] };
                } else if !gap && gx == (seed % 5) as u32 + 2 && vertical == false && gy % 3 == 0 {
                    px = [0xa0, 0xa0, 0xa0, 255];
                }
            }
            image.data[i..i + 4].copy_from_slice(&px);
        }
    }
    image
}

fn offset_of(index: u32) -> u32 {
    index.saturating_sub(STILL) * SPEED
}

/// 两幅 BGRA 在 RGB 上的 PSNR（dB）。
fn psnr(a: &BgraImage, b: &BgraImage) -> f64 {
    let mut sum = 0u64;
    let mut count = 0u64;
    for (p, q) in a.data.chunks_exact(4).zip(b.data.chunks_exact(4)) {
        for c in 0..3 {
            let d = i64::from(p[c]) - i64::from(q[c]);
            sum += (d * d) as u64;
            count += 1;
        }
    }
    let mse = sum as f64 / count as f64;
    if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }
}

fn measure(preference: EncodingPreference, quality: RecordingQuality, colored: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bench.mp4");
    let mut config = RecorderConfig::for_region(Rect { x: 0, y: 0, width: SIZE.0, height: SIZE.1 });
    config.fps = FPS;
    config.quality = quality;
    let bitrate = config.target_bitrate();
    let step = 10_000_000 / i64::from(FPS);
    let frames = STILL + SCROLL;
    let mut encoder = create(&path, SIZE.0, SIZE.1, FPS, bitrate, config.target_quality(), preference, OutputFormat::Mp4, false).unwrap();
    for i in 0..frames {
        encoder.push(&frame(offset_of(i), colored), i64::from(i) * step).unwrap();
    }
    encoder.finish(i64::from(frames) * step).unwrap();
    let kind = format!("{:?}", encoder.kind());
    drop(encoder);
    let bytes = std::fs::metadata(&path).unwrap().len();
    let mut decoder = Decoder::open(&path, SIZE).unwrap();
    let (mut still, mut scroll) = (Vec::new(), Vec::new());
    while let Some(packet) = decoder.next().unwrap() {
        if let Packet::Video { pts, image } = packet {
            let index = ((pts + step / 2) / step) as u32;
            if index >= frames {
                continue;
            }
            let value = psnr(&frame(offset_of(index), colored), &image);
            if index < STILL { still.push(value) } else { scroll.push(value) }
        }
    }
    let avg = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let min = |v: &[f64]| v.iter().cloned().fold(f64::INFINITY, f64::min);
    println!(
        "{preference:?} ({kind}) {quality:?} {}: {:.1} Mbps 目标, 实际 {:.1} Mbps | 静止 平均 {:.2} dB 最差 {:.2} | 滚动 平均 {:.2} dB 最差 {:.2} | 帧 {}",
        if colored { "彩色字" } else { "灰字" },
        f64::from(bitrate) / 1e6,
        bytes as f64 * 8.0 / (f64::from(frames) / f64::from(FPS)) / 1e6,
        avg(&still),
        min(&still),
        avg(&scroll),
        min(&scroll),
        still.len() + scroll.len(),
    );
}

/// 只做颜色转换（BGRA → NV12 → BGRA，不编码）能达到的上限：4:2:0 色度减半与有限范围量化的损失。
fn conversion_ceiling() {
    let (grey, colored) = (frame(0, false), frame(0, true));
    let roundtrip = |image: &BgraImage| {
        let len = super::pixels::nv12_len(image.width, image.height).unwrap();
        let mut data = vec![std::mem::MaybeUninit::<u8>::uninit(); len];
        super::pixels::nv12_into(image, &mut data).unwrap();
        // SAFETY: nv12_into 写满了全部 len 字节。
        let data: Vec<u8> = data.into_iter().map(|b| unsafe { b.assume_init() }).collect();
        let w = image.width as usize + (image.width as usize & 1);
        let h = image.height as usize + (image.height as usize & 1);
        crate::recording::decoder::nv12_to_bgra(&data, w, h, image.width, image.height).unwrap()
    };
    println!("仅颜色转换: 灰字 {:.2} dB / 彩色字 {:.2} dB", psnr(&grey, &roundtrip(&grey)), psnr(&colored, &roundtrip(&colored)));
}

#[test]
#[ignore]
fn quality_bench() {
    conversion_ceiling();
    for colored in [false, true] {
        for quality in [RecordingQuality::Economy, RecordingQuality::Balanced, RecordingQuality::High] {
            measure(EncodingPreference::Auto, quality, colored);
        }
        measure(EncodingPreference::Software, RecordingQuality::Balanced, colored);
    }
}
