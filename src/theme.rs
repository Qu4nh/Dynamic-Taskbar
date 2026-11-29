use windows::core::{w, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_VALUE_TYPE,
};

pub const TASKBAR_STOP_COUNT: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTheme {
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TaskbarSurface {
    pub stops: [(f32, f32, f32); TASKBAR_STOP_COUNT],
    pub average: (f32, f32, f32),
    pub luminance: f32,
}

impl TaskbarSurface {
    pub fn from_stops(mut stops: [(f32, f32, f32); TASKBAR_STOP_COUNT]) -> Self {
        let (mut r_sum, mut g_sum, mut b_sum) = (0.0_f32, 0.0_f32, 0.0_f32);
        for stop in &mut stops {
            stop.0 = stop.0.clamp(0.0, 1.0);
            stop.1 = stop.1.clamp(0.0, 1.0);
            stop.2 = stop.2.clamp(0.0, 1.0);
            r_sum += stop.0;
            g_sum += stop.1;
            b_sum += stop.2;
        }
        let inv = 1.0 / TASKBAR_STOP_COUNT as f32;
        let average = (r_sum * inv, g_sum * inv, b_sum * inv);
        let luminance = (0.2126 * average.0 + 0.7152 * average.1 + 0.0722 * average.2).clamp(0.0, 1.0);
        Self {
            stops,
            average,
            luminance,
        }
    }

    pub fn solid(rgb: (f32, f32, f32)) -> Self {
        Self::from_stops([rgb; TASKBAR_STOP_COUNT])
    }

    pub fn is_light(&self) -> bool {
        self.luminance >= 0.46
    }

    pub fn fallback(system_light: bool, color_prevalence: bool, accent: (f32, f32, f32)) -> Self {
        if color_prevalence {
            let tinted = (
                (accent.0 * 0.72 + 0.04).clamp(0.0, 1.0),
                (accent.1 * 0.72 + 0.04).clamp(0.0, 1.0),
                (accent.2 * 0.72 + 0.04).clamp(0.0, 1.0),
            );
            Self::solid(tinted)
        } else if system_light {
            Self::solid((239.0 / 255.0, 239.0 / 255.0, 239.0 / 255.0))
        } else {
            Self::solid((32.0 / 255.0, 32.0 / 255.0, 32.0 / 255.0))
        }
    }

    pub fn max_delta(&self, other: &Self) -> f32 {
        let mut max_diff = 0.0_f32;
        for (a, b) in self.stops.iter().zip(other.stops.iter()) {
            max_diff = max_diff
                .max((a.0 - b.0).abs())
                .max((a.1 - b.1).abs())
                .max((a.2 - b.2).abs());
        }
        max_diff
    }
}

#[derive(Debug, Clone)]
pub struct ThemePalette {
    pub kind: ResolvedTheme,
    pub accent: D2D1_COLOR_F,
    pub accent_soft: D2D1_COLOR_F,
    pub accent_text: D2D1_COLOR_F,

    // Collapsed taskbar integration
    pub pill_rest_fill: D2D1_COLOR_F,
    pub pill_hover_fill: D2D1_COLOR_F,
    pub pill_text_primary: D2D1_COLOR_F,
    pub pill_text_secondary: D2D1_COLOR_F,

    // Expanded panel (adapted to Windows 11 Taskbar surface)
    pub panel_bottom: D2D1_COLOR_F,
    pub panel_stops: [D2D1_COLOR_F; TASKBAR_STOP_COUNT],
    pub panel_border: D2D1_COLOR_F,
    pub card_fill: D2D1_COLOR_F,
    pub card_hover_fill: D2D1_COLOR_F,
    pub card_border: D2D1_COLOR_F,
    pub track_bg: D2D1_COLOR_F,
    pub tab_bar_bg: D2D1_COLOR_F,
    pub tab_active_bg: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub success: D2D1_COLOR_F,
    pub danger: D2D1_COLOR_F,
    pub danger_bg: D2D1_COLOR_F,
    pub amber: D2D1_COLOR_F,
    pub play_btn_bg: D2D1_COLOR_F,
    pub play_btn_fg: D2D1_COLOR_F,
}

#[inline]
pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

#[inline]
pub fn rgba_f(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r.clamp(0.0, 1.0),
        g: g.clamp(0.0, 1.0),
        b: b.clamp(0.0, 1.0),
        a: a.clamp(0.0, 1.0),
    }
}

