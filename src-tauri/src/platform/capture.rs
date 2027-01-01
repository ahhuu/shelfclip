//! Windows.Graphics.Capture (WGC) + D3D11 静默窗口/全屏抓拍模块
//!
//! 集成 Phase 0.3 实测结论：
//! - 预检 `GetWindowDisplayAffinity`（0ms 拦截受保护窗口，避免 WGC 超时）
//! - Win11 尝试关闭黄色捕获边框（`SetIsBorderRequired(false)`）
//! - Win10 可选回退 `PrintWindow(PW_RENDERFULLCONTENT)`
//! - 纯黑帧自动拦截不入架，原图存 PNG，缩略图存 JPEG q=82（宽 ≤ 360px）

use crate::clipboard::image_store::{
    persist_rgba_image, validate_image_dimensions, DEFAULT_MAX_IMAGE_PIXELS,
};
use crate::db::models::{
    now_epoch_ms, ContentType, NewClipItemInput, NewClipPayloadInput, PayloadFormat, StorageMode,
};
use crate::db::repository::remove_cache_files;
use crate::error::AppError;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use windows::core::{factory, IInspectable, Interface, PWSTR};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, IDXGIOutput6,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    MonitorFromPoint, MonitorFromWindow, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowDisplayAffinity, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindow,
};

/// 单帧抓拍结果（RGBA8 紧排布像素缓冲）
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub elapsed_ms: f64,
    pub border_disabled: bool,
    pub cursor_config_applied: bool,
    pub driver_mode: String,
    pub hdr_display: bool,
}

/// 纯黑帧统计结果
#[derive(Debug, Clone, Serialize)]
pub struct FrameBlackStats {
    pub max_rgb: u8,
    pub mean_luma: f64,
    pub non_black_ratio: f64,
    pub is_pure_black: bool,
}

/// 显示器 HDR 状态探测信息
#[derive(Debug, Clone, Serialize)]
pub struct HdrDisplayInfo {
    pub probed: bool,
    pub is_hdr_pq: bool,
    pub max_luminance_nits: f32,
    pub device_name: String,
}

/// 返回前端与广播事件 `"capture-completed"` 的抓拍结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureOutcome {
    pub ok: bool,
    pub item_id: Option<String>,
    pub width: u32,
    pub height: u32,
    pub mode: String,
    pub deduplicated: bool,
    pub focus_unchanged: bool,
    pub hdr_display: bool,
    pub message: String,
}

/// 初始化当前线程的 WinRT 多线程单元（已初始化为其他模式时安全忽略）
pub fn ensure_winrt_initialized() {
    unsafe {
        if let Err(err) = RoInitialize(RO_INIT_MULTITHREADED) {
            if err.code() != RPC_E_CHANGED_MODE {
                tracing::debug!(error = %err, "RoInitialize 非预期状态");
            }
        }
    }
}

/// 创建支持 BGRA 的 D3D11 设备（优先硬件，失败回退 WARP）
fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext, String), AppError> {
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
        )
        .map_err(|err| AppError::Clipboard(format!("创建 D3D11 设备失败: {err}")))?;

        match (warp_dev, warp_ctx) {
            (Some(dev), Some(ctx)) => Ok((dev, ctx, "warp".to_string())),
            _ => Err(AppError::Clipboard("D3D11CreateDevice 返回空设备".to_string())),
        }
    }
}

/// 按 RowPitch 逐行将 BGRA8 缓冲转为紧排布 RGBA8 缓冲（统一不透明 Alpha）
pub fn bgra_to_rgba_with_pitch(
    src: &[u8],
    width: u32,
    height: u32,
    row_pitch: usize,
) -> Result<Vec<u8>, AppError> {
    if width == 0 || height == 0 {
        return Err(AppError::Clipboard(format!(
            "抓拍画面尺寸无效: {width}x{height}"
        )));
    }
    let row_bytes = (width as usize).saturating_mul(4);
    if row_pitch < row_bytes {
        return Err(AppError::Clipboard("RowPitch 小于图像行字节数".to_string()));
    }
    let required = row_pitch
        .saturating_mul((height as usize).saturating_sub(1))
        .saturating_add(row_bytes);
    if src.len() < required {
        return Err(AppError::Clipboard("源纹理缓冲长度不足".to_string()));
    }

    let mut rgba = vec![0u8; row_bytes.saturating_mul(height as usize)];
    for y in 0..(height as usize) {
        let src_row = &src[y * row_pitch..y * row_pitch + row_bytes];
        let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
        for x in (0..row_bytes).step_by(4) {
            dst_row[x] = src_row[x + 2]; // R
            dst_row[x + 1] = src_row[x + 1]; // G
            dst_row[x + 2] = src_row[x]; // B
            dst_row[x + 3] = 255;
        }
    }
    Ok(rgba)
}

