//! 剪贴板图片解码（PNG / 24&32-bit DIB）、像素上限校验与 PNG + 360px JPEG 缩略图落盘
//!
//! 遵循 Phase 0.3 实测结论：原图存 PNG，缩略图锁定 JPEG (q=82, 宽 ≤ 360px)。

use crate::db::models::compute_content_hash;
use crate::error::AppError;
use crate::paths::AppPaths;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, ImageReader, RgbaImage};
use std::io::Cursor;
use uuid::Uuid;

/// 默认允许采集的最大图像像素数（8000 万像素，对应规格书 §4.4）
pub const DEFAULT_MAX_IMAGE_PIXELS: u64 = 80_000_000;
/// 缩略图最大宽度（逻辑卡片足够清晰）
pub const THUMB_MAX_WIDTH: u32 = 360;
/// 缩略图 JPEG 压缩质量
pub const THUMB_JPEG_QUALITY: u8 = 82;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;

/// 已落盘的图片产物元数据
#[derive(Debug, Clone)]
pub struct PersistedImage {
    pub content_hash: String,
    pub file_path: String,
    pub thumb_path: String,
    pub byte_size: i64,
    pub width: u32,
    pub height: u32,
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

/// 校验图像尺寸与像素上限（在分配大缓冲区前拦截超大图像）
pub fn validate_image_dimensions(width: u32, height: u32, max_pixels: u64) -> Result<(), AppError> {
    if width == 0 || height == 0 {
        return Err(AppError::Clipboard("图像尺寸为空".to_string()));
    }
    let pixels = (width as u64).saturating_mul(height as u64);
    if pixels > max_pixels {
        return Err(AppError::Clipboard(format!(
            "图像分辨率 {width}x{height} 超出上限（{max_pixels} 像素）"
        )));
    }
    Ok(())
}

/// 解码 PNG 字节流为 RGBA8（先读头部尺寸校验像素上限再完整解码）
pub fn decode_png_bytes_checked(
    png_bytes: &[u8],
    max_pixels: u64,
) -> Result<(u32, u32, Vec<u8>), AppError> {
    let reader = ImageReader::new(Cursor::new(png_bytes)).with_guessed_format()?;
    let (width, height) = reader.into_dimensions()?;
    validate_image_dimensions(width, height, max_pixels)?;

    let decoded = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)?;
    let rgba = decoded.to_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw()))
}