pub fn lerp_color(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    let t = t.clamp(0.0, 1.0);
    D2D1_COLOR_F {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

pub fn with_alpha(mut c: D2D1_COLOR_F, alpha: f32) -> D2D1_COLOR_F {
    c.a = (c.a * alpha).clamp(0.0, 1.0);
    c
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme`.
/// Returns `true` when the Windows 11 Taskbar uses Light mode.
pub fn read_system_uses_light_theme() -> bool {
    let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value_name = w!("SystemUsesLightTheme");
    read_hkcu_dword(subkey, value_name).map(|v| v != 0).unwrap_or(true)
}

pub fn read_apps_use_light_theme() -> bool {
    let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    read_hkcu_dword(subkey, w!("AppsUseLightTheme")).map_or(true, |value| value != 0)
}

pub fn transparency_enabled() -> bool {
    let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    read_hkcu_dword(subkey, w!("EnableTransparency")).is_none_or(|value| value != 0)
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\ColorPrevalence`.
/// Returns `true` when "Show accent color on Start and taskbar" is enabled.
pub fn read_color_prevalence() -> bool {
    let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    read_hkcu_dword(subkey, w!("ColorPrevalence")).is_some_and(|value| value != 0)
}

pub fn compute_surface_from_bgra(
    bgra: &[u8],
    width: usize,
    height: usize,
) -> Option<TaskbarSurface> {
    let pixel_count = width.checked_mul(height)?;
    let required_bytes = pixel_count.checked_mul(4)?;
    if width < TASKBAR_STOP_COUNT || height == 0 || bgra.len() < required_bytes {
        return None;
    }

    let mut raw = [(0.0_f32, 0.0_f32, 0.0_f32); TASKBAR_STOP_COUNT];
    for (bucket, slot) in raw.iter_mut().enumerate() {
        let x0 = (bucket * width) / TASKBAR_STOP_COUNT;
        let x1 = ((bucket + 1) * width) / TASKBAR_STOP_COUNT;
        if x1 <= x0 {
            return None;
        }
        let mut hist_r = [0u32; 256];
        let mut hist_g = [0u32; 256];
        let mut hist_b = [0u32; 256];
        let mut total = 0u32;

        for y in 0..height {
            let row_start = y * width;
            for x in x0..x1 {
                let idx = (row_start + x) * 4;
                hist_b[bgra[idx] as usize] += 1;
                hist_g[bgra[idx + 1] as usize] += 1;
                hist_r[bgra[idx + 2] as usize] += 1;
                total += 1;
            }
        }
        if total == 0 {
            return None;
        }

        let median = |hist: &[u32; 256]| -> f32 {
            let target = total / 2;
            let mut acc = 0u32;
            for (val, &count) in hist.iter().enumerate() {
                acc += count;
                if acc > target {
                    return val as f32 / 255.0;
                }
            }
            1.0
        };
        *slot = (median(&hist_r), median(&hist_g), median(&hist_b));
    }

    let blend3 = |a: (f32, f32, f32), wa: f32, b: (f32, f32, f32), wb: f32, c: (f32, f32, f32), wc: f32| {
        (
            a.0 * wa + b.0 * wb + c.0 * wc,
            a.1 * wa + b.1 * wb + c.1 * wc,
            a.2 * wa + b.2 * wb + c.2 * wc,
        )
    };

    let stops = [
        blend3(raw[0], 0.85, raw[1], 0.15, raw[0], 0.0),
        blend3(raw[0], 0.15, raw[1], 0.70, raw[2], 0.15),
        blend3(raw[1], 0.15, raw[2], 0.70, raw[3], 0.15),
        blend3(raw[2], 0.15, raw[3], 0.70, raw[4], 0.15),
        blend3(raw[4], 0.85, raw[3], 0.15, raw[4], 0.0),
    ];
    Some(TaskbarSurface::from_stops(stops))
}

pub fn compute_vertical_surface_from_bgra(
    bgra: &[u8],
    width: usize,
    height: usize,
) -> Option<TaskbarSurface> {
    let pixel_count = width.checked_mul(height)?;
    let required_bytes = pixel_count.checked_mul(4)?;
    if width == 0 || height < TASKBAR_STOP_COUNT || bgra.len() < required_bytes {
        return None;
    }

    let mut raw = [(0.0_f32, 0.0_f32, 0.0_f32); TASKBAR_STOP_COUNT];
    for (bucket, slot) in raw.iter_mut().enumerate() {
        let y0 = (bucket * height) / TASKBAR_STOP_COUNT;
        let y1 = ((bucket + 1) * height) / TASKBAR_STOP_COUNT;
        if y1 <= y0 {
            return None;
        }
        let mut hist_r = [0u32; 256];
        let mut hist_g = [0u32; 256];
        let mut hist_b = [0u32; 256];
        let mut total = 0u32;

        for y in y0..y1 {
            let row_start = y * width;
            for x in 0..width {
                let idx = (row_start + x) * 4;
                hist_b[bgra[idx] as usize] += 1;
                hist_g[bgra[idx + 1] as usize] += 1;
                hist_r[bgra[idx + 2] as usize] += 1;
                total += 1;
            }
        }
        if total == 0 {
            return None;
        }

        let median = |hist: &[u32; 256]| -> f32 {
            let target = total / 2;
            let mut acc = 0u32;
            for (val, &count) in hist.iter().enumerate() {
                acc += count;
                if acc > target {
                    return val as f32 / 255.0;
                }
            }
            1.0
        };
        *slot = (median(&hist_r), median(&hist_g), median(&hist_b));
    }

    let blend3 = |a: (f32, f32, f32), wa: f32, b: (f32, f32, f32), wb: f32, c: (f32, f32, f32), wc: f32| {
        (
            a.0 * wa + b.0 * wb + c.0 * wc,
            a.1 * wa + b.1 * wb + c.1 * wc,
            a.2 * wa + b.2 * wb + c.2 * wc,
        )
    };

    let stops = [
        blend3(raw[0], 0.85, raw[1], 0.15, raw[0], 0.0),
        blend3(raw[0], 0.15, raw[1], 0.70, raw[2], 0.15),
        blend3(raw[1], 0.15, raw[2], 0.70, raw[3], 0.15),
        blend3(raw[2], 0.15, raw[3], 0.70, raw[4], 0.15),
        blend3(raw[4], 0.85, raw[3], 0.15, raw[4], 0.0),
    ];
    Some(TaskbarSurface::from_stops(stops))
}

fn compute_solid_surface_from_bgra(bgra: &[u8], width: usize, height: usize) -> Option<TaskbarSurface> {
    if width == 0 || height == 0 || bgra.len() < width * height * 4 {
        return None;
    }
    let mut hist_r = [0u32; 256];
    let mut hist_g = [0u32; 256];
    let mut hist_b = [0u32; 256];
    let mut total = 0u32;

    for y in 0..height {
        let row_start = y * width;
        for x in 0..width {
            let idx = (row_start + x) * 4;
            hist_b[bgra[idx] as usize] += 1;
            hist_g[bgra[idx + 1] as usize] += 1;
            hist_r[bgra[idx + 2] as usize] += 1;
            total += 1;
        }
    }
    if total == 0 {
        return None;
    }

    let median = |hist: &[u32; 256]| -> f32 {
        let target = total / 2;
        let mut acc = 0u32;
        for (val, &count) in hist.iter().enumerate() {
            acc += count;
            if acc > target {
                return val as f32 / 255.0;
            }
        }
        1.0
    };
    let color = (median(&hist_r), median(&hist_g), median(&hist_b));
    Some(TaskbarSurface::from_stops([color; TASKBAR_STOP_COUNT]))
}

/// Samples a clean strip along the inner edge of the Windows taskbar without `CAPTUREBLT`,
/// excluding our `WS_EX_LAYERED` dock window so live wallpaper/accent/theme colors are captured.
#[allow(clippy::too_many_arguments)]
pub fn sample_taskbar_surface(
    edge: crate::taskbar::TaskbarEdge,
    taskbar_left: i32,
    taskbar_top: i32,
    taskbar_right: i32,
    taskbar_bottom: i32,
    span_left: i32,
    span_right: i32,
    span_top: i32,
    span_bottom: i32,
    dpi_scale: f64,
) -> Option<TaskbarSurface> {
    use crate::taskbar::TaskbarEdge;

    let scale = dpi_scale.max(0.5);
    let offset = (2.0 * scale).round().max(2.0) as i32;
    let strip = (3.0 * scale).round().clamp(2.0, 6.0) as i32;

    let (sample_x, sample_y, width, height, horizontal) = match edge {
        TaskbarEdge::Bottom | TaskbarEdge::Top => {
            let tb_h = taskbar_bottom - taskbar_top;
            if tb_h < 12 {
                return None;
            }
            let x0 = span_left.clamp(taskbar_left, taskbar_right);
            let x1 = span_right.clamp(taskbar_left, taskbar_right);
            let width = x1 - x0;
            if width < TASKBAR_STOP_COUNT as i32 {
                return None;
            }
            let sample_y = if edge == TaskbarEdge::Top {
                (taskbar_bottom - offset - strip).max(taskbar_top)
            } else {
                (taskbar_top + offset).min(taskbar_bottom - strip)
            };
            if sample_y < taskbar_top || sample_y + strip > taskbar_bottom {
                return None;
            }
            (x0, sample_y, width, strip, true)
        }
        TaskbarEdge::Left | TaskbarEdge::Right => {
            let tb_w = taskbar_right - taskbar_left;
            let tb_h = taskbar_bottom - taskbar_top;
            if tb_w < 12 || tb_h < 32 {
                return None;
            }
            let y0 = span_top.clamp(taskbar_top, (taskbar_bottom - 32).max(taskbar_top));
            let y1 = span_bottom.clamp((y0 + 32).min(taskbar_bottom), taskbar_bottom);
            let height = y1 - y0;
            if height < 8 {
                return None;
            }
            let sample_x = if edge == TaskbarEdge::Left {
                (taskbar_right - offset - strip).max(taskbar_left)
            } else {
                (taskbar_left + offset).min(taskbar_right - strip)
            };
            if sample_x < taskbar_left || sample_x + strip > taskbar_right {
                return None;
            }
            (sample_x, y0, strip, height, false)
        }
    };

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut surface = None;

        if let Ok(dib) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(mem_dc, dib.into());
            if BitBlt(mem_dc, 0, 0, width, height, Some(screen_dc), sample_x, sample_y, SRCCOPY).is_ok()
                && !bits.is_null()
            {
                let byte_len = (width as usize) * (height as usize) * 4;
                let slice = std::slice::from_raw_parts(bits.cast::<u8>(), byte_len);
                surface = if horizontal {
                    compute_surface_from_bgra(slice, width as usize, height as usize)
                } else {
                    compute_vertical_surface_from_bgra(slice, width as usize, height as usize)
                        .or_else(|| compute_solid_surface_from_bgra(slice, width as usize, height as usize))
                };
            }
            if !old.is_invalid() {
                let _ = SelectObject(mem_dc, old);
            }
            let _ = DeleteObject(dib.into());
        }

        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        surface
    }
}

/// Reads `HKCU\Software\Microsoft\Windows\DWM\AccentColor` (ABGR DWORD) as normalized `(r, g, b)`.
pub fn read_system_accent_rgb() -> (f32, f32, f32) {
    let subkey = w!(r"Software\Microsoft\Windows\DWM");
    let value_name = w!("AccentColor");
    if let Some(abgr) = read_hkcu_dword(subkey, value_name) {
        let r = (abgr & 0xFF) as f32 / 255.0;
        let g = ((abgr >> 8) & 0xFF) as f32 / 255.0;
        let b = ((abgr >> 16) & 0xFF) as f32 / 255.0;
        return (r, g, b);
    }
    // Fallback Windows 11 Blue (#0078D4)
    (0.0, 120.0 / 255.0, 212.0 / 255.0)
}

fn read_hkcu_dword(subkey: PCWSTR, value_name: PCWSTR) -> Option<u32> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, None, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut data: u32 = 0;
        let mut data_len = std::mem::size_of::<u32>() as u32;
        let mut reg_type = REG_VALUE_TYPE::default();
        let res = RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut reg_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut data_len),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() && reg_type == REG_DWORD && data_len == 4 {
            Some(data)
        } else {
            None
        }
    }
}

