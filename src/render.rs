use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::os::windows::fs::MetadataExt;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{COLORREF, GENERIC_READ, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Brush, ID2D1DCRenderTarget, ID2D1Factory,
    ID2D1LinearGradientBrush, ID2D1RadialGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_BRUSH_PROPERTIES, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BitBlt, SRCCOPY, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::WindowsAndMessaging::{
    ULW_ALPHA, ULW_EX_NORESIZE, UPDATE_LAYERED_WINDOW_FLAGS, UPDATELAYEREDWINDOWINFO,
    UpdateLayeredWindow, UpdateLayeredWindowIndirect,
};
use windows_numerics::{Matrix3x2, Vector2};
use windows::Win32::Foundation::SIZE as IconSize;
use windows::Win32::Graphics::Imaging::WICBitmapUseAlpha;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    SIIGBF_INCACHEONLY, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;
use windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_CHARACTER;

use crate::lyrics::LyricSweep;
use crate::theme::{lerp_color, rgba, with_alpha, TASKBAR_STOP_COUNT};
use crate::ui::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelSeamEdge {
    Bottom,
    Top,
    Left,
    Right,
}

pub struct LyricPaint {
    pub sweep: Option<LyricSweep>,
    pub pan: f32,
    pub ink: D2D1_COLOR_F,
    pub pending: D2D1_COLOR_F,
    pub glow: D2D1_COLOR_F,
}

#[derive(Clone, Copy)]
pub struct PlaybackMeter {
    pub area: Rect,
    pub color: D2D1_COLOR_F,
    pub voice_level: Option<f32>,
}

impl PlaybackMeter {
    fn paint(self, r: &D2dRenderer, phase: f32, origin_x: f32, origin_y: f32) {
        let (offsets, phase, minimum, energy) = if let Some(level) = self.voice_level {
            ([0.4, 1.8, 3.1, 4.5], phase * 1.15, 0.20, 0.24 + level.clamp(0.0, 1.0) * 0.76)
        } else {
            ([0.0, 1.4, 2.7, 4.1], phase, 0.18, 1.0)
        };
        let y_align = if self.voice_level.is_some() { 0.5 } else { 1.0 };
        let Rect { x, y, h, .. } = self.area;
        for (index, offset) in offsets.into_iter().enumerate() {
            let wave = ((phase + offset).sin() * 0.5 + 0.5).clamp(minimum, 1.0);
            let height = (h * wave * energy).clamp(3.0, h);
            r.fill_rounded_rect(
                x - origin_x + index as f32 * 4.5, y - origin_y + (h - height) * y_align,
                2.5, height, 1.25, self.color,
            );
        }
    }
}

struct MeterPatch {
    meter: PlaybackMeter,
    pixels: RECT,
    background: ID2D1Bitmap,
    scale: f32,
}

struct LyricBackground {
    tint: [f32; 3],
    base: ID2D1LinearGradientBrush,
    blooms: [ID2D1RadialGradientBrush; 2],
}

struct LyricLineLayout {
    layout: IDWriteTextLayout,
    text_len: u32,
    width: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PanelSurfaceKey {
    area: [u32; 4],
    radius: u32,
    seam: u32,
    attachment: u32,
    span: [u32; 2],
    stops: [[u32; 4]; TASKBAR_STOP_COUNT],
    border: [u32; 4],
    opacity: u32,
    is_light: bool,
    seam_edge: u8,
    dpi: [u32; 2],
}

impl PanelSurfaceKey {
    #[allow(clippy::too_many_arguments)]
    fn new(
        area: Rect,
        radius: f32,
        seam: f32,
        attachment: f32,
        span_0: f32,
        span_1: f32,
        stops: [D2D1_COLOR_F; TASKBAR_STOP_COUNT],
        border: D2D1_COLOR_F,
        opacity: f32,
        is_light: bool,
        seam_edge: PanelSeamEdge,
        dpi_x: f32,
        dpi_y: f32,
    ) -> Self {
        let col = |c: D2D1_COLOR_F| [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()];
        Self {
            area: [area.x.to_bits(), area.y.to_bits(), area.w.to_bits(), area.h.to_bits()],
            radius: radius.to_bits(),
            seam: seam.to_bits(),
            attachment: attachment.to_bits(),
            span: [span_0.to_bits(), span_1.to_bits()],
            stops: stops.map(col),
            border: col(border),
            opacity: opacity.to_bits(),
            is_light,
            seam_edge: seam_edge as u8,
            dpi: [dpi_x.to_bits(), dpi_y.to_bits()],
        }
    }
}

struct PanelSurfaceCache {
    key: PanelSurfaceKey,
    origin_x: f32,
    origin_y: f32,
    w: f32,
    h: f32,
    bitmap: ID2D1Bitmap,
}

pub struct TextFormats {
    pub body_11_5: IDWriteTextFormat,
    pub semibold_11_5: IDWriteTextFormat,
    pub semibold_13: IDWriteTextFormat,
    pub bold_15: IDWriteTextFormat,
    pub bold_21: IDWriteTextFormat,
    #[allow(dead_code)]
    pub lyric_19: IDWriteTextFormat,
    pub settings_title: IDWriteTextFormat,
    pub settings_body: IDWriteTextFormat,
    pub regular_10_5: IDWriteTextFormat,
    pub semibold_10_5: IDWriteTextFormat,
    pub regular_9_5: IDWriteTextFormat,
    pub semibold_9_5: IDWriteTextFormat,
    pub icon_11: IDWriteTextFormat,
    pub icon_13: IDWriteTextFormat,
    pub icon_16: IDWriteTextFormat,
    pub icon_22: IDWriteTextFormat,
    pub file_name: IDWriteTextFormat,
}

pub struct D2dRenderer {
    pub d2d_factory: ID2D1Factory,
    pub wic_factory: IWICImagingFactory,
    dwrite_factory: IDWriteFactory,
    pub rt: ID2D1DCRenderTarget,
    pub brush: ID2D1SolidColorBrush,
    pub round_stroke: windows::Win32::Graphics::Direct2D::ID2D1StrokeStyle,
    pub formats: TextFormats,

    mem_dc: HDC,
    hbitmap: HBITMAP,
    old_obj: HGDIOBJ,
    buf_w: i32,
    buf_h: i32,
    buf_bits: *const u8,
    defer_meter: bool,
    meter_patch_failed: bool,
    pending_meter: Cell<Option<(PlaybackMeter, f32)>>,
    meter_drawn: Cell<bool>,
    meter_patch: Option<MeterPatch>,
    lyric_background: RefCell<Option<LyricBackground>>,
    panel_surface: RefCell<Option<PanelSurfaceCache>>,
    lyric_layouts: RefCell<HashMap<(usize, u32), HashMap<String, LyricLineLayout>>>,

    cached_thumb_id: u64,
    cached_bitmap: Option<ID2D1Bitmap>,
    prev_bitmap: Option<ID2D1Bitmap>,
    cached_accent: Option<(f32, f32, f32)>,
    file_previews: RefCell<HashMap<String, Option<ID2D1Bitmap>>>,
    app_icons: RefCell<HashMap<String, Option<ID2D1Bitmap>>>,
    discord_avatars: RefCell<HashMap<String, Option<ID2D1Bitmap>>>,
    brand_icon: RefCell<Option<ID2D1Bitmap>>,
}

impl D2dRenderer {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite_factory: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let wic_factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;

            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = d2d_factory.CreateDCRenderTarget(&rt_props)?;
            let brush = rt.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                ..Default::default()
            };
            let round_stroke = d2d_factory.CreateStrokeStyle(&stroke_props, None)?;
            let formats = build_text_formats(&dwrite_factory)?;
            let mem_dc = CreateCompatibleDC(None);

            Ok(Self {
                d2d_factory,
                wic_factory,
                dwrite_factory,
                rt,
                brush,
                round_stroke,
                formats,
                mem_dc,
                hbitmap: HBITMAP::default(),
                old_obj: HGDIOBJ::default(),
                buf_w: 0,
                buf_h: 0,
                buf_bits: std::ptr::null(),
                defer_meter: false,
                meter_patch_failed: false,
                pending_meter: Cell::new(None),
                meter_drawn: Cell::new(false),
                meter_patch: None,
                lyric_background: RefCell::new(None),
                panel_surface: RefCell::new(None),
                lyric_layouts: RefCell::new(HashMap::new()),
                cached_thumb_id: 0,
                cached_bitmap: None,
                prev_bitmap: None,
                cached_accent: None,
                file_previews: RefCell::new(HashMap::new()),
                app_icons: RefCell::new(HashMap::new()),
                discord_avatars: RefCell::new(HashMap::new()),
                brand_icon: RefCell::new(None),
            })
        }
    }

    pub fn update_album_art(
        &mut self,
        thumb_id: u64,
        bytes: Option<&[u8]>,
    ) -> (Option<ID2D1Bitmap>, Option<(f32, f32, f32)>) {
        if thumb_id != self.cached_thumb_id {
            self.cached_thumb_id = thumb_id;
            if self.cached_bitmap.is_some() {
                self.prev_bitmap = self.cached_bitmap.take();
            } else if thumb_id == 0 {
                self.prev_bitmap = None;
            }
            self.cached_accent = None;
            if let Some(raw) = bytes {
                if let Some((bmp, accent)) = self.decode_wic_bitmap_and_accent(raw) {
                    self.cached_bitmap = Some(bmp);
                    self.cached_accent = Some(accent);
                }
            }
        }
        (self.cached_bitmap.clone(), self.cached_accent)
    }

    pub fn prev_album_art(&self) -> Option<ID2D1Bitmap> {
        self.prev_bitmap.clone()
    }

    fn decode_wic_bitmap_and_accent(
        &self,
        bytes: &[u8],
    ) -> Option<(ID2D1Bitmap, (f32, f32, f32))> {
        unsafe {
            let stream = self.wic_factory.CreateStream().ok()?;
            stream.InitializeFromMemory(bytes).ok()?;
            let decoder = self
                .wic_factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let mut src_w = 0u32;
            let mut src_h = 0u32;
            let source: IWICBitmapSource = if frame.GetSize(&mut src_w, &mut src_h).is_ok()
                && src_w.max(src_h) > 160
            {
                let longest = src_w.max(src_h);
                let tw = (src_w * 160 / longest).max(1);
                let th = (src_h * 160 / longest).max(1);
                if let Ok(scaler) = self.wic_factory.CreateBitmapScaler() {
                    if scaler
                        .Initialize(&frame, tw, th, WICBitmapInterpolationModeFant)
                        .is_ok()
                    {
                        scaler.cast().ok()?
                    } else {
                        frame.cast().ok()?
                    }
                } else {
                    frame.cast().ok()?
                }
            } else {
                frame.cast().ok()?
            };
            let conv = self.wic_factory.CreateFormatConverter().ok()?;
            conv.Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeMedianCut,
            )
            .ok()?;

            let mut w = 0u32;
            let mut h = 0u32;
            conv.GetSize(&mut w, &mut h).ok()?;
            let accent = if w > 0 && h > 0 && w <= 2048 && h <= 2048 {
                let stride = w * 4;
                let mut pixels = vec![0u8; (stride * h) as usize];
                let src: IWICBitmapSource = conv.cast().ok()?;
                if src.CopyPixels(std::ptr::null(), stride, &mut pixels).is_ok() {
                    extract_dominant_accent(&pixels, w, h)
                } else {
                    (0.22, 0.74, 0.97)
                }
            } else {
                (0.22, 0.74, 0.97)
            };

            let bmp = self.rt.CreateBitmapFromWicBitmap(&conv, None).ok()?;
            Some((bmp, accent))
        }
    }

    pub fn begin_frame(&mut self, phys_w: i32, phys_h: i32, dpi_scale: f64) -> bool {
        self.defer_meter = false;
        self.pending_meter.set(None);
        self.meter_drawn.set(false);
        self.meter_patch = None;
        let w = phys_w.max(1);
        let h = phys_h.max(1);
        if !self.ensure_surface(w, h) {
            return false;
        }
        let rect = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        unsafe {
            if self.rt.BindDC(self.mem_dc, &rect).is_err() {
                return false;
            }
            let dpi = (dpi_scale * 96.0) as f32;
            self.rt.SetDpi(dpi, dpi);
            self.rt.SetTransform(&IDENTITY_MATRIX);
            self.rt.BeginDraw();
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
        }
        true
    }

    pub fn cache_compact_meter(&mut self) {
        self.defer_meter = !self.meter_patch_failed;
    }

    pub fn draw_playback_meter(&self, meter: PlaybackMeter, phase: f32) {
        self.meter_drawn.set(true);
        if self.defer_meter && self.pending_meter.get().is_none() {
            self.pending_meter.set(Some((meter, phase)));
        } else {
            meter.paint(self, phase, 0.0, 0.0);
        }
    }

    pub fn has_playback_meter(&self) -> bool {
        self.meter_drawn.get()
    }

    pub fn end_and_present(&mut self, hwnd: HWND, x: i32, y: i32, phys_w: i32, phys_h: i32, scale: f32) {
        let w = phys_w.max(1);
        let h = phys_h.max(1);
        unsafe {
            if self.rt.EndDraw(None, None).is_err() {
                self.recreate_target();
                return;
            }
            if let Some((meter, phase)) = self.pending_meter.take() {
                self.meter_patch = self.capture_meter_patch(meter, scale);
                if !self.meter_patch.as_ref().is_some_and(|patch| {
                    self.rt.BindDC(self.mem_dc, &patch.pixels).is_ok() && self.paint_meter_patch(patch, phase)
                }) {
                    self.meter_patch = None;
                    self.meter_patch_failed = true;
                }
            }
            let pt_dst = POINT { x, y };
            let size = SIZE { cx: w, cy: h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pt_dst),
                Some(&size),
                Some(self.mem_dc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    fn capture_meter_patch(&self, meter: PlaybackMeter, scale: f32) -> Option<MeterPatch> {
        if self.buf_bits.is_null() || scale <= 0.0 {
            return None;
        }
        let Rect { x, y, w, h } = meter.area;
        let pixels = RECT {
            left: ((x * scale).floor() as i32 - 1).max(0),
            top: ((y * scale).floor() as i32 - 1).max(0),
            right: (((x + w) * scale).ceil() as i32 + 1).min(self.buf_w),
            bottom: (((y + h) * scale).ceil() as i32 + 1).min(self.buf_h),
        };
        if pixels.right <= pixels.left || pixels.bottom <= pixels.top {
            return None;
        }
        let pitch = self.buf_w as usize * 4;
        let width = (pixels.right - pixels.left) as usize;
        let height = (pixels.bottom - pixels.top) as usize;
        let mut packed = Vec::with_capacity(width * height * 4);
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: scale * 96.0,
            dpiY: scale * 96.0,
        };
        // SAFETY: The DIB is top-down, and the rectangle is bounded by its live allocation.
        let background = unsafe {
            let _ = GdiFlush();
            for y in pixels.top as usize..pixels.bottom as usize {
                let row = self.buf_bits.add(y * pitch + pixels.left as usize * 4);
                packed.extend_from_slice(std::slice::from_raw_parts(row, width * 4));
            }
            self.rt.CreateBitmap(
                D2D_SIZE_U { width: width as u32, height: height as u32 },
                Some(packed.as_ptr().cast()),
                (width * 4) as u32, &properties,
            )
        }.ok()?;
        Some(MeterPatch { meter, pixels, background, scale })
    }

    fn paint_meter_patch(&self, patch: &MeterPatch, phase: f32) -> bool {
        let MeterPatch { pixels, background, scale, meter } = patch;
        unsafe {
            self.rt.SetTransform(&IDENTITY_MATRIX);
            self.rt.BeginDraw();
            self.rt.Clear(Some(&D2D1_COLOR_F::default()));
            self.rt.DrawBitmap(background, None, 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
            meter.paint(self, phase, pixels.left as f32 / scale, pixels.top as f32 / scale);
            self.rt.EndDraw(None, None).is_ok()
        }
    }

    pub fn present_meter_frame(&mut self, hwnd: HWND, phase: f32) -> bool {
        let Some(patch) = self.meter_patch.as_ref() else { return false };
        if !self.paint_meter_patch(patch, phase) {
            self.meter_patch_failed = true;
            return false;
        }
        let size = SIZE { cx: self.buf_w, cy: self.buf_h };
        let origin = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindowIndirect(hwnd, &UPDATELAYEREDWINDOWINFO {
                cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                psize: &size, hdcSrc: self.mem_dc, pptSrc: &origin, pblend: &blend,
                dwFlags: UPDATE_LAYERED_WINDOW_FLAGS(ULW_ALPHA.0 | ULW_EX_NORESIZE.0),
                prcDirty: &patch.pixels,
                ..Default::default()
            }).as_bool()
        }
    }

    pub fn end_and_copy_to(&mut self, dc: HDC, width: i32, height: i32) {
        unsafe {
            if self.rt.EndDraw(None, None).is_err() {
                self.recreate_target();
            } else {
                let _ = BitBlt(dc, 0, 0, width, height, Some(self.mem_dc), 0, 0, SRCCOPY);
            }
        }
    }

    fn recreate_target(&mut self) {
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        unsafe {
            if let Ok(rt) = self.d2d_factory.CreateDCRenderTarget(&rt_props) {
                if let Ok(brush) = rt.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None) {
                    self.rt = rt;
                    self.brush = brush;
                    self.cached_bitmap = None;
                    self.prev_bitmap = None;
                    self.cached_thumb_id = 0;
                    self.meter_patch = None;
                    self.meter_patch_failed = false;
                    self.lyric_background.get_mut().take();
                    self.panel_surface.get_mut().take();
                    self.file_previews.get_mut().clear();
                    self.app_icons.get_mut().clear();
                    self.discord_avatars.get_mut().clear();
                    *self.brand_icon.get_mut() = None;
                }
            }
        }
    }

    pub fn draw_discord_avatar(&self, speaker: &crate::discord_voice::Speaker, area: Rect, alpha: f32) -> bool {
        let Some(bytes) = speaker.avatar.as_deref() else { return false };
        let mut cache = self.discord_avatars.borrow_mut();
        if cache.len() >= 64 && !cache.contains_key(&speaker.avatar_path) {
            cache.clear();
        }
        let bitmap = cache.entry(speaker.avatar_path.clone()).or_insert_with(|| {
            self.decode_wic_bitmap_and_accent(bytes).map(|(bitmap, _)| bitmap)
        });
        let Some(bitmap) = bitmap else { return false };
        self.draw_rounded_bitmap(bitmap, area.x, area.y, area.w, area.h, area.w * 0.5, alpha);
        true
    }

    pub fn draw_file_preview(&self, path: &str, area: Rect, alpha: f32) -> bool {
        let mut cache = self.file_previews.borrow_mut();
        if cache.len() >= 32 && !cache.contains_key(path) {
            cache.clear();
        }
        let bitmap = cache.entry(path.to_owned()).or_insert_with(|| self.load_file_preview(path));
        let Some(bitmap) = bitmap else { return false };
        let size = unsafe { bitmap.GetSize() };
        if size.width <= 0.0 || size.height <= 0.0 { return false; }
        let scale = (area.w / size.width).min(area.h / size.height);
        let (w, h) = (size.width * scale, size.height * scale);
        self.draw_rounded_bitmap(bitmap, area.x + (area.w - w) * 0.5, area.y + (area.h - h) * 0.5, w, h, 2.0, alpha);
        true
    }

    pub fn draw_app_icon_any(&self, candidates: &[&str], area: Rect, alpha: f32) -> bool {
        candidates.iter().any(|src| self.draw_app_icon(src, area, alpha))
    }

    pub fn draw_app_icon(&self, source: &str, area: Rect, alpha: f32) -> bool {
        let trimmed = source.trim().trim_matches('"');
        if trimmed.is_empty() {
            return false;
        }
        let mut cache = self.app_icons.borrow_mut();
        if cache.len() >= 32 && !cache.contains_key(trimmed) {
            cache.clear();
        }
        let bitmap = cache
            .entry(trimmed.to_owned())
            .or_insert_with(|| self.load_app_icon(trimmed));
        let Some(bitmap) = bitmap else {
            return false;
        };
        let size = unsafe { bitmap.GetSize() };
        if size.width <= 0.0 || size.height <= 0.0 {
            return false;
        }
        let scale = (area.w / size.width).min(area.h / size.height);
        let (w, h) = (size.width * scale, size.height * scale);
        self.draw_rounded_bitmap(
            bitmap,
            area.x + (area.w - w) * 0.5,
            area.y + (area.h - h) * 0.5,
            w,
            h,
            (w * 0.22).min(6.0),
            alpha,
        );
        true
    }

    fn load_app_icon(&self, source: &str) -> Option<ID2D1Bitmap> {
        let expand_prefix = |prefix: &str, base: Option<std::path::PathBuf>| -> Option<String> {
            let rest = source.strip_prefix(prefix)?;
            let dir = base?;
            let rel = rest.trim_start_matches(['\\', '/']);
            Some(dir.join(rel).to_string_lossy().into_owned())
        };
        let resolved = if source.starts_with("%LOCALAPPDATA%") {
            expand_prefix("%LOCALAPPDATA%", dirs::data_local_dir())?
        } else if source.starts_with("%APPDATA%") {
            expand_prefix("%APPDATA%", dirs::config_dir())?
        } else if source.starts_with("%PROGRAMDATA%") {
            expand_prefix(
                "%PROGRAMDATA%",
                std::env::var("PROGRAMDATA").ok().map(std::path::PathBuf::from),
            )?
        } else {
            source.to_owned()
        };
        let lower = resolved.to_ascii_lowercase();
        if !lower.starts_with("shell:")
            && (lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("mailto:")
                || lower.starts_with("ms-"))
        {
            return None;
        }
        if !lower.starts_with("shell:") && !Path::new(&resolved).exists() {
            return None;
        }

        let to_bitmap = |src: &IWICBitmapSource| unsafe {
            let converter = self.wic_factory.CreateFormatConverter().ok()?;
            converter
                .Initialize(
                    src,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeMedianCut,
                )
                .ok()?;
            self.rt.CreateBitmapFromWicBitmap(&converter, None).ok()
        };

        let wide: Vec<u16> = resolved.encode_utf16().chain([0]).collect();
        if let Ok(factory) = unsafe {
            SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(PCWSTR(wide.as_ptr()), None)
        } {
            if let Ok(handle) = unsafe {
                factory.GetImage(IconSize { cx: 64, cy: 64 }, SIIGBF_BIGGERSIZEOK | SIIGBF_ICONONLY)
            } {
                let bitmap = unsafe {
                    self.wic_factory
                        .CreateBitmapFromHBITMAP(handle, Default::default(), WICBitmapUseAlpha)
                };
                let _ = unsafe { DeleteObject(handle.into()) };
                if let Some(preview) = bitmap.ok().and_then(|image| to_bitmap(&image)) {
                    return Some(preview);
                }
            }
        }

        if !lower.starts_with("shell:") {
            let mut info = SHFILEINFOW::default();
            unsafe {
                if SHGetFileInfoW(
                    PCWSTR(wide.as_ptr()),
                    FILE_ATTRIBUTE_NORMAL,
                    Some(&mut info),
                    size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_LARGEICON,
                ) != 0
                    && !info.hIcon.is_invalid()
                {
                    let image = self.wic_factory.CreateBitmapFromHICON(info.hIcon);
                    let _ = DestroyIcon(info.hIcon);
                    return image.ok().and_then(|img| to_bitmap(&img));
                }
            }
        }
        None
    }

    pub fn draw_brand_icon(&self, area: Rect, alpha: f32) {
        let mut slot = self.brand_icon.borrow_mut();
        if slot.is_none() {
            const SZ: u32 = 64;
            let rgba = crate::app_icon::render_icon_rgba(SZ);
            let mut pbgra = vec![0u8; rgba.len()];
            for i in 0..(SZ * SZ) as usize {
                let s = i * 4;
                let a = rgba[s + 3] as u32;
                pbgra[s] = ((rgba[s + 2] as u32 * a + 127) / 255) as u8;
                pbgra[s + 1] = ((rgba[s + 1] as u32 * a + 127) / 255) as u8;
                pbgra[s + 2] = ((rgba[s] as u32 * a + 127) / 255) as u8;
                pbgra[s + 3] = rgba[s + 3];
            }
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            unsafe {
                *slot = self
                    .rt
                    .CreateBitmap(
                        D2D_SIZE_U { width: SZ, height: SZ },
                        Some(pbgra.as_ptr().cast()),
                        SZ * 4,
                        &props,
                    )
                    .ok();
            }
        }
        if let Some(bmp) = slot.as_ref() {
            self.draw_rounded_bitmap(bmp, area.x, area.y, area.w, area.h, area.w * 0.22, alpha);
        }
    }

    fn load_file_preview(&self, path: &str) -> Option<ID2D1Bitmap> {
        let file = Path::new(path);
        let root: Vec<_> = file.ancestors().last()?.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
        let local = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == 3 }; // DRIVE_FIXED
        let to_bitmap = |source: &IWICBitmapSource| unsafe {
            let converter = self.wic_factory.CreateFormatConverter().ok()?;
            converter.Initialize(source, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone,
                None, 0.0, WICBitmapPaletteTypeMedianCut).ok()?;
            self.rt.CreateBitmapFromWicBitmap(&converter, None).ok()
        };
        if local {
            let wide: Vec<_> = path.encode_utf16().chain([0]).collect();
            if let Ok(factory) = unsafe { SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(PCWSTR(wide.as_ptr()), None) } {
                if let Ok(handle) = unsafe { factory.GetImage(IconSize { cx: 64, cy: 64 }, SIIGBF_INCACHEONLY | SIIGBF_THUMBNAILONLY) } {
                    let bitmap = unsafe { self.wic_factory.CreateBitmapFromHBITMAP(handle, Default::default(), WICBitmapUseAlpha) };
                    let _ = unsafe { DeleteObject(handle.into()) };
                    if let Some(preview) = bitmap.ok().and_then(|image| to_bitmap(&image)) {
                        return Some(preview);
                    }
                }
            }
            if let Some(preview) = self.decode_file_thumbnail(file, PCWSTR(wide.as_ptr()))
                .and_then(|image| to_bitmap(&image))
            {
                return Some(preview);
            }
        }
        let attributes = if local && file.is_dir() { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
        let icon_name = file.extension().map_or_else(|| "file".to_owned(), |extension| format!("file.{}", extension.to_string_lossy()));
        let wide: Vec<_> = icon_name.encode_utf16().chain([0]).collect();
        let mut info = SHFILEINFOW::default();
        unsafe {
            if SHGetFileInfoW(PCWSTR(wide.as_ptr()), attributes, Some(&mut info), size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_USEFILEATTRIBUTES) == 0 || info.hIcon.is_invalid() {
                return None;
            }
            let image = self.wic_factory.CreateBitmapFromHICON(info.hIcon);
            let _ = DestroyIcon(info.hIcon);
            let image = image.ok()?;
            to_bitmap(&image)
        }
    }

    fn decode_file_thumbnail(&self, path: &Path, wide: PCWSTR) -> Option<IWICBitmapSource> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp") {
            return None;
        }
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 16 * 1024 * 1024
            || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        {
            return None;
        }
        unsafe {
            let decoder = self.wic_factory.CreateDecoderFromFilename(
                wide, None, GENERIC_READ, WICDecodeMetadataCacheOnDemand,
            ).ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let (mut width, mut height) = (0, 0);
            frame.GetSize(&mut width, &mut height).ok()?;
            let longest = width.max(height);
            if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 24_000_000 {
                return None;
            }
            if longest <= 64 {
                return frame.cast().ok();
            }
            let scaler = self.wic_factory.CreateBitmapScaler().ok()?;
            scaler.Initialize(&frame, (width * 64 / longest).max(1),
                (height * 64 / longest).max(1), WICBitmapInterpolationModeFant).ok()?;
            scaler.cast().ok()
        }
    }

    fn ensure_surface(&mut self, w: i32, h: i32) -> bool {
        if self.buf_w == w && self.buf_h == h && !self.hbitmap.is_invalid() {
            return true;
        }
        unsafe {
            if !self.old_obj.is_invalid() && !self.mem_dc.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
                self.old_obj = HGDIOBJ::default();
            }
            if !self.hbitmap.is_invalid() {
                let _ = DeleteObject(self.hbitmap.into());
                self.hbitmap = HBITMAP::default();
            }
            self.buf_bits = std::ptr::null();

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(self.mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                return false;
            };
            self.hbitmap = bmp;
            self.old_obj = SelectObject(self.mem_dc, bmp.into());
            self.buf_w = w;
            self.buf_h = h;
            self.buf_bits = bits.cast();
            true
        }
    }

    // ==================== PRIMITIVES ====================

    pub fn fill_rounded_rect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, color: D2D1_COLOR_F) {
        if color.a <= 0.001 || w <= 0.0 || h <= 0.0 {
            return;
        }
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            self.brush.SetColor(&color);
            self.rt.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    pub fn stroke_rounded_rect(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        color: D2D1_COLOR_F,
        stroke_w: f32,
    ) {
        if color.a <= 0.001 || w <= 0.0 || h <= 0.0 {
            return;
        }
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            self.brush.SetColor(&color);
            self.rt.DrawRoundedRectangle(&rr, &self.brush, stroke_w, None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_taskbar_panel(
        &self,
        area: Rect,
        radius: f32,
        seam: f32,
        attachment: f32,
        span_0: f32,
        span_1: f32,
        stops: [D2D1_COLOR_F; TASKBAR_STOP_COUNT],
        border: D2D1_COLOR_F,
        opacity: f32,
        is_light: bool,
        seam_edge: PanelSeamEdge,
    ) {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.005 || area.w <= 0.0 || area.h <= 0.0 {
            return;
        }

        let settled = (attachment <= 0.001 || attachment >= 0.999) && opacity >= 0.999;
        if settled {
            let (mut dpi_x, mut dpi_y) = (96.0_f32, 96.0_f32);
            unsafe {
                self.rt.GetDpi(&mut dpi_x, &mut dpi_y);
            }
            let key = PanelSurfaceKey::new(
                area, radius, seam, attachment, span_0, span_1, stops, border, opacity,
                is_light, seam_edge, dpi_x, dpi_y,
            );
            let mut cache = self.panel_surface.borrow_mut();
            if cache.as_ref().is_none_or(|c| c.key != key) {
                *cache = self.build_cached_panel_surface(
                    key, area, radius, seam, attachment, span_0, span_1, stops, border, opacity,
                    is_light, seam_edge, dpi_x, dpi_y,
                );
            }
            if let Some(cached) = cache.as_ref() {
                let dst = D2D_RECT_F {
                    left: cached.origin_x,
                    top: cached.origin_y,
                    right: cached.origin_x + cached.w,
                    bottom: cached.origin_y + cached.h,
                };
                unsafe {
                    self.rt.DrawBitmap(
                        &cached.bitmap,
                        Some(&dst),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        None,
                    );
                }
                return;
            }
        }

        self.draw_taskbar_panel_to(
            &self.rt,
            &self.brush,
            area,
            radius,
            seam,
            attachment,
            span_0,
            span_1,
            stops,
            border,
            opacity,
            is_light,
            seam_edge,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn build_cached_panel_surface(
        &self,
        key: PanelSurfaceKey,
        area: Rect,
        radius: f32,
        seam: f32,
        attachment: f32,
        span_0: f32,
        span_1: f32,
        stops: [D2D1_COLOR_F; TASKBAR_STOP_COUNT],
        border: D2D1_COLOR_F,
        opacity: f32,
        is_light: bool,
        seam_edge: PanelSeamEdge,
        dpi_x: f32,
        dpi_y: f32,
    ) -> Option<PanelSurfaceCache> {
        let pad = 16.0_f32;
        let scale_x = (dpi_x / 96.0).max(0.5);
        let scale_y = (dpi_y / 96.0).max(0.5);
        let ox = ((area.x - pad) * scale_x).floor() / scale_x;
        let oy = ((area.y - pad) * scale_y).floor() / scale_y;
        let px_right = ((area.x + area.w + pad) * scale_x).ceil();
        let px_bottom = ((area.y + area.h + pad) * scale_y).ceil();
        let px_left = (ox * scale_x).round();
        let px_top = (oy * scale_y).round();
        let phys_w = (px_right - px_left).max(1.0) as u32;
        let phys_h = (px_bottom - px_top).max(1.0) as u32;
        let bw = phys_w as f32 / scale_x;
        let bh = phys_h as f32 / scale_y;

        unsafe {
            let compat = self.rt.CreateCompatibleRenderTarget(
                Some(&D2D_SIZE_F { width: bw, height: bh }),
                Some(&D2D_SIZE_U { width: phys_w, height: phys_h }),
                None,
                D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE,
            ).ok()?;
            let stroke_brush = compat.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None).ok()?;
            let compat_rt: &ID2D1RenderTarget = &compat;
            compat_rt.SetTransform(&IDENTITY_MATRIX);
            compat_rt.BeginDraw();
            compat_rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));

            let is_horizontal_seam = matches!(seam_edge, PanelSeamEdge::Left | PanelSeamEdge::Right);
            let local_area = Rect::new(area.x - ox, area.y - oy, area.w, area.h);
            let (local_seam, local_span_0, local_span_1) = if is_horizontal_seam {
                (seam - ox, span_0 - oy, span_1 - oy)
            } else {
                (seam - oy, span_0 - ox, span_1 - ox)
            };

            self.draw_taskbar_panel_to(
                compat_rt,
                &stroke_brush,
                local_area,
                radius,
                local_seam,
                attachment,
                local_span_0,
                local_span_1,
                stops,
                border,
                opacity,
                is_light,
                seam_edge,
            );
            if compat_rt.EndDraw(None, None).is_err() {
                return None;
            }
            let bitmap = compat.GetBitmap().ok()?;
            Some(PanelSurfaceCache {
                key,
                origin_x: ox,
                origin_y: oy,
                w: bw,
                h: bh,
                bitmap,
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_taskbar_panel_to(
        &self,
        rt: &ID2D1RenderTarget,
        stroke_brush: &ID2D1SolidColorBrush,
        area: Rect,
        radius: f32,
        seam: f32,
        attachment: f32,
        span_0: f32,
        span_1: f32,
        stops: [D2D1_COLOR_F; TASKBAR_STOP_COUNT],
        border: D2D1_COLOR_F,
        opacity: f32,
        is_light: bool,
        seam_edge: PanelSeamEdge,
    ) {
        let g0 = span_0;
        let g1 = span_1.max(span_0 + 1.0);
        let grad_stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: stops[0] },
            D2D1_GRADIENT_STOP { position: 0.25, color: stops[1] },
            D2D1_GRADIENT_STOP { position: 0.50, color: stops[2] },
            D2D1_GRADIENT_STOP { position: 0.75, color: stops[3] },
            D2D1_GRADIENT_STOP { position: 1.0, color: stops[4] },
        ];
        let is_horizontal_seam = matches!(seam_edge, PanelSeamEdge::Left | PanelSeamEdge::Right);
        let grad_props = if is_horizontal_seam {
            D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(area.x, g0),
                endPoint: Vector2::new(area.x, g1),
            }
        } else {
            D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(g0, area.y),
                endPoint: Vector2::new(g1, area.y),
            }
        };

        unsafe {
            let Ok(stop_coll) = rt.CreateGradientStopCollection(
                &grad_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let Ok(surface_brush) = rt.CreateLinearGradientBrush(&grad_props, None, &stop_coll) else {
                return;
            };

            if attachment <= 0.001 {
                surface_brush.SetOpacity(opacity);
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: area.x,
                        top: area.y,
                        right: area.x + area.w,
                        bottom: area.y + area.h,
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                rt.FillRoundedRectangle(&rr, &surface_brush);
                let stroke_color = with_alpha(border, border.a * opacity);
                if stroke_color.a > 0.005 {
                    let r_in = (radius - 0.5).max(1.0);
                    let rr_in = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: area.x + 0.5,
                            top: area.y + 0.5,
                            right: area.x + 0.5 + (area.w - 1.0).max(1.0),
                            bottom: area.y + 0.5 + (area.h - 1.0).max(1.0),
                        },
                        radiusX: r_in,
                        radiusY: r_in,
                    };
                    stroke_brush.SetColor(&stroke_color);
                    rt.DrawRoundedRectangle(&rr_in, stroke_brush, 1.0, None);
                }
                return;
            }

            match seam_edge {
                PanelSeamEdge::Bottom => {
                    self.fill_taskbar_panel_attached(
                        rt,
                        stroke_brush,
                        area,
                        radius,
                        seam,
                        attachment,
                        &surface_brush,
                        border,
                        opacity,
                        is_light,
                    );
                }
                PanelSeamEdge::Top => {
                    let eff_seam = (2.0 * area.y + area.h - seam).clamp(area.y, area.y + area.h);
                    with_rt_transform(rt, 1.0, -1.0, 0.0, area.y + area.h * 0.5, || {
                        self.fill_taskbar_panel_attached(
                            rt,
                            stroke_brush,
                            area,
                            radius,
                            eff_seam,
                            attachment,
                            &surface_brush,
                            border,
                            opacity,
                            is_light,
                        );
                    });
                }
                PanelSeamEdge::Right => {
                    self.fill_taskbar_panel_attached_right(
                        rt,
                        stroke_brush,
                        area,
                        radius,
                        seam,
                        attachment,
                        &surface_brush,
                        border,
                        opacity,
                        is_light,
                    );
                }
                PanelSeamEdge::Left => {
                    let eff_seam = (2.0 * area.x + area.w - seam).clamp(area.x, area.x + area.w);
                    with_rt_transform(rt, -1.0, 1.0, area.x + area.w * 0.5, 0.0, || {
                        self.fill_taskbar_panel_attached_right(
                            rt,
                            stroke_brush,
                            area,
                            radius,
                            eff_seam,
                            attachment,
                            &surface_brush,
                            border,
                            opacity,
                            is_light,
                        );
                    });
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_taskbar_panel_attached(
        &self,
        rt: &ID2D1RenderTarget,
        stroke_brush: &ID2D1SolidColorBrush,
        area: Rect,
        radius: f32,
        seam: f32,
        attachment: f32,
        horiz_brush: &ID2D1LinearGradientBrush,
        border: D2D1_COLOR_F,
        opacity: f32,
        is_light: bool,
    ) {
        unsafe {
            let left = area.x;
            let right = area.x + area.w;
            let base = area.y + area.h;
            let join = (seam + 1.0 * attachment).min(base);
            let shoulder = radius * (1.0 - attachment) - 11.0 * attachment;
            let curve_start = (join - shoulder.abs()).max(area.y + radius);
            let arc = |x, y| D2D1_ARC_SEGMENT {
                point: Vector2::new(x, y),
                size: D2D_SIZE_F { width: radius, height: radius },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            };

            let Ok(path) = self.d2d_factory.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(Vector2::new(left + radius, area.y), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(Vector2::new(right - radius, area.y));
            sink.AddArc(&arc(right, area.y + radius));
            sink.AddLine(Vector2::new(right, curve_start));
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: Vector2::new(right, join - (join - curve_start) * 0.38),
                point2: Vector2::new(right - shoulder * 0.40, join),
                point3: Vector2::new(right - shoulder, join),
            });
            sink.AddLine(Vector2::new(right - shoulder, base));
            sink.AddLine(Vector2::new(left + shoulder, base));
            sink.AddLine(Vector2::new(left + shoulder, join));
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: Vector2::new(left + shoulder * 0.40, join),
                point2: Vector2::new(left, join - (join - curve_start) * 0.38),
                point3: Vector2::new(left, curve_start),
            });
            sink.AddLine(Vector2::new(left, area.y + radius));
            sink.AddArc(&arc(left + radius, area.y));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_err() {
                return;
            }

            let tail = (base - seam).max(0.001);
            let position = |y: f32| ((y - area.y) / area.h).clamp(0.0, 1.0);
            let solid_y = (seam + 2.0 * attachment).min(base);
            let mid_y = (solid_y + tail * 0.45).min(base);
            let alpha_stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: rgba(0, 0, 0, opacity) },
                D2D1_GRADIENT_STOP { position: position(solid_y), color: rgba(0, 0, 0, opacity) },
                D2D1_GRADIENT_STOP {
                    position: position(mid_y),
                    color: rgba(0, 0, 0, opacity * (1.0 - attachment * 0.62)),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: rgba(0, 0, 0, opacity * (1.0 - attachment)),
                },
            ];
            let alpha_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(left, area.y),
                endPoint: Vector2::new(left, base),
            };
            let Ok(alpha_stop_coll) = rt.CreateGradientStopCollection(
                &alpha_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let Ok(alpha_brush) = rt.CreateLinearGradientBrush(&alpha_props, None, &alpha_stop_coll) else {
                return;
            };
            let Ok(opacity_brush) = alpha_brush.cast::<ID2D1Brush>() else {
                return;
            };
            let Ok(layer) = rt.CreateLayer(None) else {
                return;
            };
            let pad = shoulder.abs().max(2.0) + 2.0;
            let mut layer_params = D2D1_LAYER_PARAMETERS {
                contentBounds: D2D_RECT_F {
                    left: left - pad,
                    top: area.y - 2.0,
                    right: right + pad,
                    bottom: base + 2.0,
                },
                geometricMask: ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(Some(opacity_brush)),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };

            rt.PushLayer(&layer_params, Some(&layer));
            rt.FillGeometry(&path, horiz_brush, None);

            let sheen_alpha = if is_light { 0.06 } else { 0.03 };
            let sheen_stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: rgba(255, 255, 255, sheen_alpha) },
                D2D1_GRADIENT_STOP {
                    position: position(seam.max(area.y + 1.0)),
                    color: rgba(255, 255, 255, 0.0),
                },
            ];
            if let Ok(sheen_coll) = rt.CreateGradientStopCollection(
                &sheen_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(sheen_brush) = rt.CreateLinearGradientBrush(&alpha_props, None, &sheen_coll) {
                    rt.FillGeometry(&path, &sheen_brush, None);
                }
            }

            rt.PopLayer();
            ManuallyDrop::drop(&mut layer_params.opacityBrush);

            let stroke_color = with_alpha(border, border.a * opacity * attachment);
            if stroke_color.a > 0.005 {
                let r_in = (radius - 0.5).max(1.0);
                let arc_in = |x, y| D2D1_ARC_SEGMENT {
                    point: Vector2::new(x, y),
                    size: D2D_SIZE_F { width: r_in, height: r_in },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                };
                if let Ok(contour) = self.d2d_factory.CreatePathGeometry() {
                    if let Ok(csink) = contour.Open() {
                        let join_in = (join - 0.5).max(area.y + 0.5);
                        csink.BeginFigure(Vector2::new(left + shoulder, join_in), D2D1_FIGURE_BEGIN_HOLLOW);
                        csink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: Vector2::new(left + shoulder * 0.40, join_in),
                            point2: Vector2::new(left + 0.5, join - (join - curve_start) * 0.38),
                            point3: Vector2::new(left + 0.5, curve_start),
                        });
                        csink.AddLine(Vector2::new(left + 0.5, area.y + radius));
                        csink.AddArc(&arc_in(left + radius, area.y + 0.5));
                        csink.AddLine(Vector2::new(right - radius, area.y + 0.5));
                        csink.AddArc(&arc_in(right - 0.5, area.y + radius));
                        csink.AddLine(Vector2::new(right - 0.5, curve_start));
                        csink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: Vector2::new(right - 0.5, join - (join - curve_start) * 0.38),
                            point2: Vector2::new(right - shoulder * 0.40, join_in),
                            point3: Vector2::new(right - shoulder, join_in),
                        });
                        csink.EndFigure(D2D1_FIGURE_END_OPEN);
                        if csink.Close().is_ok() {
                            stroke_brush.SetColor(&stroke_color);
                            rt.DrawGeometry(&contour, stroke_brush, 1.0, None);
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_taskbar_panel_attached_right(
        &self,
        rt: &ID2D1RenderTarget,
        stroke_brush: &ID2D1SolidColorBrush,
        area: Rect,
        radius: f32,
        seam: f32,
        attachment: f32,
        surface_brush: &ID2D1LinearGradientBrush,
        border: D2D1_COLOR_F,
        opacity: f32,
        is_light: bool,
    ) {
        unsafe {
            let left = area.x;
            let top = area.y;
            let bottom = area.y + area.h;
            let base = area.x + area.w;
            let join = (seam + 1.0 * attachment).min(base);
            let shoulder = radius * (1.0 - attachment) - 11.0 * attachment;
            let curve_start = (join - shoulder.abs()).max(left + radius);
            let arc = |x, y| D2D1_ARC_SEGMENT {
                point: Vector2::new(x, y),
                size: D2D_SIZE_F { width: radius, height: radius },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            };

            let Ok(path) = self.d2d_factory.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(Vector2::new(left, top + radius), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddArc(&arc(left + radius, top));
            sink.AddLine(Vector2::new(curve_start, top));
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: Vector2::new(join - (join - curve_start) * 0.38, top),
                point2: Vector2::new(join, top + shoulder * 0.40),
                point3: Vector2::new(join, top + shoulder),
            });
            sink.AddLine(Vector2::new(base, top + shoulder));
            sink.AddLine(Vector2::new(base, bottom - shoulder));
            sink.AddLine(Vector2::new(join, bottom - shoulder));
            sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                point1: Vector2::new(join, bottom - shoulder * 0.40),
                point2: Vector2::new(join - (join - curve_start) * 0.38, bottom),
                point3: Vector2::new(curve_start, bottom),
            });
            sink.AddLine(Vector2::new(left + radius, bottom));
            sink.AddArc(&arc(left, bottom - radius));
            sink.AddLine(Vector2::new(left, top + radius));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_err() {
                return;
            }

            let tail = (base - seam).max(0.001);
            let position = |x: f32| ((x - left) / area.w).clamp(0.0, 1.0);
            let solid_x = (seam + 2.0 * attachment).min(base);
            let mid_x = (solid_x + tail * 0.45).min(base);
            let alpha_stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: rgba(0, 0, 0, opacity) },
                D2D1_GRADIENT_STOP { position: position(solid_x), color: rgba(0, 0, 0, opacity) },
                D2D1_GRADIENT_STOP {
                    position: position(mid_x),
                    color: rgba(0, 0, 0, opacity * (1.0 - attachment * 0.62)),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: rgba(0, 0, 0, opacity * (1.0 - attachment)),
                },
            ];
            let alpha_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(left, top),
                endPoint: Vector2::new(base, top),
            };
            let Ok(alpha_stop_coll) = rt.CreateGradientStopCollection(
                &alpha_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let Ok(alpha_brush) = rt.CreateLinearGradientBrush(&alpha_props, None, &alpha_stop_coll) else {
                return;
            };
            let Ok(opacity_brush) = alpha_brush.cast::<ID2D1Brush>() else {
                return;
            };
            let Ok(layer) = rt.CreateLayer(None) else {
                return;
            };
            let pad = shoulder.abs().max(2.0) + 2.0;
            let mut layer_params = D2D1_LAYER_PARAMETERS {
                contentBounds: D2D_RECT_F {
                    left: left - 2.0,
                    top: top - pad,
                    right: base + 2.0,
                    bottom: bottom + pad,
                },
                geometricMask: ManuallyDrop::new(None),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(Some(opacity_brush)),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };

            rt.PushLayer(&layer_params, Some(&layer));
            rt.FillGeometry(&path, surface_brush, None);

            let sheen_alpha = if is_light { 0.06 } else { 0.03 };
            let sheen_stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: rgba(255, 255, 255, sheen_alpha) },
                D2D1_GRADIENT_STOP {
                    position: position(seam.max(left + 1.0)),
                    color: rgba(255, 255, 255, 0.0),
                },
            ];
            if let Ok(sheen_coll) = rt.CreateGradientStopCollection(
                &sheen_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(sheen_brush) = rt.CreateLinearGradientBrush(&alpha_props, None, &sheen_coll) {
                    rt.FillGeometry(&path, &sheen_brush, None);
                }
            }

            rt.PopLayer();
            ManuallyDrop::drop(&mut layer_params.opacityBrush);

            let stroke_color = with_alpha(border, border.a * opacity * attachment);
            if stroke_color.a > 0.005 {
                let r_in = (radius - 0.5).max(1.0);
                let arc_in = |x, y| D2D1_ARC_SEGMENT {
                    point: Vector2::new(x, y),
                    size: D2D_SIZE_F { width: r_in, height: r_in },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                };
                if let Ok(contour) = self.d2d_factory.CreatePathGeometry() {
                    if let Ok(csink) = contour.Open() {
                        let join_in = (join - 0.5).max(left + 0.5);
                        csink.BeginFigure(Vector2::new(join_in, bottom - shoulder), D2D1_FIGURE_BEGIN_HOLLOW);
                        csink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: Vector2::new(join_in, bottom - shoulder * 0.40),
                            point2: Vector2::new(join - (join - curve_start) * 0.38, bottom - 0.5),
                            point3: Vector2::new(curve_start, bottom - 0.5),
                        });
                        csink.AddLine(Vector2::new(left + radius, bottom - 0.5));
                        csink.AddArc(&arc_in(left + 0.5, bottom - radius));
                        csink.AddLine(Vector2::new(left + 0.5, top + radius));
                        csink.AddArc(&arc_in(left + radius, top + 0.5));
                        csink.AddLine(Vector2::new(curve_start, top + 0.5));
                        csink.AddBezier(&D2D1_BEZIER_SEGMENT {
                            point1: Vector2::new(join - (join - curve_start) * 0.38, top + 0.5),
                            point2: Vector2::new(join_in, top + shoulder * 0.40),
                            point3: Vector2::new(join_in, top + shoulder),
                        });
                        csink.EndFigure(D2D1_FIGURE_END_OPEN);
                        if csink.Close().is_ok() {
                            stroke_brush.SetColor(&stroke_color);
                            rt.DrawGeometry(&contour, stroke_brush, 1.0, None);
                        }
                    }
                }
            }
        }
    }

    pub fn draw_rounded_bitmap(
        &self,
        bmp: &ID2D1Bitmap,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        opacity: f32,
    ) {
        if opacity <= 0.01 || w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let bmp_size = bmp.GetSize();
            if bmp_size.width <= 0.0 || bmp_size.height <= 0.0 {
                return;
            }
            let props = D2D1_BITMAP_BRUSH_PROPERTIES {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            };
            if let Ok(brush) = self.rt.CreateBitmapBrush(bmp, Some(&props), None) {
                brush.SetOpacity(opacity.clamp(0.0, 1.0));
                let mat = centered_cover((bmp_size.width, bmp_size.height), (x, y, w, h));
                brush.SetTransform(&mat);
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: x,
                        top: y,
                        right: x + w,
                        bottom: y + h,
                    },
                    radiusX: r,
                    radiusY: r,
                };
                self.rt.FillRoundedRectangle(&rr, &brush);
            }
        }
    }

    fn make_lyric_background(&self, tint: [f32; 3]) -> windows::core::Result<LyricBackground> {
        let [r, g, b] = tint;
        let base_color = rgba(20, 16, 28, 1.0);
        let brightness = r * 0.213 + g * 0.715 + b * 0.072;
        let shade = 0.46 / brightness.max(0.46);
        let ink = D2D1_COLOR_F { r: r * shade, g: g * shade, b: b * shade, a: 1.0 };
        let violet = lerp_color(ink, rgba(105, 45, 125, 1.0), 0.35);

        unsafe {
            let stops = self.rt.CreateGradientStopCollection(&[
                D2D1_GRADIENT_STOP { position: 0.0, color: lerp_color(base_color, ink, 0.21) },
                D2D1_GRADIENT_STOP { position: 1.0, color: base_color },
            ], D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let base = self.rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2::new(0.0, 0.0), endPoint: Vector2::new(0.0, 1.0),
                }, None, &stops,
            )?;
            let bloom = |color| {
                let stops = self.rt.CreateGradientStopCollection(&[
                    D2D1_GRADIENT_STOP { position: 0.0, color },
                    D2D1_GRADIENT_STOP { position: 0.55, color: with_alpha(color, 0.60) },
                    D2D1_GRADIENT_STOP { position: 1.0, color: with_alpha(color, 0.0) },
                ], D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                self.rt.CreateRadialGradientBrush(&D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: Vector2::new(0.0, 0.0),
                    gradientOriginOffset: Vector2::new(0.0, 0.0),
                    radiusX: 1.0,
                    radiusY: 1.0,
                }, None, &stops)
            };
            Ok(LyricBackground {
                tint, base, blooms: [bloom(with_alpha(ink, 0.78))?, bloom(with_alpha(violet, 0.58))?],
            })
        }
    }

    pub fn draw_lyric_background(&self, area: Rect, tint: D2D1_COLOR_F, phase: f32, alpha: f32) {
        let Rect { x, y, w, h } = area;
        let tint = [tint.r, tint.g, tint.b];
        let mut cached = self.lyric_background.borrow_mut();
        if cached.as_ref().is_none_or(|background| background.tint != tint) {
            *cached = self.make_lyric_background(tint).ok();
        }
        let Some(background) = cached.as_ref() else {
            self.fill_rounded_rect(x, y, w, h, 13.0, rgba(20, 16, 28, alpha));
            return;
        };

        let surface = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h },
            radiusX: 13.0,
            radiusY: 13.0,
        };
        let centers = [(0.36 + phase.sin() * 0.15, 0.09), (0.80 + phase.cos() * 0.10, 0.92)];
        unsafe {
            background.base.SetStartPoint(Vector2::new(x, y));
            background.base.SetEndPoint(Vector2::new(x, y + h));
            background.base.SetOpacity(alpha);
            self.rt.FillRoundedRectangle(&surface, &background.base);
            for ((cx, cy), brush) in centers.into_iter().zip(&background.blooms) {
                brush.SetCenter(Vector2::new(x + w * cx, y + h * cy));
                brush.SetRadiusX(w * 0.78);
                brush.SetRadiusY(h * 1.22);
                brush.SetOpacity(alpha);
                self.rt.FillRoundedRectangle(&surface, brush);
            }
        }
    }

    pub fn draw_line(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        color: D2D1_COLOR_F,
    ) {
        unsafe {
            self.brush.SetColor(&color);
            self.rt.DrawLine(
                Vector2::new(x0, y0),
                Vector2::new(x1, y1),
                &self.brush,
                stroke_w,
                Some(&self.round_stroke),
            );
        }
    }

    pub fn draw_arc(
        &self,
        cx: f32,
        cy: f32,
        radius: f32,
        fraction: f32,
        stroke_w: f32,
        bg_color: D2D1_COLOR_F,
        fg_color: D2D1_COLOR_F,
    ) {
        let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
            point: Vector2::new(cx, cy),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.brush.SetColor(&bg_color);
            self.rt.DrawEllipse(&ellipse, &self.brush, stroke_w, None);

            let f = fraction.clamp(0.0, 1.0);
            if f <= 0.002 {
                return;
            }
            if f >= 0.998 {
                self.brush.SetColor(&fg_color);
                self.rt.DrawEllipse(&ellipse, &self.brush, stroke_w, None);
                return;
            }

            let start_angle = -std::f32::consts::FRAC_PI_2;
            let sweep = f * std::f32::consts::TAU;
            let end_angle = start_angle + sweep;
            let sx = cx + radius * start_angle.cos();
            let sy = cy + radius * start_angle.sin();
            let ex = cx + radius * end_angle.cos();
            let ey = cy + radius * end_angle.sin();

            if let Ok(path) = self.d2d_factory.CreatePathGeometry() {
                if let Ok(sink) = path.Open() {
                    sink.BeginFigure(Vector2::new(sx, sy), D2D1_FIGURE_BEGIN_HOLLOW);
                    let seg = D2D1_ARC_SEGMENT {
                        point: Vector2::new(ex, ey),
                        size: D2D_SIZE_F {
                            width: radius,
                            height: radius,
                        },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                        arcSize: if f > 0.5 {
                            D2D1_ARC_SIZE_LARGE
                        } else {
                            D2D1_ARC_SIZE_SMALL
                        },
                    };
                    sink.AddArc(&seg);
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    if sink.Close().is_ok() {
                        self.brush.SetColor(&fg_color);
                        self.rt.DrawGeometry(
                            &path,
                            &self.brush,
                            stroke_w,
                            Some(&self.round_stroke),
                        );
                    }
                }
            }
        }
    }

    pub fn draw_sparkline(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        values: &[f32],
        stroke_color: D2D1_COLOR_F,
        fill_color: D2D1_COLOR_F,
    ) {
        if values.len() < 2 || w <= 4.0 || h <= 4.0 {
            return;
        }
        let pad_y = 3.0;
        let pts: Vec<Vector2> = values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let px = x + (i as f32 / (values.len() - 1) as f32) * w;
                let py = y + h - pad_y - (v.clamp(0.0, 100.0) / 100.0) * (h - pad_y * 2.0);
                Vector2::new(px, py)
            })
            .collect();

        unsafe {
            // Area path
            if let Ok(area_path) = self.d2d_factory.CreatePathGeometry() {
                if let Ok(sink) = area_path.Open() {
                    sink.BeginFigure(
                        Vector2::new(pts[0].X, y + h),
                        D2D1_FIGURE_BEGIN_FILLED,
                    );
                    sink.AddLine(pts[0]);
                    for i in 1..pts.len() {
                        let mx = (pts[i - 1].X + pts[i].X) * 0.5;
                        sink.AddBezier(&windows::Win32::Graphics::Direct2D::Common::D2D1_BEZIER_SEGMENT {
                            point1: Vector2::new(mx, pts[i - 1].Y),
                            point2: Vector2::new(mx, pts[i].Y),
                            point3: pts[i],
                        });
                    }
                    sink.AddLine(Vector2::new(pts.last().unwrap().X, y + h));
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    if sink.Close().is_ok() {
                        self.brush.SetColor(&fill_color);
                        self.rt.FillGeometry(&area_path, &self.brush, None);
                    }
                }
            }

            // Line path
            if let Ok(line_path) = self.d2d_factory.CreatePathGeometry() {
                if let Ok(sink) = line_path.Open() {
                    sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
                    for i in 1..pts.len() {
                        let mx = (pts[i - 1].X + pts[i].X) * 0.5;
                        sink.AddBezier(&windows::Win32::Graphics::Direct2D::Common::D2D1_BEZIER_SEGMENT {
                            point1: Vector2::new(mx, pts[i - 1].Y),
                            point2: Vector2::new(mx, pts[i].Y),
                            point3: pts[i],
                        });
                    }
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    if sink.Close().is_ok() {
                        self.brush.SetColor(&stroke_color);
                        self.rt.DrawGeometry(
                            &line_path,
                            &self.brush,
                            1.8,
                            Some(&self.round_stroke),
                        );
                    }
                }
            }
        }
    }

    pub fn draw_text(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: D2D1_COLOR_F,
        align: TextAlign,
    ) {
        if text.is_empty() || color.a <= 0.002 || w <= 0.0 || h <= 0.0 {
            return;
        }
        let mut stack_buf = [0u16; 128];
        let mut heap_buf = Vec::new();
        let utf16: &[u16] = {
            let mut n = 0usize;
            let mut iter = text.encode_utf16();
            while let Some(unit) = iter.next() {
                if n < stack_buf.len() {
                    stack_buf[n] = unit;
                    n += 1;
                } else {
                    heap_buf.reserve(text.len());
                    heap_buf.extend_from_slice(&stack_buf);
                    heap_buf.push(unit);
                    heap_buf.extend(iter);
                    break;
                }
            }
            if heap_buf.is_empty() {
                &stack_buf[..n]
            } else {
                &heap_buf
            }
        };
        let rect = D2D_RECT_F {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            let dwrite_align = match align {
                TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            };
            let _ = fmt.SetTextAlignment(dwrite_align);
            self.brush.SetColor(&color);
            self.rt.DrawText(
                utf16,
                fmt,
                &rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    pub fn measure_text_width(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dwrite_factory.CreateTextLayout(&utf16, fmt, 16384.0, 64.0) else {
                return text.chars().count() as f32 * 6.0;
            };
            let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let mut metrics = Default::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                metrics.width
            } else {
                text.chars().count() as f32 * 6.0
            }
        }
    }

    pub fn draw_lyric_line(
        &self,
        text: &str,
        area: Rect,
        format: &IDWriteTextFormat,
        paint: LyricPaint,
    ) {
        if text.is_empty() || area.w <= 1.0 || area.h <= 1.0 {
            return;
        }
        let mut cache = self.lyric_layouts.borrow_mut();
        let key = (format.as_raw() as usize, area.h.to_bits());
        if cache.len() >= 8 && !cache.contains_key(&key) {
            cache.clear();
        }
        let layouts = cache.entry(key).or_default();
        unsafe {
            if !layouts.contains_key(text) {
                if layouts.len() >= 256 {
                    layouts.clear();
                }
                let utf16: Vec<_> = text.encode_utf16().collect();
                let Ok(layout) = self.dwrite_factory.CreateTextLayout(
                    &utf16, format, 16384.0, area.h,
                ) else { return };
                let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
                let mut metrics = Default::default();
                if layout.GetMetrics(&mut metrics).is_err() {
                    return;
                }
                layouts.insert(text.to_owned(), LyricLineLayout {
                    layout, text_len: utf16.len() as u32, width: metrics.width,
                });
            }
            let LyricLineLayout { layout, text_len, width } = &layouts[text];
            let width = *width;
            let edge = paint.sweep.map_or(width + 3.0, |sweep| {
                let caret = |end: u32| {
                    if end == 0 { return 0.0; }
                    let mut x = 0.0;
                    let mut y = 0.0;
                    let mut hit = Default::default();
                    let _ = layout.HitTestTextPosition(end.min(*text_len) - 1, true, &mut x, &mut y, &mut hit);
                    x
                };
                let start = caret(sweep.from);
                let end = caret(sweep.to);
                start + (end - start) * sweep.progress
            });
            let overflow = (width - area.w).max(0.0);
            let pan = if paint.sweep.is_some() {
                (edge - area.w * 0.70).clamp(0.0, overflow)
            } else {
                overflow * paint.pan
            };
            let origin = Vector2::new(area.x - pan, area.y);
            let right = (edge - pan).clamp(0.0, area.w);
            let draw = |x, y, color| {
                self.brush.SetColor(&color);
                self.rt.DrawTextLayout(Vector2::new(x, y), layout, &self.brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            };

            self.push_clip(area.x, area.y, area.w, area.h);
            if paint.sweep.is_some() {
                draw(origin.X, origin.Y, paint.pending);
            }
            if right > 0.0 {
                self.push_clip(area.x, area.y, (right + 2.0).min(area.w), area.h);
                if paint.glow.a > 0.01 {
                    for (dx, dy) in [(-1.5, 0.0), (1.5, 0.0), (0.0, -1.3), (0.0, 1.3), (0.0, 2.3)] {
                        draw(origin.X + dx, origin.Y + dy, paint.glow);
                    }
                }
                self.pop_clip();

                if paint.sweep.is_none() || edge - pan >= area.w + 2.0 || edge >= width - 0.05 {
                    draw(origin.X, origin.Y, paint.ink);
                } else {
                    let stops = [
                        D2D1_GRADIENT_STOP { position: 0.0, color: paint.ink },
                        D2D1_GRADIENT_STOP { position: 1.0, color: with_alpha(paint.ink, 0.0) },
                    ];
                    let fade = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: Vector2::new(area.x + right - 7.0, area.y),
                        endPoint: Vector2::new(area.x + right + 2.0, area.y),
                    };
                    if let Ok(stops) = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) {
                        if let Ok(brush) = self.rt.CreateLinearGradientBrush(&fade, None, &stops) {
                            self.rt.DrawTextLayout(origin, layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                        }
                    }
                }
            }
            self.pop_clip();
        }
    }

    pub fn push_clip(&self, x: f32, y: f32, w: f32, h: f32) {
        let rect = D2D_RECT_F {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            self.rt.PushAxisAlignedClip(
                &rect,
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }
    }

    pub fn pop_clip(&self) {
        unsafe {
            self.rt.PopAxisAlignedClip();
        }
    }

    pub fn with_transform(
        &self,
        sx: f32,
        sy: f32,
        tx: f32,
        ty: f32,
        px: f32,
        py: f32,
        draw: impl FnOnce(&Self),
    ) {
        self.with_flip_transform(sx, sy, 0.0, tx, ty, px, py, draw);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_flip_transform(
        &self,
        sx: f32,
        sy: f32,
        skew_y: f32,
        tx: f32,
        ty: f32,
        px: f32,
        py: f32,
        draw: impl FnOnce(&Self),
    ) {
        if (sx - 1.0).abs() < 0.0005
            && (sy - 1.0).abs() < 0.0005
            && skew_y.abs() < 0.0005
            && tx.abs() < 0.05
            && ty.abs() < 0.05
        {
            draw(self);
            return;
        }
        let local = Matrix3x2 {
            M11: sx,
            M12: skew_y,
            M21: 0.0,
            M22: sy,
            M31: px * (1.0 - sx) + tx,
            M32: -px * skew_y + py * (1.0 - sy) + ty,
        };
        unsafe {
            let mut prev = IDENTITY_MATRIX;
            self.rt.GetTransform(&mut prev);
            let combined = Matrix3x2 {
                M11: local.M11 * prev.M11 + local.M12 * prev.M21,
                M12: local.M11 * prev.M12 + local.M12 * prev.M22,
                M21: local.M21 * prev.M11 + local.M22 * prev.M21,
                M22: local.M21 * prev.M12 + local.M22 * prev.M22,
                M31: local.M31 * prev.M11 + local.M32 * prev.M21 + prev.M31,
                M32: local.M31 * prev.M12 + local.M32 * prev.M22 + prev.M32,
            };
            self.rt.SetTransform(&combined);
            draw(self);
            self.rt.SetTransform(&prev);
        }
    }

    #[cfg(test)]
    pub fn pixel_alpha(&self, x: usize, y: usize) -> u8 {
        use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW};
        let mut bitmap = BITMAP::default();
        let count = unsafe {
            GetObjectW(
                self.hbitmap.into(),
                core::mem::size_of::<BITMAP>() as i32,
                Some((&mut bitmap as *mut BITMAP).cast()),
            )
        };
        assert_ne!(count, 0);
        assert!(!bitmap.bmBits.is_null());
        unsafe {
            *bitmap
                .bmBits
                .cast::<u8>()
                .add(y * bitmap.bmWidthBytes as usize + x * 4 + 3)
        }
    }
}

const IDENTITY_MATRIX: Matrix3x2 = Matrix3x2 {
    M11: 1.0,
    M12: 0.0,
    M21: 0.0,
    M22: 1.0,
    M31: 0.0,
    M32: 0.0,
};

impl Drop for D2dRenderer {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.is_invalid() && !self.mem_dc.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.hbitmap.is_invalid() {
                let _ = DeleteObject(self.hbitmap.into());
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

fn build_text_formats(dw: &IDWriteFactory) -> windows::core::Result<TextFormats> {
    let ui_font = w!("Segoe UI Variable Text");
    let icon_font = w!("Segoe Fluent Icons");
    let locale = w!("en-us");

    let make = |family: PCWSTR, weight, size: f32, center_v: bool| -> windows::core::Result<IDWriteTextFormat> {
        unsafe {
            let fmt = dw.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                locale,
            )?;
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt.SetParagraphAlignment(if center_v {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            if let Ok(ellipsis) = dw.CreateEllipsisTrimmingSign(&fmt) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = fmt.SetTrimming(&trimming, &ellipsis);
            }
            Ok(fmt)
        }
    };

    Ok(TextFormats {
        body_11_5: make(ui_font, DWRITE_FONT_WEIGHT_NORMAL, 11.5, true)?,
        semibold_11_5: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 11.5, true)?,
        semibold_13: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0, true)?,
        bold_15: make(ui_font, DWRITE_FONT_WEIGHT_BOLD, 15.0, true)?,
        bold_21: make(ui_font, DWRITE_FONT_WEIGHT_BOLD, 21.0, true)?,
        lyric_19: make(ui_font, DWRITE_FONT_WEIGHT_BOLD, 19.0, true)?,
        settings_title: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 28.0, true)?,
        settings_body: make(ui_font, DWRITE_FONT_WEIGHT_NORMAL, 13.0, true)?,
        regular_10_5: make(ui_font, DWRITE_FONT_WEIGHT_NORMAL, 10.5, true)?,
        semibold_10_5: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 10.5, true)?,
        regular_9_5: make(ui_font, DWRITE_FONT_WEIGHT_NORMAL, 9.5, true)?,
        semibold_9_5: make(ui_font, DWRITE_FONT_WEIGHT_SEMI_BOLD, 9.5, true)?,
        icon_11: make(icon_font, DWRITE_FONT_WEIGHT_NORMAL, 11.5, true)?,
        icon_13: make(icon_font, DWRITE_FONT_WEIGHT_NORMAL, 13.0, true)?,
        icon_16: make(icon_font, DWRITE_FONT_WEIGHT_NORMAL, 16.0, true)?,
        icon_22: make(icon_font, DWRITE_FONT_WEIGHT_NORMAL, 22.0, true)?,
        file_name: {
            let format = make(ui_font, DWRITE_FONT_WEIGHT_NORMAL, 10.5, false)?;
            unsafe { format.SetWordWrapping(DWRITE_WORD_WRAPPING_CHARACTER)?; }
            format
        },
    })
}