/// 解码 CF_DIB / CF_DIBV5 字节流为 RGBA8（支持 24-bit BGR 与 32-bit BGRA/BGRX）
pub fn decode_dib_to_rgba(
    dib_bytes: &[u8],
    max_pixels: u64,
) -> Result<(u32, u32, Vec<u8>), AppError> {
    if dib_bytes.len() < 40 {
        return Err(AppError::Clipboard("DIB 头部长度不足 40 字节".to_string()));
    }
    let header_size = read_u32_le(dib_bytes, 0)
        .ok_or_else(|| AppError::Clipboard("无法读取 biSize".to_string()))?
        as usize;
    if header_size < 40 || header_size > dib_bytes.len() {
        return Err(AppError::Clipboard(format!("不支持的 DIB 头部大小: {header_size}")));
    }

    let raw_width = read_i32_le(dib_bytes, 4)
        .ok_or_else(|| AppError::Clipboard("无法读取 biWidth".to_string()))?;
    let raw_height = read_i32_le(dib_bytes, 8)
        .ok_or_else(|| AppError::Clipboard("无法读取 biHeight".to_string()))?;
    let bit_count = read_u16_le(dib_bytes, 14)
        .ok_or_else(|| AppError::Clipboard("无法读取 biBitCount".to_string()))?;
    let compression = read_u32_le(dib_bytes, 16)
        .ok_or_else(|| AppError::Clipboard("无法读取 biCompression".to_string()))?;
    let clr_used = read_u32_le(dib_bytes, 32).unwrap_or(0) as usize;

    if raw_width <= 0 || raw_height == 0 {
        return Err(AppError::Clipboard("DIB 宽高无效".to_string()));
    }
    let width = raw_width as u32;
    let top_down = raw_height < 0;
    let height = raw_height.unsigned_abs();
    validate_image_dimensions(width, height, max_pixels)?;

    if bit_count != 24 && bit_count != 32 {
        return Err(AppError::Clipboard(format!("暂不支持 {bit_count}-bit DIB 位深")));
    }
    if compression != BI_RGB && compression != BI_BITFIELDS {
        return Err(AppError::Clipboard(format!(
            "暂不支持的 DIB 压缩方式: {compression}"
        )));
    }

    // BI_BITFIELDS 且头部恰好 40 字节时，紧随其后有 12 字节 RGB 掩码
    let mask_bytes = if header_size == 40 && compression == BI_BITFIELDS {
        12
    } else {
        0
    };
    let palette_bytes = clr_used.saturating_mul(4);
    let pixel_offset = header_size
        .saturating_add(mask_bytes)
        .saturating_add(palette_bytes);

    let bytes_per_pixel = (bit_count / 8) as usize;
    let row_unpadded = (width as usize).saturating_mul(bytes_per_pixel);
    let row_stride = (row_unpadded + 3) & !3;
    let needed = pixel_offset.saturating_add(row_stride.saturating_mul(height as usize));
    if dib_bytes.len() < needed {
        return Err(AppError::Clipboard("DIB 像素数据不完整".to_string()));
    }

    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..(height as usize) {
        let src_row_idx = if top_down { y } else { (height as usize) - 1 - y };
        let src_start = pixel_offset + src_row_idx * row_stride;
        let src_row = &dib_bytes[src_start..src_start + row_unpadded];
        let dst_start = y * (width as usize) * 4;
        let dst_row = &mut rgba[dst_start..dst_start + (width as usize) * 4];

        if bytes_per_pixel == 3 {
            for x in 0..(width as usize) {
                dst_row[x * 4] = src_row[x * 3 + 2]; // R
                dst_row[x * 4 + 1] = src_row[x * 3 + 1]; // G
                dst_row[x * 4 + 2] = src_row[x * 3]; // B
                dst_row[x * 4 + 3] = 255;
            }
        } else {
            for x in 0..(width as usize) {
                dst_row[x * 4] = src_row[x * 4 + 2]; // R
                dst_row[x * 4 + 1] = src_row[x * 4 + 1]; // G
                dst_row[x * 4 + 2] = src_row[x * 4]; // B
                // 部分桌面软件写入 BGRX（alpha 恒为 0），为防止全透明黑图统一置不透明
                dst_row[x * 4 + 3] = 255;
            }
        }
    }

    Ok((width, height, rgba))
}