/// 通过 staging 纹理将 GPU 纹理像素回读至 CPU
fn read_texture_to_rgba(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
) -> Result<(u32, u32, Vec<u8>), AppError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        texture.GetDesc(&mut desc);
    }
    if desc.Width == 0 || desc.Height == 0 {
        return Err(AppError::Clipboard("纹理尺寸为空".to_string()));
    }

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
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
        device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))
            .map_err(|err| AppError::Clipboard(format!("CreateTexture2D 失败: {err}")))?;
    }
    let staging =
        staging_opt.ok_or_else(|| AppError::Clipboard("CreateTexture2D 返回空纹理".to_string()))?;

    unsafe {
        context.CopyResource(&staging, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|err| AppError::Clipboard(format!("Map staging 纹理失败: {err}")))?;
        let slice_len = (mapped.RowPitch as usize).saturating_mul(desc.Height as usize);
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

/// 基于 GraphicsCaptureItem 执行单帧抓拍（默认 B8G8R8A8，HDR 屏由 DWM 自动做 SDR 色调映射）
fn capture_item_single_frame(
    item: GraphicsCaptureItem,
    include_cursor: bool,
    timeout_ms: u64,
    hdr_display: bool,
) -> Result<CapturedFrame, AppError> {
    let started = Instant::now();
    let size = item
        .Size()
        .map_err(|err| AppError::Clipboard(format!("读取抓拍目标尺寸失败: {err}")))?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(AppError::Clipboard("抓拍目标尺寸无效".to_string()));
    }

    let (d3d_device, d3d_context, driver_mode) = create_d3d11_device()?;
    let dxgi_device: IDXGIDevice = d3d_device
        .cast()
        .map_err(|err| AppError::Clipboard(format!("转换 IDXGIDevice 失败: {err}")))?;
    let inspectable = unsafe {
        CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
            .map_err(|err| AppError::Clipboard(format!("创建 WinRT D3D 设备失败: {err}")))?
    };
    let winrt_device: IDirect3DDevice = inspectable
        .cast()
        .map_err(|err| AppError::Clipboard(format!("转换 IDirect3DDevice 失败: {err}")))?;

    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )
    .map_err(|err| AppError::Clipboard(format!("创建 WGC 帧池失败: {err}")))?;

    let session: GraphicsCaptureSession = frame_pool
        .CreateCaptureSession(&item)
        .map_err(|err| AppError::Clipboard(format!("创建 WGC 会话失败: {err}")))?;

    // Win11 支持关闭黄色捕获边框；Win10 旧版返回错误，安全忽略
    let border_disabled = session.SetIsBorderRequired(false).is_ok();
    let cursor_config_applied = session.SetIsCursorCaptureEnabled(include_cursor).is_ok();

    let (tx, rx) = mpsc::sync_channel::<Result<(u32, u32, Vec<u8>), String>>(1);
    let captured_once = Arc::new(AtomicBool::new(false));
    let handler_flag = Arc::clone(&captured_once);
    let device_for_cb = d3d_device.clone();
    let context_for_cb = d3d_context.clone();

    let token = frame_pool
        .FrameArrived(&TypedEventHandler::<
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
                            .map_err(|err| AppError::Clipboard(format!("获取帧纹理失败: {err}")))
                            .and_then(|texture| {
                                read_texture_to_rgba(&device_for_cb, &context_for_cb, &texture)
                            })
                            .map_err(|err| err.to_string());
                        let _ = tx.send(read_res);
                    }
                }
            }
            Ok(())
        }))
        .map_err(|err| AppError::Clipboard(format!("注册 FrameArrived 回调失败: {err}")))?;

    session
        .StartCapture()
        .map_err(|err| AppError::Clipboard(format!("启动 WGC 抓拍失败: {err}")))?;
    let frame_res = rx.recv_timeout(Duration::from_millis(timeout_ms));

    // 无论成功或超时均立即释放回调、会话与帧池
    let _ = frame_pool.RemoveFrameArrived(token);
    let _ = session.Close();
    let _ = frame_pool.Close();

    let (width, height, rgba) = match frame_res {
        Ok(Ok(data)) => data,
        Ok(Err(msg)) => return Err(AppError::Clipboard(msg)),
        Err(_) => {
            return Err(AppError::Clipboard(format!(
                "抓拍超时（{timeout_ms}ms），目标窗口可能禁止截图"
            )));
        }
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
        hdr_display,
    })
}

