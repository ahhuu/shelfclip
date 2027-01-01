//! Windows.Graphics.Capture (WGC) + D3D11 单帧静默抓拍、纯黑检测与 HDR 探测模块

use crate::error::CaptureError;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows::core::{factory, IInspectable, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, IDXGIOutput6,
};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity;

/// 单帧抓拍结果（RGBA8 紧排布像素数据）
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub elapsed_ms: f64,
    pub border_disabled: bool,
    pub cursor_config_applied: bool,
    pub driver_mode: String,
}

/// 纯黑帧统计结果
#[derive(Debug, Clone, Serialize)]
pub struct FrameBlackStats {
    pub max_rgb: u8,
    pub mean_luma: f64,
    pub non_black_ratio: f64,
    pub is_pure_black: bool,
}

/// 显示器 HDR 状态探测结果
#[derive(Debug, Clone, Serialize)]
pub struct HdrDisplayInfo {
    pub probed: bool,
    pub color_space_raw: i32,
    pub is_hdr_pq: bool,
    pub max_luminance_nits: f32,
    pub device_name: String,
    pub note: String,
}

/// 初始化当前线程的 WinRT 多线程单元（若已按其他模式初始化则安全忽略）
pub fn ensure_winrt_initialized() {
    unsafe {
        if let Err(err) = RoInitialize(RO_INIT_MULTITHREADED) {
            if err.code() != RPC_E_CHANGED_MODE {
                let _ = err;
            }
        }
    }
}

/// 创建支持 BGRA 的 D3D11 设备（优先硬件，失败回退 WARP）
fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext, String), CaptureError> {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let mut device = None;
    let mut context = None;

    unsafe {
        let hw_res = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        );
        if hw_res.is_ok() {
            if let (Some(dev), Some(ctx)) = (device, context) {
                return Ok((dev, ctx, "hardware".to_string()));
            }
        }

        let mut warp_dev = None;
        let mut warp_ctx = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            None,
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut warp_dev),
            None,
            Some(&mut warp_ctx),
        )?;
        match (warp_dev, warp_ctx) {
            (Some(dev), Some(ctx)) => Ok((dev, ctx, "warp".to_string())),
            _ => Err(CaptureError::Other("D3D11CreateDevice 返回空设备".to_string())),
        }
    }
}

/// 按 RowPitch 逐行将 BGRA8 缓冲转换为紧排布 RGBA8 缓冲
pub fn bgra_to_rgba_with_pitch(
    src: &[u8],
    width: u32,
    height: u32,
    row_pitch: usize,
) -> Result<Vec<u8>, CaptureError> {
    if width == 0 || height == 0 {
        return Err(CaptureError::InvalidDimensions(width, height));
    }
    let row_bytes = (width as usize) * 4;
    if row_pitch < row_bytes {
        return Err(CaptureError::Other("RowPitch 小于图像行字节数".to_string()));
    }
    let required = row_pitch
        .saturating_mul((height as usize).saturating_sub(1))
        .saturating_add(row_bytes);
    if src.len() < required {
        return Err(CaptureError::Other("源纹理缓冲区大小不足".to_string()));
    }

    let mut rgba = vec![0u8; row_bytes * (height as usize)];
    for y in 0..(height as usize) {
        let src_row = &src[y * row_pitch..y * row_pitch + row_bytes];
        let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
        for x in (0..row_bytes).step_by(4) {
            dst_row[x] = src_row[x + 2]; // R
            dst_row[x + 1] = src_row[x + 1]; // G
            dst_row[x + 2] = src_row[x]; // B
            dst_row[x + 3] = 255; // A（不透明导出，防止部分窗口 alpha 为 0 出现透明黑洞）
        }
    }
    Ok(rgba)
}

/// 从 GPU 纹理通过 staging 纹理回读像素到 CPU 内存
fn read_texture_to_rgba(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
) -> Result<(u32, u32, Vec<u8>), CaptureError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        texture.GetDesc(&mut desc);
    }
    if desc.Width == 0 || desc.Height == 0 {
        return Err(CaptureError::InvalidDimensions(desc.Width, desc.Height));
    }

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };

    let mut staging_opt = None;
    unsafe {
        device.CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))?;
    }
    let staging =
        staging_opt.ok_or_else(|| CaptureError::Other("CreateTexture2D 返回空纹理".to_string()))?;

    unsafe {
        context.CopyResource(&staging, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let slice_len = (mapped.RowPitch as usize) * (desc.Height as usize);
        let src_slice = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), slice_len);
        let rgba_res = bgra_to_rgba_with_pitch(
            src_slice,
            desc.Width,
            desc.Height,
            mapped.RowPitch as usize,
        );
        context.Unmap(&staging, 0);
        let rgba = rgba_res?;
        Ok((desc.Width, desc.Height, rgba))
    }
}

