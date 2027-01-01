//! Windows 10/11 版本探测与背景材质降级策略（基于 Phase 0 实测结论）
//!
//! 注意：Windows 11 注册表 ProductName 仍可能返回 "Windows 10 Home China"，
//! 因此必须以 CurrentBuild >= 22000 判定是否为 Windows 11。

use serde::Serialize;
use tauri::window::{Color, Effect, EffectState, EffectsBuilder};
use tauri::WebviewWindow;
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_DWORD, REG_SZ,
};

/// 液态玻璃外观可调参数
#[derive(Debug, Clone, Serialize)]
pub struct GlassVisualConfig {
    /// 窗口材质："acrylic" | "mica" | "tabbed" | "solid"
    pub material: String,
    /// 面板不透明度百分比（15..=95）
    pub opacity: usize,
    /// CSS 高斯模糊强度（0..=40 px）
    pub blur_px: usize,
    /// CSS 色彩饱和度百分比（100..=220）
    pub saturation: usize,
    /// 是否开启边缘镜面高光
    pub specular: bool,
    /// 当前是否按浅色底色渲染
    pub light_theme: bool,
}

impl Default for GlassVisualConfig {
    fn default() -> Self {
        Self {
            material: "acrylic".to_string(),
            opacity: 68,
            blur_px: 24,
            saturation: 160,
            specular: true,
            light_theme: false,
        }
    }
}

/// 读取系统当前是否使用浅色应用主题
pub fn system_uses_light_theme() -> bool {
    read_registry_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .map(|flag| flag != 0)
    .unwrap_or(false)
}

/// 根据设置中的 theme 值计算当前有效浅/深色状态
pub fn is_effective_light_theme(theme_setting: &str) -> bool {
    match theme_setting.trim().to_ascii_lowercase().as_str() {
        "light" => true,
        "dark" => false,
        _ => system_uses_light_theme(),
    }
}

/// DWM 客户区扩展边距结构（C ABI，等价 Win32 MARGINS）
#[repr(C)]
struct DwmMargins {
    cx_left_width: i32,
    cx_right_width: i32,
    cy_top_height: i32,
    cy_bottom_height: i32,
}

/// 动态配置 Win11 原生 DWM 圆角、深浅色沉浸模式与主题边框色（消除深色模式外圈白边）
fn apply_win11_dwm_frame_attrs(window: &WebviewWindow, compat: &OsCompatInfo, light_theme: bool) {
    if !compat.is_windows_11 {
        return;
    }
    let Ok(raw_hwnd) = window.hwnd() else {
        return;
    };
    type DwmSetWindowAttributeFn =
        unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWCP_ROUND: u32 = 2;
    // COLORREF 为 0x00BBGGRR
    const BORDER_DARK: u32 = 0x0046_3A34; // RGB(52, 58, 70)
    const BORDER_LIGHT: u32 = 0x00E0_D8D0; // RGB(208, 216, 224)

    unsafe {
        let Ok(dwm) = LoadLibraryW(w!("dwmapi.dll")) else {
            return;
        };
        let Some(proc_addr) = GetProcAddress(dwm, s!("DwmSetWindowAttribute")) else {
            return;
        };
        let set_attr: DwmSetWindowAttributeFn = std::mem::transmute(proc_addr);
        let hwnd = HWND(raw_hwnd.0);

        let dark_mode: u32 = if light_theme { 0 } else { 1 };
        let _ = set_attr(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_mode as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let preference = DWMWCP_ROUND;
        let _ = set_attr(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&preference as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let border_color = if light_theme { BORDER_LIGHT } else { BORDER_DARK };
        let _ = set_attr(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border_color as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// 在 Win11 22H2+ (Build >= 22621) 使用原生 DWMWA_SYSTEMBACKDROP_TYPE，避免旧版 Acrylic 四角露白
fn try_apply_win11_system_backdrop(window: &WebviewWindow, backdrop_type: u32) -> bool {
    let Ok(raw_hwnd) = window.hwnd() else {
        return false;
    };
    type DwmSetWindowAttributeFn =
        unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32;
    type DwmExtendFrameFn = unsafe extern "system" fn(HWND, *const DwmMargins) -> i32;
    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;

    unsafe {
        let Ok(dwm) = LoadLibraryW(w!("dwmapi.dll")) else {
            return false;
        };
        let (Some(attr_addr), Some(extend_addr)) = (
            GetProcAddress(dwm, s!("DwmSetWindowAttribute")),
            GetProcAddress(dwm, s!("DwmExtendFrameIntoClientArea")),
        ) else {
            return false;
        };
        let set_attr: DwmSetWindowAttributeFn = std::mem::transmute(attr_addr);
        let extend_frame: DwmExtendFrameFn = std::mem::transmute(extend_addr);
        let hwnd = HWND(raw_hwnd.0);

        let margins = DwmMargins {
            cx_left_width: -1,
            cx_right_width: -1,
            cy_top_height: -1,
            cy_bottom_height: -1,
        };
        let _ = extend_frame(hwnd, &margins);
        let hr = set_attr(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&backdrop_type as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        hr == 0
    }
}

/// 窗口背景材质模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackdropMode {
    Acrylic,
    SolidFallback,
}

/// 系统兼容性信息
#[derive(Debug, Clone, Serialize)]
pub struct OsCompatInfo {
    pub display_version: String,
    pub build_number: u32,
    pub is_windows_11: bool,
    pub transparency_enabled: bool,
    pub backdrop_mode: BackdropMode,
}

/// 根据版本号判定是否为 Windows 11（Build >= 22000）
pub fn is_windows_11_build(build_number: u32) -> bool {
    build_number >= 22000
}

/// 根据系统透明开关判定推荐材质模式
pub fn resolve_backdrop_mode(is_windows_11: bool, transparency_enabled: bool) -> BackdropMode {
    if is_windows_11 && transparency_enabled {
        BackdropMode::Acrylic
    } else {
        BackdropMode::SolidFallback
    }
}

fn read_registry_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    let subkey_wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value_wide: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_wide.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut value_type = REG_DWORD;
        let mut data = 0u32;
        let mut data_size = std::mem::size_of::<u32>() as u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut data_size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok && value_type == REG_DWORD {
            Some(data)
        } else {
            None
        }
    }
}

fn read_registry_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value_wide: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_wide.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut value_type = REG_SZ;
        let mut data_size = 0u32;
        let probe_ok = RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut data_size),
        )
        .is_ok();
        if !probe_ok || data_size == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buffer = vec![0u8; data_size as usize];
        let query_ok = RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            Some(buffer.as_mut_ptr()),
            Some(&mut data_size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !query_ok {
            return None;
        }
        let units: Vec<u16> = buffer
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .take_while(|&u| u != 0)
            .collect();
        Some(String::from_utf16_lossy(&units))
    }
}