/// 跨进程查询窗口 DisplayAffinity 保护标记（非 0 表示禁止截图/DRM 保护）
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

/// Win10 可选无黄框回退：PrintWindow(PW_RENDERFULLCONTENT)
fn capture_window_print_window(hwnd: HWND, hdr_display: bool) -> Result<CapturedFrame, AppError> {
    let started = Instant::now();
    let mut rect = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut rect)
            .map_err(|err| AppError::Clipboard(format!("GetWindowRect 失败: {err}")))?;
    }
    let width = (rect.right - rect.left).max(0) as u32;
    let height = (rect.bottom - rect.top).max(0) as u32;
    if width == 0 || height == 0 {
        return Err(AppError::Clipboard("目标窗口尺寸为空".to_string()));
    }

    unsafe {
        let screen_dc = GetDC(HWND::default());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bitmap = CreateCompatibleBitmap(screen_dc, width as i32, height as i32);
        let old_obj = SelectObject(mem_dc, bitmap);

        // PW_RENDERFULLCONTENT = 2，支持硬件加速/DWM 合成内容
        let ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(2)).as_bool();

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // 自顶向下
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let row_pitch = (width as usize).saturating_mul(4);
        let mut bgra = vec![0u8; row_pitch.saturating_mul(height as usize)];
        let copied_lines = if ok {
            GetDIBits(
                mem_dc,
                bitmap,
                0,
                height,
                Some(bgra.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };

        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(HWND::default(), screen_dc);

        if !ok || copied_lines == 0 {
            return Err(AppError::Clipboard("PrintWindow 抓拍失败".to_string()));
        }

        let rgba = bgra_to_rgba_with_pitch(&bgra, width, height, row_pitch)?;
        let elapsed_ms = (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
        Ok(CapturedFrame {
            width,
            height,
            rgba,
            elapsed_ms,
            border_disabled: true,
            cursor_config_applied: false,
            driver_mode: "print_window".to_string(),
            hdr_display,
        })
    }
}

/// 静默抓取指定窗口单帧（自动预检最小化与系统显示保护标记）
pub fn capture_window_single_frame(
    hwnd: HWND,
    include_cursor: bool,
    prefer_print_window: bool,
) -> Result<CapturedFrame, AppError> {
    if hwnd.0.is_null() || !unsafe { IsWindow(hwnd).as_bool() } {
        return Err(AppError::Clipboard("目标窗口无效或已关闭".to_string()));
    }
    if unsafe { IsIconic(hwnd).as_bool() } {
        return Err(AppError::Clipboard("目标窗口已最小化，无法抓拍".to_string()));
    }
    if let Some(affinity) = query_window_display_affinity(hwnd) {
        if affinity != 0 {
            return Err(AppError::Clipboard("该窗口禁止截图".to_string()));
        }
    }

    let hdr_display = detect_display_hdr_status().is_hdr_pq;
    if prefer_print_window {
        if let Ok(frame) = capture_window_print_window(hwnd, hdr_display) {
            if !analyze_frame_blackness(&frame.rgba, frame.width, frame.height).is_pure_black {
                return Ok(frame);
            }
        }
    }

    ensure_winrt_initialized();
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|err| AppError::Clipboard(format!("获取 GraphicsCaptureItem 工厂失败: {err}")))?;
    let item: GraphicsCaptureItem = unsafe {
        interop
            .CreateForWindow(hwnd)
            .map_err(|err| AppError::Clipboard(format!("创建窗口抓拍对象失败: {err}")))?
    };
    capture_item_single_frame(item, include_cursor, 1000, hdr_display)
}

