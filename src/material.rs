use std::ffi::c_void;
use std::mem::size_of_val;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWINDOWATTRIBUTE, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HTTRANSPARENT, RegisterClassExW, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, WM_NCHITTEST,
    WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, s, w};

pub fn set_dwm_attribute<T>(window: HWND, attribute: DWMWINDOWATTRIBUTE, value: &T) -> bool {
    unsafe {
        DwmSetWindowAttribute(
            window,
            attribute,
            (value as *const T).cast(),
            size_of_val(value) as u32,
        )
        .is_ok()
    }
}

pub fn set_dark_frame(window: HWND, dark: bool) {
    set_dwm_attribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, &i32::from(dark));
}

pub fn set_client_alpha(window: HWND, enabled: bool) -> bool {
    // Added in Windows 11 build 26100, after the bindings used by this project.
    const DWMWA_REDIRECTIONBITMAP_ALPHA: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(39);
    set_dwm_attribute(window, DWMWA_REDIRECTIONBITMAP_ALPHA, &i32::from(enabled))
}

fn set_acrylic(window: HWND, enabled: bool, dark: bool) -> bool {
    if enabled {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        if unsafe { DwmExtendFrameIntoClientArea(window, &margins) }.is_ok() {
            // The accent recipe stays active on a non-activating flyout and follows the
            // selected app theme. The system backdrop remains available as a fallback.
            set_dwm_attribute(window, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE);
            if set_acrylic_accent(window, true, dark)
                || set_dwm_attribute(window, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_TRANSIENTWINDOW)
            {
                return true;
            }
        }
    }

    set_acrylic_accent(window, false, dark);
    set_dwm_attribute(window, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_NONE);
    let _ = unsafe { DwmExtendFrameIntoClientArea(window, &MARGINS::default()) };
    false
}

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    color: u32,
    animation: u32,
}

#[repr(C)]
struct CompositionAttribute {
    attribute: u32,
    data: *const c_void,
    len: usize,
}

fn set_acrylic_accent(window: HWND, enabled: bool, dark: bool) -> bool {
    type SetComposition = unsafe extern "system" fn(HWND, *const CompositionAttribute) -> BOOL;
    const ACCENT_POLICY: u32 = 19;
    const ENABLE_ACRYLIC_BLUR: u32 = 4;
    const MODERN_ACRYLIC_RECIPE: u32 = 2;
    let policy = AccentPolicy {
        state: if enabled { ENABLE_ACRYLIC_BLUR } else { 0 },
        flags: if enabled { MODERN_ACRYLIC_RECIPE } else { 0 },
        color: if dark { 0xCC22_1E1B } else { 0xCCFA_F6F2 },
        animation: 0,
    };
    let data = CompositionAttribute {
        attribute: ACCENT_POLICY,
        data: (&policy as *const AccentPolicy).cast(),
        len: size_of_val(&policy),
    };
    unsafe {
        let Ok(module) = GetModuleHandleW(w!("user32.dll")) else {
            return false;
        };
        let Some(entry) = GetProcAddress(module, s!("SetWindowCompositionAttribute")) else {
            return false;
        };
        let set_composition: SetComposition = std::mem::transmute(entry);
        set_composition(window, &data).as_bool()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct BackdropBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub radius: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BackdropKind {
    Settings,
}

pub struct GlassBackdrop {
    window: HWND,
    visible_at: Option<BackdropBounds>,
    dark: Option<bool>,
    rounded: Option<bool>,
}

impl GlassBackdrop {
    pub fn new(instance: HINSTANCE, _kind: BackdropKind) -> Option<Self> {
        let class = w!("DynamicTaskbarAcrylicSurface");
        let window = unsafe {
            let background = GetStockObject(BLACK_BRUSH);
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(backdrop_proc),
                hInstance: instance,
                hbrBackground: HBRUSH(background.0),
                lpszClassName: class,
                ..Default::default()
            });
            let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            CreateWindowExW(
                style,
                class,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )
            .ok()?
        };
        if !set_acrylic(window, true, false) {
            let _ = unsafe { DestroyWindow(window) };
            return None;
        }
        set_dwm_attribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND);
        set_dwm_attribute(window, DWMWA_TRANSITIONS_FORCEDISABLED, &1_i32);
        Some(Self {
            window,
            visible_at: None,
            dark: None,
            rounded: None,
        })
    }

    pub fn update(&mut self, foreground: HWND, bounds: Option<BackdropBounds>, dark: bool, restack: bool) -> bool {
        let Some(bounds) = bounds else {
            self.hide();
            return false;
        };
        if self.dark != Some(dark) {
            set_dark_frame(self.window, dark);
            if !set_acrylic(self.window, true, dark) {
                self.hide();
                return false;
            }
            self.dark = Some(dark);
        }
        let want_rounded = bounds.radius > 2;
        if self.rounded != Some(want_rounded) {
            let pref = if want_rounded { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
            set_dwm_attribute(self.window, DWMWA_WINDOW_CORNER_PREFERENCE, &pref);
            self.rounded = Some(want_rounded);
        }
        if !restack && self.visible_at == Some(bounds) {
            return true;
        }

        // Keep the material immediately below the window that owns input and text.
        if unsafe {
            SetWindowPos(
                self.window,
                Some(foreground),
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            )
        }
        .is_err()
        {
            self.hide();
            return false;
        }
        self.visible_at = Some(bounds);
        true
    }

    pub fn hide(&mut self) {
        if self.visible_at.take().is_some() {
            let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
        }
    }
}

impl Drop for GlassBackdrop {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.window) };
    }
}

unsafe extern "system" fn backdrop_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
