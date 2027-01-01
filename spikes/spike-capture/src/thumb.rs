//! 原图 PNG 落盘与 360px 缩略图（JPEG q=82 vs 无损 WebP）编码基准

use crate::error::CaptureError;
use crate::wgc::CapturedFrame;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, RgbaImage};
use serde::Serialize;
use std::path::Path;
use std::time::Instant;

/// 缩略图与原图编码基准结果
#[derive(Debug, Clone, Serialize)]
pub struct EncodingBenchmark {
    pub full_png_ms: f64,
    pub full_png_kb: f64,
    pub thumb_width: u32,
    pub thumb_height: u32,
    pub resize_ms: f64,
    pub jpeg_q82_ms: f64,
    pub jpeg_q82_kb: f64,
    pub webp_lossless_ms: f64,
    pub webp_lossless_kb: f64,
}

fn elapsed_ms(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

fn bytes_to_kb(bytes: usize) -> f64 {
    ((bytes as f64) / 1024.0 * 100.0).round() / 100.0
}

/// 将抓拍帧保存为 PNG 文件
pub fn save_frame_png(frame: &CapturedFrame, path: &Path) -> Result<(f64, f64), CaptureError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let started = Instant::now();
    let img = RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
        .ok_or_else(|| CaptureError::InvalidDimensions(frame.width, frame.height))?;
    img.save(path)?;
    let ms = elapsed_ms(started);
    let size = std::fs::metadata(path)?.len() as usize;
    Ok((ms, bytes_to_kb(size)))
}

/// 执行原图 PNG + 360px JPEG(q=82) vs 无损 WebP 缩略图对比基准
pub fn benchmark_encoding(
    frame: &CapturedFrame,
    out_dir: &Path,
    prefix: &str,
) -> Result<EncodingBenchmark, CaptureError> {
    std::fs::create_dir_all(out_dir)?;
    let png_path = out_dir.join(format!("{prefix}.png"));
    let (full_png_ms, full_png_kb) = save_frame_png(frame, &png_path)?;

    let rgba_img = RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
        .ok_or_else(|| CaptureError::InvalidDimensions(frame.width, frame.height))?;
    let dyn_img = DynamicImage::ImageRgba8(rgba_img);

    let resize_started = Instant::now();
    let thumb = if frame.width > 360 {
        let target_h = ((frame.height as f64) * (360.0 / frame.width as f64)).round() as u32;
        dyn_img.resize_exact(360, target_h.max(1), FilterType::Triangle)
    } else {
        dyn_img
    };
    let resize_ms = elapsed_ms(resize_started);
    let thumb_width = thumb.width();
    let thumb_height = thumb.height();

    // 编码 JPEG (q=82)
    let rgb_thumb = thumb.to_rgb8();
    let mut jpeg_buf = Vec::new();
    let jpeg_started = Instant::now();
    let mut jpeg_enc = JpegEncoder::new_with_quality(&mut jpeg_buf, 82);
    jpeg_enc.encode(
        rgb_thumb.as_raw(),
        thumb_width,
        thumb_height,
        ColorType::Rgb8.into(),
    )?;
    let jpeg_q82_ms = elapsed_ms(jpeg_started);
    let jpeg_q82_kb = bytes_to_kb(jpeg_buf.len());
    std::fs::write(out_dir.join(format!("{prefix}_thumb.jpg")), &jpeg_buf)?;

    // 编码无损 WebP
    let rgba_thumb = thumb.to_rgba8();
    let mut webp_buf = Vec::new();
    let webp_started = Instant::now();
    let webp_enc = WebPEncoder::new_lossless(&mut webp_buf);
    webp_enc.encode(
        rgba_thumb.as_raw(),
        thumb_width,
        thumb_height,
        ColorType::Rgba8.into(),
    )?;
    let webp_lossless_ms = elapsed_ms(webp_started);
    let webp_lossless_kb = bytes_to_kb(webp_buf.len());
    std::fs::write(out_dir.join(format!("{prefix}_thumb.webp")), &webp_buf)?;

    Ok(EncodingBenchmark {
        full_png_ms,
        full_png_kb,
        thumb_width,
        thumb_height,
        resize_ms,
        jpeg_q82_ms,
        jpeg_q82_kb,
        webp_lossless_ms,
        webp_lossless_kb,
    })
}