/// 静默抓取指定显示器单帧
pub fn capture_monitor_single_frame(
    hmonitor: HMONITOR,
    include_cursor: bool,
) -> Result<CapturedFrame, AppError> {
    let hdr_display = detect_display_hdr_status().is_hdr_pq;
    ensure_winrt_initialized();
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|err| AppError::Clipboard(format!("获取 GraphicsCaptureItem 工厂失败: {err}")))?;
    let item: GraphicsCaptureItem = unsafe {
        interop
            .CreateForMonitor(hmonitor)
            .map_err(|err| AppError::Clipboard(format!("创建显示器抓拍对象失败: {err}")))?
    };
    capture_item_single_frame(item, include_cursor, 1000, hdr_display)
}

/// 分析抓拍帧是否为纯黑画面（用于拦截受保护窗口/DRM/反作弊黑图）
pub fn analyze_frame_blackness(rgba: &[u8], width: u32, height: u32) -> FrameBlackStats {
    let pixel_count = (width as usize).saturating_mul(height as usize);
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

/// 探测主显示器当前是否处于 HDR PQ (BT.2020) 模式
pub fn detect_display_hdr_status() -> HdrDisplayInfo {
    let Ok(dxgi_factory): Result<IDXGIFactory1, _> = (unsafe { CreateDXGIFactory1() }) else {
        return HdrDisplayInfo {
            probed: false,
            is_hdr_pq: false,
            max_luminance_nits: 0.0,
            device_name: String::new(),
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
                        return HdrDisplayInfo {
                            probed: true,
                            is_hdr_pq: desc.ColorSpace
                                == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                            max_luminance_nits: desc.MaxLuminance,
                            device_name,
                        };
                    }
                }
            }
        }
    }

    HdrDisplayInfo {
        probed: false,
        is_hdr_pq: false,
        max_luminance_nits: 0.0,
        device_name: String::new(),
    }
}

/// HDR 线性浮点 RGB 转 SDR sRGB8（Reinhard 色调映射 + Gamma 传输，用于避免发灰或过曝）
#[allow(dead_code)]
pub fn tonemap_linear_rgb_to_srgb8(linear_r: f32, linear_g: f32, linear_b: f32) -> [u8; 3] {
    let map_channel = |raw: f32| -> u8 {
        let clamped = raw.max(0.0);
        let mapped = clamped / (1.0 + clamped);
        let srgb = if mapped <= 0.003_130_8 {
            mapped * 12.92
        } else {
            1.055 * mapped.powf(1.0 / 2.4) - 0.055
        };
        (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    [
        map_channel(linear_r),
        map_channel(linear_g),
        map_channel(linear_b),
    ]
}

/// 读取指定窗口对应的进程文件名
fn query_hwnd_process_name(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return None;
        };
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let name = if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            Path::new(&full)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        } else {
            None
        };
        let _ = CloseHandle(handle);
        name
    }
}