/// 探测当前操作系统版本与透明效果设置
pub fn detect_os_compat() -> OsCompatInfo {
    let nt_key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let display_version =
        read_registry_string(HKEY_LOCAL_MACHINE, nt_key, "DisplayVersion").unwrap_or_default();
    let build_number = read_registry_string(HKEY_LOCAL_MACHINE, nt_key, "CurrentBuild")
        .and_then(|raw| raw.parse::<u32>().ok())
        .unwrap_or(0);
    let is_windows_11 = is_windows_11_build(build_number);
    let transparency_enabled = read_registry_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "EnableTransparency",
    )
    .map(|flag| flag != 0)
    .unwrap_or(true);
    let backdrop_mode = resolve_backdrop_mode(is_windows_11, transparency_enabled);

    OsCompatInfo {
        display_version,
        build_number,
        is_windows_11,
        transparency_enabled,
        backdrop_mode,
    }
}

/// 根据用户液态玻璃设置与系统兼容状态实时应用窗口材质、深浅色边框与原生圆角
pub fn apply_window_backdrop(
    window: &WebviewWindow,
    compat: &OsCompatInfo,
    visual: &GlassVisualConfig,
) {
    apply_win11_dwm_frame_attrs(window, compat, visual.light_theme);

    let material = visual.material.trim().to_ascii_lowercase();
    let use_native_dwm = compat.is_windows_11 && compat.build_number >= 22621;

    if compat.backdrop_mode != BackdropMode::Acrylic || material == "solid" {
        let _ = window.set_effects(None);
        if use_native_dwm {
            let _ = try_apply_win11_system_backdrop(window, 1); // DWMSBT_NONE
        }
        return;
    }

    // Win11 22H2+ 优先使用原生 DWMWA_SYSTEMBACKDROP_TYPE，彻底消除旧版 Acrylic 四角白边与凸物
    if use_native_dwm {
        let _ = window.set_effects(None);
        let backdrop_type = match material.as_str() {
            "mica" => 2,   // DWMSBT_MAINWINDOW
            "tabbed" => 4, // DWMSBT_TABBEDWINDOW
            _ => 3,        // DWMSBT_TRANSIENTWINDOW (Win11 原生 Acrylic)
        };
        if try_apply_win11_system_backdrop(window, backdrop_type) {
            return;
        }
    }

    // 回退路径：Win11 21H2 或原生 DWM Backdrop 不可用时使用 EffectsBuilder
    let opacity_clamped = visual.opacity.clamp(15, 95) as u32;
    let result = match material.as_str() {
        "mica" => {
            let effects = EffectsBuilder::new()
                .effect(Effect::Mica)
                .state(EffectState::Active)
                .radius(8.0)
                .build();
            window.set_effects(effects)
        }
        "tabbed" => {
            let effects = EffectsBuilder::new()
                .effect(Effect::Tabbed)
                .state(EffectState::Active)
                .radius(8.0)
                .build();
            window.set_effects(effects)
        }
        _ => {
            let (r, g, b, alpha) = if visual.light_theme {
                (246, 248, 252, (opacity_clamped * 21 / 10).clamp(36, 235) as u8)
            } else {
                (16, 18, 26, (opacity_clamped * 19 / 10).clamp(32, 225) as u8)
            };
            let effects = EffectsBuilder::new()
                .effect(Effect::Acrylic)
                .state(EffectState::Active)
                .radius(8.0)
                .color(Color(r, g, b, alpha))
                .build();
            window.set_effects(effects)
        }
    };

    if let Err(err) = result {
        tracing::warn!(error = %err, material = %material, "应用窗口材质失败，已自动回退纯色基底");
        let _ = window.set_effects(None);
    }
}

/// 兼容入口：按默认液态玻璃参数应用窗口材质
#[allow(dead_code)]
pub fn apply_initial_window_backdrop(window: &WebviewWindow, compat: &OsCompatInfo) {
    let visual = GlassVisualConfig {
        light_theme: system_uses_light_theme(),
        ..GlassVisualConfig::default()
    };
    apply_window_backdrop(window, compat, &visual);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_windows_11_build_detection() {
        assert!(!is_windows_11_build(19045));
        assert!(!is_windows_11_build(21999));
        assert!(is_windows_11_build(22000));
        assert!(is_windows_11_build(26300));
    }

    #[test]
    fn test_backdrop_fallback_policy() {
        assert_eq!(resolve_backdrop_mode(true, true), BackdropMode::Acrylic);
        assert_eq!(
            resolve_backdrop_mode(true, false),
            BackdropMode::SolidFallback
        );
        assert_eq!(
            resolve_backdrop_mode(false, true),
            BackdropMode::SolidFallback
        );
    }
}