// Uniformly fill the destination and let its rounded mask crop the excess.
fn centered_cover(source: (f32, f32), target: (f32, f32, f32, f32)) -> Matrix3x2 {
    let (source_w, source_h) = source;
    let (x, y, width, height) = target;
    let scale = (width / source_w).max(height / source_h);
    Matrix3x2 {
        M11: scale,
        M12: 0.0,
        M21: 0.0,
        M22: scale,
        M31: x + (width - source_w * scale) / 2.0,
        M32: y + (height - source_h * scale) / 2.0,
    }
}

fn extract_dominant_accent(bgra: &[u8], w: u32, h: u32) -> (f32, f32, f32) {
    let mut hues = [[0.0_f32; 4]; 12];
    let mut neutral = [0.0_f32; 4];
    let mut opaque_count = 0.0_f32;
    let mut colorful_count = 0.0_f32;
    let crop = w.min(h);
    let left = (w - crop) / 2;
    let top = (h - crop) / 2;
    let step = (crop / 24).max(1);
    for y in (top..top + crop).step_by(step as usize) {
        for x in (left..left + crop).step_by(step as usize) {
            let index = ((y * w + x) * 4) as usize;
            let Some(pixel) = bgra.get(index..index + 4) else { continue };
            let alpha = pixel[3] as f32 / 255.0;
            if alpha < 0.5 {
                continue;
            }
            let r = (pixel[2] as f32 / 255.0 / alpha).min(1.0);
            let g = (pixel[1] as f32 / 255.0 / alpha).min(1.0);
            let b = (pixel[0] as f32 / 255.0 / alpha).min(1.0);
            let maximum = r.max(g).max(b);
            let chroma = maximum - r.min(g).min(b);
            opaque_count += 1.0;
            neutral[0] += r;
            neutral[1] += g;
            neutral[2] += b;
            neutral[3] += 1.0;
            if chroma < 0.10 || maximum < 0.18 {
                continue;
            }
            colorful_count += 1.0;
            let hue = if maximum == r {
                ((g - b) / chroma).rem_euclid(6.0)
            } else if maximum == g {
                (b - r) / chroma + 2.0
            } else {
                (r - g) / chroma + 4.0
            };
            let bucket = (hue * 2.0).floor() as usize % hues.len();
            let weight = chroma * (0.5 + maximum * 0.5);
            hues[bucket][0] += r * weight;
            hues[bucket][1] += g * weight;
            hues[bucket][2] += b * weight;
            hues[bucket][3] += weight;
        }
    }
    let chosen = if colorful_count >= opaque_count * 0.06 && colorful_count > 0.0 {
        hues.into_iter().max_by(|a, b| a[3].total_cmp(&b[3])).unwrap_or(neutral)
    } else {
        neutral
    };
    if chosen[3] > 0.0 {
        (chosen[0] / chosen[3], chosen[1] / chosen[3], chosen[2] / chosen[3])
    } else {
        (0.5, 0.5, 0.5)
    }
}