/// 持久化抓拍帧并入库（含去重清理、淘汰内存清零与托盘/事件通知）
pub fn persist_and_enqueue_captured_frame(
    app: &AppHandle,
    state: &AppState,
    frame: CapturedFrame,
    source_app: Option<String>,
    mode_label: &str,
    focus_unchanged: bool,
) -> Result<CaptureOutcome, AppError> {
    let black_stats = analyze_frame_blackness(&frame.rgba, frame.width, frame.height);
    if black_stats.is_pure_black {
        crate::platform::hud_toast::show_capture_hud(
            "✕ 抓拍失败",
            "该窗口禁止截图（检测到纯黑画面）",
            crate::platform::hud_toast::HudTone::Error,
        );
        crate::tray::flash_tray_notice(app, "ShelfClip：该窗口禁止截图", Duration::from_secs(2));
        let outcome = CaptureOutcome {
            ok: false,
            item_id: None,
            width: frame.width,
            height: frame.height,
            mode: mode_label.to_string(),
            deduplicated: false,
            focus_unchanged,
            hdr_display: frame.hdr_display,
            message: "该窗口禁止截图（检测到纯黑画面）".to_string(),
        };
        let _ = app.emit("capture-completed", outcome.clone());
        return Ok(outcome);
    }

    let max_pixels = state
        .db
        .get_usize_setting("max_image_pixels", DEFAULT_MAX_IMAGE_PIXELS as usize)
        as u64;
    validate_image_dimensions(frame.width, frame.height, max_pixels)?;

    let persisted = persist_rgba_image(frame.width, frame.height, frame.rgba, &state.paths)?;
    let prefix = if mode_label == "monitor" {
        "全屏抓拍"
    } else if mode_label == "region" {
        "区域截图"
    } else {
        "窗口抓拍"
    };

    let input = NewClipItemInput {
        content_type: ContentType::Image,
        feature_tags: vec!["capture".to_string(), mode_label.to_string()],
        preview_text: Some(format!("{prefix} {}×{}", persisted.width, persisted.height)),
        content_hash: persisted.content_hash,
        source_app: source_app.or_else(|| Some("ShelfClip".to_string())),
        source_title: None,
        has_sensitive: false,
        sensitive_tags: Vec::new(),
        storage_mode: StorageMode::Plain,
        created_at: now_epoch_ms(),
        payloads: vec![NewClipPayloadInput {
            format: PayloadFormat::Image,
            data_text: None,
            file_path: Some(persisted.file_path.clone()),
            thumb_path: Some(persisted.thumb_path.clone()),
            byte_size: Some(persisted.byte_size),
            width: Some(persisted.width as i64),
            height: Some(persisted.height as i64),
        }],
    };

    let insert_res = state.db.insert_or_bump_clip(input)?;
    if insert_res.deduplicated {
        remove_cache_files(&[persisted.file_path, persisted.thumb_path]);
    }
    if !insert_res.evicted_ids.is_empty() {
        state.memory_secrets.remove_ids(&insert_res.evicted_ids);
    }

    let notice = format!("ShelfClip：已{prefix} {}×{}", persisted.width, persisted.height);
    crate::platform::hud_toast::show_capture_hud(
        format!("✓ {prefix}成功"),
        format!("{}×{} · 已静默存入暂存架", persisted.width, persisted.height),
        crate::platform::hud_toast::HudTone::Success,
    );
    crate::tray::flash_tray_notice(app, &notice, Duration::from_millis(1600));
    crate::tray::sync_tray_queue_state(app, state.queue_mode_enabled.load(Ordering::SeqCst));

    tracing::info!(
        item_id = %insert_res.item_id,
        mode = mode_label,
        width = persisted.width,
        height = persisted.height,
        elapsed_ms = frame.elapsed_ms,
        border_disabled = frame.border_disabled,
        focus_unchanged,
        hdr_display = frame.hdr_display,
        driver = %frame.driver_mode,
        "静默抓拍已入架"
    );

    let outcome = CaptureOutcome {
        ok: true,
        item_id: Some(insert_res.item_id),
        width: persisted.width,
        height: persisted.height,
        mode: mode_label.to_string(),
        deduplicated: insert_res.deduplicated,
        focus_unchanged,
        hdr_display: frame.hdr_display,
        message: format!("已{prefix} {}×{}", persisted.width, persisted.height),
    };
    let _ = app.emit("clipboard-updated", ());
    let _ = app.emit("capture-completed", outcome.clone());
    Ok(outcome)
}

