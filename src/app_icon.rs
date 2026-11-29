use tray_icon::Icon;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HMODULE};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, HICON, ICONINFO, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW,
};

include!("app_icon_art.rs");

pub fn build_tray_icon() -> Icon {
    const SIZE: u32 = 32;
    Icon::from_rgba(render_icon_rgba(SIZE), SIZE, SIZE).expect("valid tray icon RGBA")
}

pub fn load_app_hicon(instance: HINSTANCE, size: i32) -> HICON {
    let size = size.clamp(16, 128);
    let module = HMODULE(instance.0);
    if !module.is_invalid() {
        if let Ok(handle) = unsafe {
            LoadImageW(
                Some(instance),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )
        } {
            if !handle.is_invalid() {
                return HICON(handle.0);
            }
        }
    }
    create_hicon_from_rgba(size as u32).unwrap_or_default()
}

fn create_hicon_from_rgba(size: u32) -> Option<HICON> {
    let w = size.max(16) as usize;
    let rgba = render_icon_rgba(w as u32);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(w as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color_bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(color_bmp.into());
            return None;
        }
        let dst = std::slice::from_raw_parts_mut(bits.cast::<u8>(), w * w * 4);
        for i in 0..(w * w) {
            let s = i * 4;
            dst[s] = rgba[s + 2];
            dst[s + 1] = rgba[s + 1];
            dst[s + 2] = rgba[s];
            dst[s + 3] = rgba[s + 3];
        }

        let mask_stride = w.div_ceil(16) * 2;
        let mask_bits = vec![0u8; mask_stride * w];
        let mask_bmp: HBITMAP = CreateBitmap(w as i32, w as i32, 1, 1, Some(mask_bits.as_ptr().cast()));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color_bmp.into());
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(mask_bmp.into());
        }
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_transparent_corners_opaque_center_and_valid_ico_header() {
        let rgba = render_icon_rgba(32);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        assert_eq!(rgba[3], 0, "top-left corner should stay transparent");
        let mid = (16 * 32 + 16) * 4;
        assert!(rgba[mid + 3] > 240, "center squircle should be opaque");
        assert!(rgba[mid] != rgba[mid + 2], "icon should have colorful gradient");

        let ico = encode_ico_bytes(&[16, 32]);
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 2, 0]);
        assert_eq!(ico[6], 16);
        assert_eq!(ico[22], 32);
    }
}