pub fn uses_light_theme(theme_mode: &str, windows_light: bool) -> bool {
    match theme_mode {
        "light" => true,
        "dark" => false,
        _ => windows_light,
    }
}

impl ThemePalette {
    pub fn is_light(&self) -> bool {
        self.kind == ResolvedTheme::Light
    }

    pub fn resolve(
        theme_mode: &str,
        windows_light: bool,
        sys_accent: (f32, f32, f32),
        album_accent: Option<(f32, f32, f32)>,
    ) -> Self {
        Self::resolve_with_surface(theme_mode, windows_light, sys_accent, album_accent, None)
    }

    pub fn resolve_with_surface(
        theme_mode: &str,
        windows_light: bool,
        sys_accent: (f32, f32, f32),
        album_accent: Option<(f32, f32, f32)>,
        taskbar_surface: Option<TaskbarSurface>,
    ) -> Self {
        let (is_light, active_surface) = if theme_mode == "auto" {
            let light = taskbar_surface.map_or(windows_light, |s| s.is_light());
            (light, taskbar_surface)
        } else {
            let light = uses_light_theme(theme_mode, windows_light);
            (light, taskbar_surface.filter(|s| s.is_light() == light))
        };

        let fallback_surface = if is_light {
            TaskbarSurface::solid((243.0 / 255.0, 243.0 / 255.0, 243.0 / 255.0))
        } else {
            TaskbarSurface::solid((32.0 / 255.0, 32.0 / 255.0, 32.0 / 255.0))
        };
        let resolved_surface = active_surface.unwrap_or(fallback_surface);
        let panel_stops = resolved_surface
            .stops
            .map(|(r, g, b)| rgba_f(r, g, b, 1.0));
        let panel_avg = rgba_f(
            resolved_surface.average.0,
            resolved_surface.average.1,
            resolved_surface.average.2,
            1.0,
        );

        let (ar, ag, ab) = album_accent.unwrap_or(sys_accent);
        let cover_color = rgba_f(ar, ag, ab, 1.0);
        // Ensure accent stays readable on the chosen background
        let mut accent = if album_accent.is_some() {
            lerp_color(cover_color, if is_light {
                rgba(0, 0, 0, 1.0)
            } else {
                rgba(255, 255, 255, 1.0)
            }, if is_light { 0.25 } else { 0.35 })
        } else if is_light {
            rgba_f(ar * 0.86, ag * 0.86, ab * 0.90, 1.0)
        } else {
            rgba_f(
                (ar * 1.12).max(0.22),
                (ag * 1.12).max(0.55),
                (ab * 1.15).max(0.85),
                1.0,
            )
        };
        if let Some(surface) = active_surface {
            let diff = (accent.r - surface.average.0).abs()
                + (accent.g - surface.average.1).abs()
                + (accent.b - surface.average.2).abs();
            let accent_lum = 0.2126 * accent.r + 0.7152 * accent.g + 0.0722 * accent.b;
            let lum_diff = (accent_lum - surface.luminance).abs();
            if diff < 0.42 || lum_diff < 0.18 {
                accent = if is_light {
                    rgba_f(accent.r * 0.45, accent.g * 0.45, accent.b * 0.45, 1.0)
                } else {
                    rgba_f(
                        accent.r + (1.0 - accent.r) * 0.62,
                        accent.g + (1.0 - accent.g) * 0.62,
                        accent.b + (1.0 - accent.b) * 0.62,
                        1.0,
                    )
                };
            }
        }

        if is_light {
            Self {
                kind: ResolvedTheme::Light,
                accent,
                accent_soft: rgba_f(accent.r, accent.g, accent.b, 0.14),
                accent_text: rgba_f(accent.r * 0.78, accent.g * 0.78, accent.b * 0.78, 1.0),
                // Alpha = 0.004 keeps hit-testing active across the pill while letting the
                // underlying Windows 11 Light Taskbar show through completely invisibly!
                pill_rest_fill: rgba(255, 255, 255, 0.004),
                pill_hover_fill: rgba(255, 255, 255, 0.44),
                pill_text_primary: rgba(20, 22, 26, 0.94),
                pill_text_secondary: rgba(42, 46, 52, 0.78),

                panel_bottom: panel_avg,
                panel_stops,
                panel_border: rgba(0, 0, 0, 0.09),
                card_fill: rgba(0, 0, 0, 0.045),
                card_hover_fill: rgba(0, 0, 0, 0.08),
                card_border: rgba(0, 0, 0, 0.085),
                track_bg: rgba(0, 0, 0, 0.09),
                tab_bar_bg: rgba(0, 0, 0, 0.05),
                tab_active_bg: rgba(255, 255, 255, 0.78),
                text_primary: rgba(20, 22, 26, 0.94),
                text_secondary: rgba(36, 40, 46, 0.74),
                text_muted: rgba(48, 52, 60, 0.58),
                success: rgba(15, 123, 15, 1.0),
                danger: rgba(196, 43, 28, 0.98),
                danger_bg: rgba(196, 43, 28, 0.11),
                amber: rgba(157, 93, 0, 1.0),
                play_btn_bg: rgba(22, 26, 34, 0.94),
                play_btn_fg: rgba(255, 255, 255, 0.98),
            }
        } else {
            Self {
                kind: ResolvedTheme::Dark,
                accent,
                accent_soft: rgba_f(accent.r, accent.g, accent.b, 0.20),
                accent_text: rgba_f(
                    (accent.r * 1.15).min(1.0),
                    (accent.g * 1.15).min(1.0),
                    (accent.b * 1.15).min(1.0),
                    1.0,
                ),
                pill_rest_fill: rgba(255, 255, 255, 0.004),
                pill_hover_fill: rgba(255, 255, 255, 0.09),
                pill_text_primary: rgba(244, 247, 252, 0.95),
                pill_text_secondary: rgba(176, 186, 204, 0.84),

                panel_bottom: panel_avg,
                panel_stops,
                panel_border: rgba(255, 255, 255, 0.10),
                card_fill: rgba(255, 255, 255, 0.065),
                card_hover_fill: rgba(255, 255, 255, 0.11),
                card_border: rgba(255, 255, 255, 0.09),
                track_bg: rgba(255, 255, 255, 0.12),
                tab_bar_bg: rgba(255, 255, 255, 0.06),
                tab_active_bg: rgba(255, 255, 255, 0.15),
                text_primary: rgba(248, 249, 252, 0.96),
                text_secondary: rgba(235, 240, 248, 0.76),
                text_muted: rgba(220, 226, 236, 0.58),
                success: rgba(108, 203, 95, 1.0),
                danger: rgba(255, 153, 164, 0.98),
                danger_bg: rgba(255, 153, 164, 0.16),
                amber: rgba(245, 183, 49, 1.0),
                play_btn_bg: rgba(248, 250, 252, 0.96),
                play_btn_fg: rgba(12, 14, 20, 0.98),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_colors_adapt_accent_without_tinting_taskbar_surface() {
        let light_tb = TaskbarSurface::solid((0.94, 0.94, 0.94));
        let dark_tb = TaskbarSurface::solid((0.12, 0.12, 0.12));
        for (mode, surface) in [("light", light_tb), ("dark", dark_tb)] {
            let neutral = ThemePalette::resolve_with_surface(
                mode,
                true,
                (0.0, 0.47, 0.83),
                Some((0.25, 0.25, 0.25)),
                Some(surface),
            );
            assert!((neutral.accent_text.r - neutral.accent_text.b).abs() < 0.001);

            let red = ThemePalette::resolve_with_surface(
                mode,
                true,
                (0.0, 0.47, 0.83),
                Some((0.8, 0.1, 0.12)),
                Some(surface),
            );
            assert!(red.accent_text.r > red.accent_text.b);
            assert!((red.panel_stops[2].r - surface.stops[2].0).abs() < 0.001);
            assert!((red.panel_stops[2].g - surface.stops[2].1).abs() < 0.001);
            assert!((red.panel_stops[2].b - surface.stops[2].2).abs() < 0.001);
            assert!(red.pill_rest_fill.a < 0.01);
        }
    }

    #[test]
    fn resolve_theme_respects_override_and_transparent_rest_pill() {
        let light = ThemePalette::resolve("light", false, (0.0, 0.5, 0.9), None);
        assert_eq!(light.kind, ResolvedTheme::Light);
        assert!(light.pill_rest_fill.a < 0.01);
        assert!(light.panel_stops[0].r > 0.9);
        assert!((light.success.g - 123.0 / 255.0).abs() < 0.01);

        let dark = ThemePalette::resolve("dark", true, (0.0, 0.5, 0.9), None);
        assert_eq!(dark.kind, ResolvedTheme::Dark);
        assert!(dark.pill_rest_fill.a < 0.01);
        assert!(dark.panel_stops[0].r < 0.2);
        assert!((dark.success.g - 203.0 / 255.0).abs() < 0.01);

        let auto_light = ThemePalette::resolve("auto", true, (0.0, 0.5, 0.9), None);
        assert_eq!(auto_light.kind, ResolvedTheme::Light);
    }

    #[test]
    fn compute_surface_from_bgra_extracts_horizontal_gradient_and_rejects_outliers() {
        let width = 50usize;
        let height = 4usize;
        let mut bgra = vec![0u8; width * height * 4];
        let bucket_rgb: [(u8, u8, u8); TASKBAR_STOP_COUNT] = [
            (180, 220, 185),
            (215, 225, 205),
            (238, 232, 220),
            (242, 224, 206),
            (244, 210, 195),
        ];

        for y in 0..height {
            for x in 0..width {
                let bucket = (x * TASKBAR_STOP_COUNT) / width;
                let (r, g, b) = bucket_rgb[bucket];
                let idx = (y * width + x) * 4;
                bgra[idx] = b;
                bgra[idx + 1] = g;
                bgra[idx + 2] = r;
                bgra[idx + 3] = 255;
            }
        }
        // Inject harsh outlier pixels into row 0 across all buckets; median must ignore them.
        for x in 0..width {
            let idx = x * 4;
            bgra[idx] = 0;
            bgra[idx + 1] = 0;
            bgra[idx + 2] = 0;
        }

        let surface = compute_surface_from_bgra(&bgra, width, height).unwrap();
        assert!(surface.is_light());
        // Left stop should stay greener than right stop, right stop warmer red/peach than left.
        assert!(surface.stops[0].1 > surface.stops[0].0);
        assert!(surface.stops[4].0 > surface.stops[4].2);
        assert!(surface.stops[4].0 > surface.stops[0].0 + 0.15);
    }

    #[test]
    fn palette_adapts_polarity_gradient_and_accent_contrast_from_taskbar_surface() {
        let warm_light = TaskbarSurface::from_stops([
            (0.75, 0.88, 0.76),
            (0.85, 0.89, 0.82),
            (0.94, 0.91, 0.86),
            (0.95, 0.88, 0.81),
            (0.95, 0.82, 0.76),
        ]);
        // Auto mode follows the warm taskbar gradient even if fallback windows_light is false.
        let adapted = ThemePalette::resolve_with_surface(
            "auto",
            false,
            (0.0, 0.47, 0.83),
            None,
            Some(warm_light),
        );
        assert!(adapted.is_light());
        assert!((adapted.panel_stops[0].r - 0.75).abs() < 0.01);
        assert!((adapted.panel_stops[4].r - 0.95).abs() < 0.01);

        // Explicit dark mode ignores mismatched light taskbar surface.
        let forced_dark = ThemePalette::resolve_with_surface(
            "dark",
            true,
            (0.0, 0.47, 0.83),
            None,
            Some(warm_light),
        );
        assert!(!forced_dark.is_light());
        assert!(forced_dark.panel_stops[0].r < 0.2);

        // Dark accent taskbar (ColorPrevalence=1) keeps blue accent legible via contrast boost.
        let accent_surface = TaskbarSurface::solid((0.08, 0.42, 0.76));
        let prev = ThemePalette::resolve_with_surface(
            "auto",
            true,
            (0.0, 0.40, 0.72),
            None,
            Some(accent_surface),
        );
        assert!(!prev.is_light());
        let contrast = (prev.accent.r - accent_surface.average.0).abs()
            + (prev.accent.g - accent_surface.average.1).abs()
            + (prev.accent.b - accent_surface.average.2).abs();
        assert!(contrast >= 0.40, "expected readable accent contrast, got {contrast}");
    }
}