/// 执行窗口静默抓拍（支持自定义模式标签与降级提示文案，不改变前台焦点）
pub fn execute_window_capture_with_notice(
    app: &AppHandle,
    state: &AppState,
    custom_notice: Option<&str>,
    mode_override: Option<&str>,
) -> Result<CaptureOutcome, AppError> {
    let fg_before = unsafe { GetForegroundWindow() };
    let mut fg_pid = 0u32;
    if !fg_before.0.is_null() {
        unsafe {
            let _ = GetWindowThreadProcessId(fg_before, Some(&mut fg_pid));
        }
    }

    // 若触发时前台是 ShelfClip 自身，回退到呼出前记录的外部目标窗口
    let (target_hwnd, source_app) = if !fg_before.0.is_null() && fg_pid != std::process::id() {
        (fg_before, query_hwnd_process_name(fg_before))
    } else if let Some(saved) = state.last_target_window.lock().ok().and_then(|g| g.clone()) {
        (
            HWND(saved.hwnd as *mut core::ffi::c_void),
            Some(saved.process_name),
        )
    } else {
        return Err(AppError::Clipboard("未检测到可抓拍的外部窗口".to_string()));
    };

    let include_cursor = state.db.get_bool_setting("capture_include_cursor", false);
    let fallback_mode = state.db.get_string_setting("capture_win10_fallback", "wgc");
    let prefer_print_window = !state.os_compat.is_windows_11 && fallback_mode == "print_window";

    let frame = capture_window_single_frame(target_hwnd, include_cursor, prefer_print_window)?;
    let fg_after = unsafe { GetForegroundWindow() };
    let focus_unchanged = fg_before == fg_after;

    let mut outcome = persist_and_enqueue_captured_frame(
        app,
        state,
        frame,
        source_app,
        mode_override.unwrap_or("window"),
        focus_unchanged,
    )?;
    if let Some(notice) = custom_notice {
        if outcome.ok {
            outcome.message = format!("{notice}（{}×{}）", outcome.width, outcome.height);
            crate::platform::hud_toast::show_capture_hud(
                "✓ 窗口抓拍成功",
                outcome.message.clone(),
                crate::platform::hud_toast::HudTone::Success,
            );
            crate::tray::flash_tray_notice(
                app,
                &format!("ShelfClip：{}", outcome.message),
                Duration::from_millis(2500),
            );
        }
    }
    Ok(outcome)
}

/// 执行窗口静默抓拍（不改变前台焦点、不弹窗）
pub fn execute_window_capture(app: &AppHandle, state: &AppState) -> Result<CaptureOutcome, AppError> {
    execute_window_capture_with_notice(app, state, None, None)
}

/// 执行当前前台窗口所在显示器的全屏静默抓拍
pub fn execute_monitor_capture(
    app: &AppHandle,
    state: &AppState,
) -> Result<CaptureOutcome, AppError> {
    let fg_before = unsafe { GetForegroundWindow() };
    let hmonitor = if !fg_before.0.is_null() {
        unsafe { MonitorFromWindow(fg_before, MONITOR_DEFAULTTONEAREST) }
    } else {
        unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
    };
    let include_cursor = state.db.get_bool_setting("capture_include_cursor", false);

    let frame = capture_monitor_single_frame(hmonitor, include_cursor)?;
    let fg_after = unsafe { GetForegroundWindow() };
    let focus_unchanged = fg_before == fg_after;

    persist_and_enqueue_captured_frame(
        app,
        state,
        frame,
        Some("ShelfClip".to_string()),
        "monitor",
        focus_unchanged,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bgra_to_rgba_with_padding_pitch() {
        let src = vec![
            10, 20, 30, 0, 40, 50, 60, 128, 255, 255, 255, 255,
            70, 80, 90, 255, 1, 2, 3, 0, 255, 255, 255, 255,
        ];
        let rgba = bgra_to_rgba_with_pitch(&src, 2, 2, 12).expect("转换");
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

        let mut normal = vec![0u8; 4 * 100];
        for px in normal.chunks_exact_mut(4) {
            px[0] = 64;
            px[1] = 128;
            px[2] = 240;
            px[3] = 255;
        }
        let stats = analyze_frame_blackness(&normal, 10, 10);
        assert!(!stats.is_pure_black);
        assert_eq!(stats.max_rgb, 240);
    }

    #[test]
    fn test_hdr_reinhard_tonemap_bounds() {
        assert_eq!(tonemap_linear_rgb_to_srgb8(-1.0, 0.0, 0.0), [0, 0, 0]);
        let bright = tonemap_linear_rgb_to_srgb8(10.0, 1.0, 0.0);
        assert!(bright[0] > bright[1] && bright[1] > bright[2]);
        assert!(bright[0] >= 240);
    }
}