/// 基于已构建的 GraphicsCaptureItem 执行单帧抓拍
fn capture_item_single_frame(
    item: GraphicsCaptureItem,
    include_cursor: bool,
    timeout_ms: u64,
) -> Result<CapturedFrame, CaptureError> {
    let started = Instant::now();
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(CaptureError::InvalidDimensions(
            size.Width.max(0) as u32,
            size.Height.max(0) as u32,
        ));
    }

    let (d3d_device, d3d_context, driver_mode) = create_d3d11_device()?;
    let dxgi_device: IDXGIDevice = d3d_device.cast()?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)? };
    let winrt_device: IDirect3DDevice = inspectable.cast()?;

    // 使用 CreateFreeThreaded 避免创建额外 DispatcherQueue 消息循环
    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )?;
    let session: GraphicsCaptureSession = frame_pool.CreateCaptureSession(&item)?;

    // Win11 支持关闭黄色捕获边框；Win10 旧版返回错误，安全记录不中断
    let border_disabled = session.SetIsBorderRequired(false).is_ok();
    let cursor_config_applied = session.SetIsCursorCaptureEnabled(include_cursor).is_ok();

    let (tx, rx) = mpsc::sync_channel::<Result<(u32, u32, Vec<u8>), String>>(1);
    let captured_once = Arc::new(AtomicBool::new(false));
    let handler_flag = Arc::clone(&captured_once);
    let device_for_cb = d3d_device.clone();
    let context_for_cb = d3d_context.clone();

    let token = frame_pool.FrameArrived(&TypedEventHandler::<
        Direct3D11CaptureFramePool,
        IInspectable,
    >::new(move |sender, _| {
        if let Some(pool) = sender {
            if let Ok(frame) = pool.TryGetNextFrame() {
                if !handler_flag.swap(true, Ordering::SeqCst) {
                    let read_res = frame
                        .Surface()
                        .and_then(|surface| surface.cast::<IDirect3DDxgiInterfaceAccess>())
                        .and_then(|access| unsafe { access.GetInterface::<ID3D11Texture2D>() })
                        .map_err(CaptureError::Windows)
                        .and_then(|texture| {
                            read_texture_to_rgba(&device_for_cb, &context_for_cb, &texture)
                        })
                        .map_err(|err| err.to_string());
                    let _ = tx.send(read_res);
                }
            }
        }
        Ok(())
    }))?;

    session.StartCapture()?;
    let frame_res = rx.recv_timeout(Duration::from_millis(timeout_ms));

    // 无论成功或超时，均立即释放事件、会话与帧池
    let _ = frame_pool.RemoveFrameArrived(token);
    let _ = session.Close();
    let _ = frame_pool.Close();

    let (width, height, rgba) = match frame_res {
        Ok(Ok(data)) => data,
        Ok(Err(msg)) => return Err(CaptureError::Other(msg)),
        Err(_) => return Err(CaptureError::FrameTimeout(timeout_ms)),
    };

    let elapsed_ms = (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
    Ok(CapturedFrame {
        width,
        height,
        rgba,
        elapsed_ms,
        border_disabled,
        cursor_config_applied,
        driver_mode,
    })
}

/// 跨进程查询窗口的 DisplayAffinity 保护标记（WDA_NONE = 0；WDA_MONITOR = 1；WDA_EXCLUDEFROMCAPTURE = 0x11）
pub fn query_window_display_affinity(hwnd: HWND) -> Option<u32> {
    let mut affinity = 0u32;
    unsafe {
        if GetWindowDisplayAffinity(hwnd, &mut affinity).is_ok() {
            Some(affinity)
        } else {
            None
        }
    }
}

/// 静默抓取指定窗口单帧
pub fn capture_window_single_frame(
    hwnd: HWND,
    include_cursor: bool,
) -> Result<CapturedFrame, CaptureError> {
    // 预检显示保护标记，避免受保护窗口在 WGC 下白等超时
    if let Some(affinity) = query_window_display_affinity(hwnd) {
        if affinity != 0 {
            return Err(CaptureError::ProtectedWindow(affinity));
        }
    }

    ensure_winrt_initialized();
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd)? };
    capture_item_single_frame(item, include_cursor, 1000)
}

/// 静默抓取指定显示器单帧
pub fn capture_monitor_single_frame(
    hmonitor: HMONITOR,
    include_cursor: bool,
) -> Result<CapturedFrame, CaptureError> {
    ensure_winrt_initialized();
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(hmonitor)? };
    capture_item_single_frame(item, include_cursor, 1000)
}