fn with_rt_transform(
    rt: &ID2D1RenderTarget,
    sx: f32,
    sy: f32,
    px: f32,
    py: f32,
    draw: impl FnOnce(),
) {
    let local = Matrix3x2 {
        M11: sx,
        M12: 0.0,
        M21: 0.0,
        M22: sy,
        M31: px * (1.0 - sx),
        M32: py * (1.0 - sy),
    };
    unsafe {
        let mut prev = IDENTITY_MATRIX;
        rt.GetTransform(&mut prev);
        let combined = Matrix3x2 {
            M11: local.M11 * prev.M11 + local.M12 * prev.M21,
            M12: local.M11 * prev.M12 + local.M12 * prev.M22,
            M21: local.M21 * prev.M11 + local.M22 * prev.M21,
            M22: local.M21 * prev.M12 + local.M22 * prev.M22,
            M31: local.M31 * prev.M11 + local.M32 * prev.M21 + prev.M31,
            M32: local.M31 * prev.M12 + local.M32 * prev.M22 + prev.M32,
        };
        rt.SetTransform(&combined);
        draw();
        rt.SetTransform(&prev);
    }
}

#[cfg(test)]
mod tests {
    use super::centered_cover;

    #[test]
    fn monochrome_cover_keeps_a_neutral_accent_and_colored_cover_keeps_its_hue() {
        let gray = [96, 96, 96, 255].repeat(16 * 16);
        let (r, g, b) = super::extract_dominant_accent(&gray, 16, 16);
        assert_eq!(r, g);
        assert_eq!(g, b);
        let red = [24, 32, 210, 255].repeat(16 * 16);
        let (r, g, b) = super::extract_dominant_accent(&red, 16, 16);
        assert!(r > g * 4.0 && r > b * 4.0);
    }