/// 将 RGBA8 图像持久化为 PNG 原图 + JPEG(q=82) 缩略图并计算稳定 BLAKE3 指纹
pub fn persist_rgba_image(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    paths: &AppPaths,
) -> Result<PersistedImage, AppError> {
    std::fs::create_dir_all(&paths.images_dir)?;
    std::fs::create_dir_all(&paths.thumbs_dir)?;

    // 基于宽高 + RGBA 像素计算指纹，确保相同图片无论来源格式是 PNG 还是 DIB 都能稳定去重
    let mut hasher_input = Vec::with_capacity(8 + rgba.len());
    hasher_input.extend_from_slice(&width.to_le_bytes());
    hasher_input.extend_from_slice(&height.to_le_bytes());
    hasher_input.extend_from_slice(&rgba);
    let content_hash = compute_content_hash(&hasher_input);
    drop(hasher_input);

    let file_stem = Uuid::now_v7().to_string();
    let image_path = paths.images_dir.join(format!("{file_stem}.png"));
    let thumb_path = paths.thumbs_dir.join(format!("{file_stem}.jpg"));

    let rgba_img = RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| AppError::Clipboard("RGBA 像素缓冲长度与尺寸不匹配".to_string()))?;
    rgba_img.save(&image_path)?;
    let byte_size = std::fs::metadata(&image_path)?.len() as i64;

    let dyn_img = DynamicImage::ImageRgba8(rgba_img);
    let thumb = if width > THUMB_MAX_WIDTH {
        let target_h = ((height as f64) * (THUMB_MAX_WIDTH as f64 / width as f64)).round() as u32;
        dyn_img.resize_exact(THUMB_MAX_WIDTH, target_h.max(1), FilterType::Triangle)
    } else {
        dyn_img
    };

    let rgb_thumb = thumb.to_rgb8();
    let mut jpeg_buf = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_buf, THUMB_JPEG_QUALITY);
    encoder.encode(
        rgb_thumb.as_raw(),
        rgb_thumb.width(),
        rgb_thumb.height(),
        ColorType::Rgb8.into(),
    )?;
    std::fs::write(&thumb_path, &jpeg_buf)?;

    Ok(PersistedImage {
        content_hash,
        file_path: image_path.to_string_lossy().to_string(),
        thumb_path: thumb_path.to_string_lossy().to_string(),
        byte_size,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_dib_header(width: i32, height: i32, bit_count: u16, compression: u32) -> Vec<u8> {
        let mut h = vec![0u8; 40];
        h[0..4].copy_from_slice(&40u32.to_le_bytes());
        h[4..8].copy_from_slice(&width.to_le_bytes());
        h[8..12].copy_from_slice(&height.to_le_bytes());
        h[12..14].copy_from_slice(&1u16.to_le_bytes());
        h[14..16].copy_from_slice(&bit_count.to_le_bytes());
        h[16..20].copy_from_slice(&compression.to_le_bytes());
        h
    }

    #[test]
    fn test_decode_24bit_bottom_up_dib() {
        // 2x2 图像，24-bit 每行 6 字节，补齐到 8 字节 stride
        let mut dib = make_dib_header(2, 2, 24, BI_RGB);
        // 底行（对应 y=1）：蓝(0,0,255) 绿(0,255,0) + 2 字节填充
        dib.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0]);
        // 顶行（对应 y=0）：红(255,0,0) 白(255,255,255) + 2 字节填充
        dib.extend_from_slice(&[0, 0, 255, 255, 255, 255, 0, 0]);

        let (w, h, rgba) = decode_dib_to_rgba(&dib, DEFAULT_MAX_IMAGE_PIXELS).expect("解码成功");
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            rgba,
            vec![
                255, 0, 0, 255, 255, 255, 255, 255,
                0, 0, 255, 255, 0, 255, 0, 255,
            ]
        );
    }

    #[test]
    fn test_decode_32bit_top_down_bitfields_dib() {
        let mut dib = make_dib_header(2, -1, 32, BI_BITFIELDS);
        // 12 字节掩码占位
        dib.extend_from_slice(&[0u8; 12]);
        // 两个像素（BGRX）
        dib.extend_from_slice(&[10, 20, 30, 0, 40, 50, 60, 0]);

        let (w, h, rgba) = decode_dib_to_rgba(&dib, DEFAULT_MAX_IMAGE_PIXELS).expect("解码成功");
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn test_reject_oversized_dib_before_allocation() {
        let dib = make_dib_header(10_000, 10_000, 32, BI_RGB);
        let err = decode_dib_to_rgba(&dib, DEFAULT_MAX_IMAGE_PIXELS).expect_err("应拒绝超大图");
        assert!(err.to_string().contains("超出上限"));
    }

    #[test]
    fn test_persist_rgba_creates_png_and_jpeg_thumb() {
        let unique = format!(
            "shelfclip_img_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let temp_root = std::env::temp_dir().join(unique);
        let paths = AppPaths::from_root(&temp_root);
        let rgba = vec![80u8, 160, 240, 255].repeat(400 * 200);

        let persisted = persist_rgba_image(400, 200, rgba, &paths).expect("落盘成功");
        assert!(std::path::Path::new(&persisted.file_path).is_file());
        assert!(std::path::Path::new(&persisted.thumb_path).is_file());
        assert!(persisted.byte_size > 0);
        assert!(persisted.thumb_path.ends_with(".jpg"));

        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