/// 分析抓拍帧是否为纯黑画面（用于拦截 DRM / WDA_EXCLUDEFROMCAPTURE / 反作弊黑图）
pub fn analyze_frame_blackness(rgba: &[u8], width: u32, height: u32) -> FrameBlackStats {
    let pixel_count = (width as usize) * (height as usize);
    if pixel_count == 0 || rgba.len() < pixel_count * 4 {
        return FrameBlackStats {
            max_rgb: 0,
            mean_luma: 0.0,
            non_black_ratio: 0.0,
            is_pure_black: true,
        };
    }

    let mut max_rgb = 0u8;
    let mut sum_luma = 0.0f64;
    let mut non_black = 0usize;

    for px in rgba.chunks_exact(4).take(pixel_count) {
        let (r, g, b) = (px[0], px[1], px[2]);
        let local_max = r.max(g).max(b);
        if local_max > max_rgb {
            max_rgb = local_max;
        }
        if local_max > 4 {
            non_black += 1;
        }
        sum_luma += 0.2126 * (r as f64) + 0.7152 * (g as f64) + 0.0722 * (b as f64);
    }

    let mean_luma = ((sum_luma / pixel_count as f64) * 100.0).round() / 100.0;
    let non_black_ratio = ((non_black as f64 / pixel_count as f64) * 10000.0).round() / 10000.0;
    let is_pure_black = max_rgb <= 4 || non_black_ratio < 0.005;

    FrameBlackStats {
        max_rgb,
        mean_luma,
        non_black_ratio,
        is_pure_black,
    }
}

/// 探测主显示器当前是否开启 HDR（DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020）
pub fn detect_display_hdr_status() -> HdrDisplayInfo {
    let factory_res: Result<IDXGIFactory1, _> = unsafe { CreateDXGIFactory1() };
    let Ok(dxgi_factory) = factory_res else {
        return HdrDisplayInfo {
            probed: false,
            color_space_raw: -1,
            is_hdr_pq: false,
            max_luminance_nits: 0.0,
            device_name: String::new(),
            note: "CreateDXGIFactory1 失败".to_string(),
        };
    };

    unsafe {
        if let Ok(adapter) = dxgi_factory.EnumAdapters1(0) {
            if let Ok(output) = adapter.EnumOutputs(0) {
                if let Ok(output6) = output.cast::<IDXGIOutput6>() {
                    if let Ok(desc) = output6.GetDesc1() {
                        let end = desc
                            .DeviceName
                            .iter()
                            .position(|&ch| ch == 0)
                            .unwrap_or(desc.DeviceName.len());
                        let device_name = String::from_utf16_lossy(&desc.DeviceName[..end]);
                        let is_hdr_pq =
                            desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                        return HdrDisplayInfo {
                            probed: true,
                            color_space_raw: desc.ColorSpace.0,
                            is_hdr_pq,
                            max_luminance_nits: desc.MaxLuminance,
                            device_name,
                            note: if is_hdr_pq {
                                "检测到主显示器处于 HDR (PQ/BT.2020) 模式".to_string()
                            } else {
                                "主显示器处于标准 SDR 模式".to_string()
                            },
                        };
                    }
                }
            }
        }
    }

    HdrDisplayInfo {
        probed: false,
        color_space_raw: -1,
        is_hdr_pq: false,
        max_luminance_nits: 0.0,
        device_name: String::new(),
        note: "无法获取 IDXGIOutput6::GetDesc1".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bgra_to_rgba_with_padding_pitch() {
        // 2x2 图像，每行实际 8 字节，RowPitch=12（末尾 4 字节填充）
        let src = vec![
            10, 20, 30, 0, 40, 50, 60, 128, 255, 255, 255, 255,
            70, 80, 90, 255, 1, 2, 3, 0, 255, 255, 255, 255,
        ];
        let rgba = match bgra_to_rgba_with_pitch(&src, 2, 2, 12) {
            Ok(data) => data,
            Err(err) => panic!("转换失败: {err}"),
        };
        assert_eq!(
            rgba,
            vec![
                30, 20, 10, 255, 60, 50, 40, 255,
                90, 80, 70, 255, 3, 2, 1, 255,
            ]
        );
    }

    #[test]
    fn test_black_frame_detection() {
        let pure_black = vec![0u8; 4 * 100];
        assert!(analyze_frame_blackness(&pure_black, 10, 10).is_pure_black);

        let dim_noise = [2u8, 1, 3, 255].repeat(100);
        assert!(analyze_frame_blackness(&dim_noise, 10, 10).is_pure_black);

        let mut normal_color = vec![0u8; 4 * 100];
        for px in normal_color.chunks_exact_mut(4) {
            px[0] = 64;
            px[1] = 128;
            px[2] = 240;
            px[3] = 255;
        }
        let stats = analyze_frame_blackness(&normal_color, 10, 10);
        assert!(!stats.is_pure_black);
        assert_eq!(stats.max_rgb, 240);
        assert!(stats.non_black_ratio > 0.99);
    }
}