    #[test]
    fn compact_meter_patch_matches_full_render_at_each_phase() {
        use super::{D2dRenderer, GdiFlush, HWND, PlaybackMeter, Rect, rgba, w};
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let window = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW, w!("STATIC"), w!(""),
                WS_POPUP, 0, 0, 180, 60, None, None, None, None,
            ).unwrap()
        };
        let mut cached = D2dRenderer::new().unwrap();
        let mut reference = D2dRenderer::new().unwrap();
        let pixels = |renderer: &D2dRenderer| unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(
                renderer.buf_bits, renderer.buf_w as usize * renderer.buf_h as usize * 4,
            ).to_vec()
        };
        for scale in [1.0_f32, 1.5] {
            for voice_level in [None, Some(0.72)] {
                let meter = PlaybackMeter {
                    area: Rect::new(77.25, 10.5, 16.0, 12.0),
                    color: rgba(24, 113, 218, 0.88),
                    voice_level,
                };
                let draw = |renderer: &mut D2dRenderer, defer, phase| {
                    assert!(renderer.begin_frame(180, 60, f64::from(scale)));
                    if defer { renderer.cache_compact_meter(); }
                    renderer.fill_rounded_rect(5.0, 2.0, 100.0, 30.0, 4.0, rgba(225, 226, 227, 0.7));
                    renderer.draw_playback_meter(meter, phase);
                    let window = if defer { window } else { HWND::default() };
                    renderer.end_and_present(window, 0, 0, 180, 60, scale);
                };
                draw(&mut cached, true, 0.2);
                let first = pixels(&cached);
                let patch = cached.meter_patch.as_ref().expect("compact meter patch");
                assert!(patch.pixels.right - patch.pixels.left < 30);
                assert!(cached.present_meter_frame(window, 2.4));
                let next = pixels(&cached);
                assert_ne!(first, next);
                draw(&mut reference, false, 2.4);
                let expected = pixels(&reference);
                let maximum_error = next.iter().zip(expected).map(|(&a, b)| a.abs_diff(b)).max().unwrap();
                assert!(maximum_error <= 2, "patch differs from full render by {maximum_error}");
            }
        }
        drop((cached, reference));
        unsafe {
            DestroyWindow(window).unwrap();
            CoUninitialize();
        };
    }

    #[test]
    fn taskbar_panel_has_a_solid_seam_and_fades_in_both_themes() {
        use super::D2dRenderer;
        use crate::theme::{TaskbarSurface, ThemePalette};
        use crate::ui::Rect;
        use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW};
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let mut renderer = D2dRenderer::new().unwrap();
        let warm_gradient = TaskbarSurface::from_stops([
            (0.74, 0.88, 0.76),
            (0.84, 0.89, 0.81),
            (0.93, 0.91, 0.86),
            (0.95, 0.88, 0.80),
            (0.96, 0.82, 0.74),
        ]);
        for (light, surface) in [(true, Some(warm_gradient)), (false, None)] {
            assert!(renderer.begin_frame(180, 125, 1.0));
            let palette = ThemePalette::resolve_with_surface("auto", light, (0.0, 0.4, 0.8), None, surface);
            renderer.fill_taskbar_panel(
                Rect::new(20.0, 8.0, 140.0, 108.0),
                14.0,
                84.0,
                1.0,
                9.0,
                171.0,
                palette.panel_stops,
                palette.panel_border,
                1.0,
                palette.is_light(),
                super::PanelSeamEdge::Bottom,
            );
            unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
            let mut bitmap = BITMAP::default();
            let count = unsafe { GetObjectW(renderer.hbitmap.into(),
                core::mem::size_of::<BITMAP>() as i32, Some((&mut bitmap as *mut BITMAP).cast())) };
            assert_ne!(count, 0);
            assert!(!bitmap.bmBits.is_null());
            let bgra = |x: usize, y: usize| unsafe {
                let p = bitmap.bmBits.cast::<u8>().add(y * bitmap.bmWidthBytes as usize + x * 4);
                (*p, *p.add(1), *p.add(2), *p.add(3))
            };
            let alpha = |x: usize, y: usize| bgra(x, y).3;
            assert_eq!(alpha(20, 8), 0, "rounded top corner");
            assert_eq!(alpha(9, 70), 0, "area outside the upper side");
            assert!(alpha(90, 85) > 245, "solid through the seam");
            assert!(alpha(16, 86) > 130, "lower side flares into the taskbar");
            assert!((70..130).contains(&alpha(90, 100)), "soft fade");
            assert_eq!(alpha(90, 116), 0, "no band at the bottom");
            if light {
                let (_, lg, lr, _) = bgra(30, 50);
                let (rb, _, rr, _) = bgra(150, 50);
                assert!(lg > lr, "left side keeps soft green tint");
                assert!(rr > rb + 30, "right side keeps warm peach tint");
            }
        }
        drop(renderer);
        unsafe { CoUninitialize() };
    }

    #[test]
    fn top_taskbar_panel_flares_and_fades_upward_into_top_taskbar() {
        use super::D2dRenderer;
        use crate::theme::{TaskbarSurface, ThemePalette};
        use crate::ui::Rect;
        use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW};
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let mut renderer = D2dRenderer::new().unwrap();
        let warm_gradient = TaskbarSurface::from_stops([
            (0.74, 0.88, 0.76),
            (0.84, 0.89, 0.81),
            (0.93, 0.91, 0.86),
            (0.95, 0.88, 0.80),
            (0.96, 0.82, 0.74),
        ]);
        for (light, surface) in [(true, Some(warm_gradient)), (false, None)] {
            assert!(renderer.begin_frame(180, 125, 1.0));
            let palette = ThemePalette::resolve_with_surface("auto", light, (0.0, 0.4, 0.8), None, surface);
            renderer.fill_taskbar_panel(
                Rect::new(20.0, 8.0, 140.0, 108.0),
                14.0,
                40.0,
                1.0,
                9.0,
                171.0,
                palette.panel_stops,
                palette.panel_border,
                1.0,
                palette.is_light(),
                super::PanelSeamEdge::Top,
            );
            unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
            let mut bitmap = BITMAP::default();
            let count = unsafe { GetObjectW(renderer.hbitmap.into(),
                core::mem::size_of::<BITMAP>() as i32, Some((&mut bitmap as *mut BITMAP).cast())) };
            assert_ne!(count, 0);
            assert!(!bitmap.bmBits.is_null());
            let bgra = |x: usize, y: usize| unsafe {
                let p = bitmap.bmBits.cast::<u8>().add(y * bitmap.bmWidthBytes as usize + x * 4);
                (*p, *p.add(1), *p.add(2), *p.add(3))
            };
            let alpha = |x: usize, y: usize| bgra(x, y).3;
            assert_eq!(alpha(20, 115), 0, "rounded bottom corner");
            assert_eq!(alpha(9, 54), 0, "area outside the lower side");
            assert!(alpha(90, 38) > 245, "solid through the top seam");
            assert!(alpha(16, 37) > 130, "upper side flares into the top taskbar");
            assert!((70..135).contains(&alpha(90, 23)), "soft upward fade");
            assert_eq!(alpha(90, 7), 0, "no band above the fade");
        }
        drop(renderer);
        unsafe { CoUninitialize() };
    }

    #[test]
    fn vertical_taskbar_panels_flare_and_fade_into_left_and_right_seams() {
        use super::{D2dRenderer, PanelSeamEdge};
        use crate::theme::ThemePalette;
        use crate::ui::Rect;
        use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW};
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let mut renderer = D2dRenderer::new().unwrap();
        let palette = ThemePalette::resolve_with_surface("auto", false, (0.0, 0.4, 0.8), None, None);

        // Right-seam panel (panel on left, vertical taskbar on right at seam = 128)
        assert!(renderer.begin_frame(168, 180, 1.0));
        renderer.fill_taskbar_panel(
            Rect::new(8.0, 20.0, 148.0, 140.0),
            14.0,
            128.0,
            1.0,
            9.0,
            171.0,
            palette.panel_stops,
            palette.panel_border,
            1.0,
            palette.is_light(),
            PanelSeamEdge::Right,
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let mut bitmap = BITMAP::default();
        assert_ne!(unsafe { GetObjectW(renderer.hbitmap.into(),
            core::mem::size_of::<BITMAP>() as i32, Some((&mut bitmap as *mut BITMAP).cast())) }, 0);
        let alpha_r = |x: usize, y: usize| unsafe {
            *bitmap.bmBits.cast::<u8>().add(y * bitmap.bmWidthBytes as usize + x * 4 + 3)
        };
        assert_eq!(alpha_r(8, 20), 0, "rounded top-left corner");
        assert_eq!(alpha_r(60, 9), 0, "area above upper panel edge stays transparent");
        assert!(alpha_r(129, 90) > 245, "solid through the right seam");
        assert!(alpha_r(130, 16) > 130, "upper edge flares into the right taskbar");
        assert!((60..145).contains(&alpha_r(143, 90)), "soft rightward fade into taskbar");
        assert_eq!(alpha_r(157, 90), 0, "no hard bar beyond tail");

        // Left-seam panel (vertical taskbar on left at seam = 40, panel opens rightward)
        assert!(renderer.begin_frame(168, 180, 1.0));
        renderer.fill_taskbar_panel(
            Rect::new(12.0, 20.0, 148.0, 140.0),
            14.0,
            40.0,
            1.0,
            9.0,
            171.0,
            palette.panel_stops,
            palette.panel_border,
            1.0,
            palette.is_light(),
            PanelSeamEdge::Left,
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let alpha_l = |x: usize, y: usize| unsafe {
            *bitmap.bmBits.cast::<u8>().add(y * bitmap.bmWidthBytes as usize + x * 4 + 3)
        };
        assert_eq!(alpha_l(159, 20), 0, "rounded top-right corner");
        assert_eq!(alpha_l(90, 9), 0, "area above upper edge stays transparent");
        assert!(alpha_l(39, 90) > 245, "solid through the left seam");
        assert!(alpha_l(38, 16) > 130, "upper edge flares into the left taskbar");
        assert!((60..145).contains(&alpha_l(25, 90)), "soft leftward fade into taskbar");
        assert_eq!(alpha_l(10, 90), 0, "no hard bar beyond left tail");

        drop(renderer);
        unsafe { CoUninitialize() };
    }

    #[test]
    fn native_lyric_highlight_colors_only_the_timed_prefix() {
        use super::{D2dRenderer, LyricPaint};
        use crate::lyrics::LyricSweep;
        use crate::theme::rgba;
        use crate::ui::Rect;
        use windows::Win32::Graphics::Gdi::GetPixel;
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let mut renderer = D2dRenderer::new().unwrap();
        assert!(renderer.begin_frame(160, 36, 1.0));
        renderer.draw_lyric_line(
            "First Second",
            Rect::new(24.0, 0.0, 136.0, 36.0),
            &renderer.formats.lyric_19,
            LyricPaint {
                sweep: Some(LyricSweep { from: 0, to: 5, progress: 1.0 }),
                pan: 0.0,
                ink: rgba(255, 0, 0, 1.0),
                pending: rgba(0, 0, 255, 1.0),
                glow: rgba(0, 0, 0, 0.0),
            },
        );
        unsafe { renderer.rt.EndDraw(None, None).unwrap() };
        let mut red = 0;
        let mut blue = 0;
        for y in 0..36 {
            for x in 0..160 {
                let color = unsafe { GetPixel(renderer.mem_dc, x, y) }.0;
                if x < 58 && color & 0xff > 128 && (color >> 16) & 0xff < 72 {
                    red += 1;
                }
                if x > 70 && (color >> 16) & 0xff > 128 && color & 0xff < 72 {
                    blue += 1;
                }
            }
        }
        drop(renderer);
        unsafe { CoUninitialize() };
        assert!(red > 0 && blue > 0, "Expected highlighted and remaining text, got {red} and {blue} pixels");
    }

    #[test]
    fn artwork_cover_preserves_aspect_and_centers_square_crop() {
        for source in [(1920.0, 1080.0), (1080.0, 1920.0), (512.0, 512.0)] {
            let matrix = centered_cover(source, (11.0, 23.0, 92.0, 92.0));
            assert_eq!(matrix.M11, matrix.M22);
            let scaled_w = source.0 * matrix.M11;
            let scaled_h = source.1 * matrix.M22;
            assert!(scaled_w >= 91.99 && scaled_h >= 91.99);
            assert!((scaled_w.min(scaled_h) - 92.0).abs() < 0.01);
            assert!((matrix.M31 + scaled_w / 2.0 - 57.0).abs() < 0.01);
            assert!((matrix.M32 + scaled_h / 2.0 - 69.0).abs() < 0.01);
        }
    }

    #[test]
    fn settled_panel_surface_cache_matches_direct_render() {
        use super::{D2dRenderer, GdiFlush, PanelSeamEdge, Rect, rgba};
        use crate::theme::TASKBAR_STOP_COUNT;
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let mut renderer = D2dRenderer::new().unwrap();
        let w = 220;
        let h = 160;
        let stops = [rgba(24, 28, 34, 1.0); TASKBAR_STOP_COUNT];
        let border = rgba(255, 255, 255, 0.16);
        let read_pixels = |r: &D2dRenderer| -> Vec<u8> {
            unsafe {
                let _ = GdiFlush();
                std::slice::from_raw_parts(r.buf_bits, (w * h * 4) as usize).to_vec()
            }
        };

        for (edge, area, seam, attachment, span_0, span_1) in [
            (PanelSeamEdge::Bottom, Rect::new(24.0, 12.0, 172.0, 136.0), 120.0, 1.0, 24.0, 196.0),
            (PanelSeamEdge::Top, Rect::new(24.0, 12.0, 172.0, 136.0), 40.0, 1.0, 24.0, 196.0),
            (PanelSeamEdge::Right, Rect::new(24.0, 12.0, 172.0, 136.0), 160.0, 1.0, 12.0, 148.0),
            (PanelSeamEdge::Left, Rect::new(24.0, 12.0, 172.0, 136.0), 60.0, 1.0, 12.0, 148.0),
            (PanelSeamEdge::Bottom, Rect::new(24.0, 12.0, 172.0, 136.0), 120.0, 0.0, 24.0, 196.0),
        ] {
            // Direct baseline render
            assert!(renderer.begin_frame(w, h, 1.25));
            renderer.draw_taskbar_panel_to(
                &renderer.rt,
                &renderer.brush,
                area,
                12.0,
                seam,
                attachment,
                span_0,
                span_1,
                stops,
                border,
                1.0,
                false,
                edge,
            );
            unsafe { renderer.rt.EndDraw(None, None).unwrap() };
            let expected = read_pixels(&renderer);

            // Cache miss build + first draw, then cache hit blit on next frame
            for _ in 0..2 {
                assert!(renderer.begin_frame(w, h, 1.25));
                renderer.fill_taskbar_panel(
                    area,
                    12.0,
                    seam,
                    attachment,
                    span_0,
                    span_1,
                    stops,
                    border,
                    1.0,
                    false,
                    edge,
                );
                unsafe { renderer.rt.EndDraw(None, None).unwrap() };
                let actual = read_pixels(&renderer);
                assert!(renderer.panel_surface.borrow().is_some());
                let max_diff = expected
                    .iter()
                    .zip(&actual)
                    .map(|(&a, &b)| a.abs_diff(b))
                    .max()
                    .unwrap_or(0);
                assert!(
                    max_diff <= 1,
                    "Cached panel surface diverged for {edge:?} (attachment={attachment}): max_diff={max_diff}"
                );
            }
        }

        drop(renderer);
        unsafe { CoUninitialize() };
    }
}
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

