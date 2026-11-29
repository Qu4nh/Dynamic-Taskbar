use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{GENERIC_WRITE, GlobalFree, HANDLE, HGLOBAL, HWND, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::{HBITMAP, HPALETTE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapEncoderNoCache,
    WICBitmapIgnoreAlpha, WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_COOKIES, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_CONTENT_TYPE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GHND};
use windows::Win32::System::Ole::{CF_BITMAP, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{DROPFILES, HDROP, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShelfItem {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub size_label: String,
    pub ext: String,
    pub is_dir: bool,
    #[serde(default = "default_exists")]
    pub exists: bool,
}

fn default_exists() -> bool {
    true
}

pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

fn make_item(path: &Path) -> Option<ShelfItem> {
    let meta = std::fs::metadata(path).ok();
    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
    let size_bytes = if is_dir {
        0
    } else {
        meta.as_ref().map(|m| m.len()).unwrap_or(0)
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string());
    let ext = if is_dir {
        "DIR".to_string()
    } else {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_uppercase())
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| "FILE".to_string())
    };
    let size_label = if is_dir {
        "Folder".to_string()
    } else {
        format_size(size_bytes)
    };
    let canonical = std::fs::canonicalize(path)
        .map(|p| {
            let s = p.to_string_lossy().to_string();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
        })
        .unwrap_or_else(|_| path.to_string_lossy().to_string());

    let id = format!(
        "shelf_{:x}",
        fnv1a_hash(&canonical.to_ascii_lowercase())
    );

    Some(ShelfItem {
        id,
        name,
        path: canonical,
        size_bytes,
        size_label,
        ext,
        is_dir,
        exists: path.exists(),
    })
}

fn fnv1a_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn refresh_exists(items: &mut [ShelfItem]) {
    for item in items.iter_mut() {
        let p = Path::new(&item.path);
        item.exists = p.exists();
        if item.exists && !item.is_dir {
            if let Ok(meta) = std::fs::metadata(p) {
                item.size_bytes = meta.len();
                item.size_label = format_size(item.size_bytes);
            }
        }
    }
}

pub fn add_paths(items: &mut Vec<ShelfItem>, paths: Vec<PathBuf>) -> bool {
    let mut changed = false;
    for path in paths {
        if let Some(new_item) = make_item(&path) {
            let duplicate = items
                .iter()
                .any(|existing| existing.path.eq_ignore_ascii_case(&new_item.path));
            if !duplicate {
                items.insert(0, new_item);
                changed = true;
            }
        }
    }
    changed
}

pub fn remove_item(items: &mut Vec<ShelfItem>, id: &str) -> Option<(usize, ShelfItem)> {
    let index = items.iter().position(|item| item.id == id)?;
    Some((index, items.remove(index)))
}

pub fn open_item(path: &str) -> bool {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let res = ShellExecuteW(
            Some(HWND::default()),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        (res.0 as usize) > 32
    }
}

pub fn reveal_in_explorer(path: &str) -> bool {
    let arg = format!("/select,\"{path}\"");
    std::process::Command::new("explorer.exe")
        .arg(arg)
        .spawn()
        .is_ok()
}

/// Copies one or more file paths to the Windows Clipboard as CF_HDROP so users can Ctrl+V paste into Explorer or apps.
pub fn copy_files_to_clipboard(hwnd: HWND, paths: &[String]) -> Result<(), String> {
    let existing: Vec<&String> = paths
        .iter()
        .filter(|p| Path::new(p.as_str()).exists())
        .collect();
    if existing.is_empty() {
        return Err("No existing files to copy".to_string());
    }

    let mut utf16_paths: Vec<u16> = Vec::new();
    for p in existing {
        utf16_paths.extend(p.encode_utf16());
        utf16_paths.push(0);
    }
    utf16_paths.push(0); // double null terminator

    let header_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = header_size + utf16_paths.len() * std::mem::size_of::<u16>();

    unsafe {
        let hmem: HGLOBAL = GlobalAlloc(GHND, total_bytes)
            .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err("GlobalLock returned null".to_string());
        }

        let df = ptr as *mut DROPFILES;
        (*df).pFiles = header_size as u32;
        (*df).fWide = true.into();

        let data_dst = ptr.add(header_size) as *mut u16;
        std::ptr::copy_nonoverlapping(utf16_paths.as_ptr(), data_dst, utf16_paths.len());

        let _ = GlobalUnlock(hmem);

        let result = OpenClipboard(Some(hwnd)).and_then(|_| {
            let result = EmptyClipboard()
                .and_then(|_| SetClipboardData(u32::from(CF_HDROP.0), Some(HANDLE(hmem.0))));
            let _ = CloseClipboard();
            result
        });
        if let Err(error) = result {
            let _ = GlobalFree(Some(hmem));
            return Err(format!("Could not publish file list: {error}"));
        }
    }

    Ok(())
}

pub enum ClipboardPaste {
    Files(Vec<PathBuf>),
    Screenshot(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardPreview {
    Screenshot,
    Files(Vec<PathBuf>),
    HexColor { hex: String, rgb: (u8, u8, u8) },
}

pub fn parse_hex_color(raw: &str) -> Option<(String, (u8, u8, u8))> {
    if raw.len() > 32 {
        return None;
    }
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 => {
            let bytes = hex.as_bytes();
            let r = u8::from_str_radix(std::str::from_utf8(&[bytes[0], bytes[0]]).ok()?, 16).ok()?;
            let g = u8::from_str_radix(std::str::from_utf8(&[bytes[1], bytes[1]]).ok()?, 16).ok()?;
            let b = u8::from_str_radix(std::str::from_utf8(&[bytes[2], bytes[2]]).ok()?, 16).ok()?;
            Some((format!("#{r:02X}{g:02X}{b:02X}"), (r, g, b)))
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some((format!("#{r:02X}{g:02X}{b:02X}"), (r, g, b)))
        }
        _ => None,
    }
}

pub fn inspect_clipboard_preview(hwnd: HWND) -> Option<(ClipboardPreview, u32)> {
    unsafe {
        let fmt_exclude =
            RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let fmt_ignore = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
        let fmt_history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));

        if (fmt_exclude != 0 && IsClipboardFormatAvailable(fmt_exclude).is_ok())
            || (fmt_ignore != 0 && IsClipboardFormatAvailable(fmt_ignore).is_ok())
        {
            return None;
        }

        let has_files = IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_ok();
        let has_bitmap = IsClipboardFormatAvailable(u32::from(CF_BITMAP.0)).is_ok();
        let has_text = IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT.0)).is_ok();
        if !has_files && !has_bitmap && !has_text {
            return None;
        }

        if OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }

        let mut blocked = false;
        if fmt_history != 0 && IsClipboardFormatAvailable(fmt_history).is_ok() {
            if let Ok(handle) = GetClipboardData(fmt_history) {
                if !handle.0.is_null() {
                    let hmem = HGLOBAL(handle.0);
                    let size = GlobalSize(hmem);
                    if size >= 4 {
                        let ptr = GlobalLock(hmem);
                        if !ptr.is_null() {
                            let val = *(ptr as *const u32);
                            let _ = GlobalUnlock(hmem);
                            if val == 0 {
                                blocked = true;
                            }
                        }
                    }
                }
            }
        }

        let mut preview = None;
        if !blocked {
            if has_files {
                if let Ok(handle) = GetClipboardData(u32::from(CF_HDROP.0)) {
                    let paths = crate::file_drop::paths_from_hdrop(HDROP(handle.0));
                    if !paths.is_empty() {
                        preview = Some(ClipboardPreview::Files(paths));
                    }
                }
            }
            if preview.is_none() && has_bitmap {
                preview = Some(ClipboardPreview::Screenshot);
            }
            if preview.is_none() && has_text {
                if let Ok(handle) = GetClipboardData(u32::from(CF_UNICODETEXT.0)) {
                    if !handle.0.is_null() {
                        let hmem = HGLOBAL(handle.0);
                        let words_avail = (GlobalSize(hmem) / 2).min(24);
                        if words_avail > 0 {
                            let ptr = GlobalLock(hmem) as *const u16;
                            if !ptr.is_null() {
                                let slice = std::slice::from_raw_parts(ptr, words_avail);
                                let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                                let text = String::from_utf16_lossy(&slice[..len]);
                                let _ = GlobalUnlock(hmem);
                                if let Some((hex, rgb)) = parse_hex_color(&text) {
                                    preview = Some(ClipboardPreview::HexColor { hex, rgb });
                                }
                            }
                        }
                    }
                }
            }
        }

        let preview = preview.map(|preview| (preview, GetClipboardSequenceNumber()));
        let _ = CloseClipboard();
        preview
    }
}

pub fn read_clipboard_for_shelf(
    hwnd: HWND,
    expected_sequence: Option<u32>,
) -> Result<Option<ClipboardPaste>, String> {
    unsafe {
        let has_files = IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_ok();
        let has_bitmap = IsClipboardFormatAvailable(u32::from(CF_BITMAP.0)).is_ok();
        if !has_files && !has_bitmap {
            return Ok(None);
        }

        OpenClipboard(Some(hwnd)).map_err(|e| format!("OpenClipboard failed: {e}"))?;
        if expected_sequence.is_some_and(|sequence| GetClipboardSequenceNumber() != sequence) {
            let _ = CloseClipboard();
            return Ok(None);
        }
        let mut outcome: Result<Option<ClipboardPaste>, String> = Ok(None);

        if has_files {
            if let Ok(handle) = GetClipboardData(u32::from(CF_HDROP.0)) {
                let paths = crate::file_drop::paths_from_hdrop(HDROP(handle.0));
                if !paths.is_empty() {
                    outcome = Ok(Some(ClipboardPaste::Files(paths)));
                }
            }
        }
        if matches!(outcome, Ok(None)) && has_bitmap {
            match GetClipboardData(u32::from(CF_BITMAP.0)) {
                Ok(handle) if !handle.0.is_null() => {
                    let hbmp = HBITMAP(handle.0);
                    outcome = next_capture_path()
                        .and_then(|dest| save_hbitmap_to_png(hbmp, &dest).map(|()| Some(ClipboardPaste::Screenshot(dest))));
                }
                Ok(_) => {}
                Err(e) => {
                    outcome = Err(format!("Could not read clipboard image: {e}"));
                }
            }
        }

        let _ = CloseClipboard();
        outcome
    }
}

fn captures_dir() -> Result<PathBuf, String> {
    let base = dirs::data_local_dir().ok_or_else(|| "No local data directory".to_string())?;
    let dir = base.join("Dynamic Taskbar").join("Captures");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create Captures folder: {e}"))?;
    Ok(dir)
}

fn next_capture_path() -> Result<PathBuf, String> {
    let dir = captures_dir()?;
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    let stem = format!(
        "Screenshot_{:04}{:02}{:02}_{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    let primary = dir.join(format!("{stem}.png"));
    if !primary.exists() {
        return Ok(primary);
    }
    for n in 1..1000u32 {
        let candidate = dir.join(format!("{stem}_{n}.png"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("Too many captures in the same second".to_string())
}

pub fn next_dropped_path(ext: &str) -> Result<PathBuf, String> {
    let dir = captures_dir()?;
    unique_path_in_dir(&dir, "Dropped", ext)
}

pub fn save_dropped_text(text: &str) -> Result<PathBuf, String> {
    let dir = captures_dir()?;
    let path = unique_named_path_in_dir(&dir, "Text snippet", "txt")?;
    std::fs::write(&path, text).map_err(|e| format!("Could not save selected text: {e}"))?;
    Ok(path)
}

fn unique_path_in_dir(dir: &Path, stem_prefix: &str, ext: &str) -> Result<PathBuf, String> {
    let ext = ext.trim_start_matches('.');
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    let stem = format!(
        "{stem_prefix}_{:04}{:02}{:02}_{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    );
    let primary = dir.join(format!("{stem}.{ext}"));
    if !primary.exists() {
        return Ok(primary);
    }
    for n in 1..1000u32 {
        let candidate = dir.join(format!("{stem}_{n}.{ext}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("Too many files with the same name".to_string())
}

fn unique_named_path_in_dir(dir: &Path, stem: &str, ext: &str) -> Result<PathBuf, String> {
    let ext = ext.trim_start_matches('.');
    let primary = dir.join(format!("{stem}.{ext}"));
    if !primary.exists() {
        return Ok(primary);
    }
    for n in 1..1000u32 {
        let candidate = dir.join(format!("{stem}_{n}.{ext}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    unique_path_in_dir(dir, stem, ext)
}

fn infer_ext_from_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(b"BM") {
        Some("bmp")
    } else if bytes.starts_with(b"%PDF-") {
        Some("pdf")
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == b"avif" || brand == b"avis" {
            Some("avif")
        } else {
            None
        }
    } else {
        None
    }
}

fn infer_ext_from_content_type(content_type: &str) -> Option<&'static str> {
    let mime = content_type.split(';').next()?.trim().to_ascii_lowercase();
    match mime.as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/bmp" | "image/x-ms-bmp" => Some("bmp"),
        "image/avif" => Some("avif"),
        "image/svg+xml" => Some("svg"),
        "application/pdf" => Some("pdf"),
        _ => None,
    }
}

fn sanitize_stem(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']).trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        trimmed.chars().take(80).collect()
    }
}

pub fn save_dropped_bytes(
    suggested_name: Option<&str>,
    content_type: Option<&str>,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    let dir = captures_dir()?;
    save_dropped_bytes_in_dir(&dir, suggested_name, content_type, bytes)
}

fn save_dropped_bytes_in_dir(
    dir: &Path,
    suggested_name: Option<&str>,
    content_type: Option<&str>,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    const MAX_DROP_BYTES: usize = 64 * 1024 * 1024;
    if bytes.is_empty() || bytes.len() > MAX_DROP_BYTES {
        return Err("Invalid dropped payload size".to_string());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create folder: {e}"))?;

    let base_name = suggested_name
        .and_then(|n| n.rsplit(['/', '\\']).next())
        .map(|n| n.split(['?', '#']).next().unwrap_or(n))
        .unwrap_or("");
    let (raw_stem, raw_ext) = if let Some((s, e)) = base_name.rsplit_once('.') {
        let valid_ext = !e.is_empty()
            && e.len() <= 8
            && e.chars().all(|c| c.is_ascii_alphanumeric());
        if valid_ext && !s.is_empty() {
            (s, Some(e.to_ascii_lowercase()))
        } else {
            (base_name, None)
        }
    } else {
        (base_name, None)
    };

    let ext = infer_ext_from_magic(bytes)
        .map(str::to_string)
        .or_else(|| {
            content_type
                .and_then(infer_ext_from_content_type)
                .map(str::to_string)
        })
        .or(raw_ext)
        .unwrap_or_else(|| "bin".to_string());

    let stem = sanitize_stem(raw_stem);
    let dest = if stem.is_empty() {
        unique_path_in_dir(dir, "Dropped", &ext)?
    } else {
        unique_named_path_in_dir(dir, &stem, &ext)?
    };
    std::fs::write(&dest, bytes).map_err(|e| format!("Could not save dropped file: {e}"))?;
    Ok(dest)
}

pub fn save_dib_to_png(dib_bytes: &[u8]) -> Result<PathBuf, String> {
    if dib_bytes.len() < 40 {
        return Err("DIB too small".to_string());
    }
    let bi_size = u32::from_le_bytes([dib_bytes[0], dib_bytes[1], dib_bytes[2], dib_bytes[3]]);
    if bi_size < 40 || (bi_size as usize) > dib_bytes.len() {
        return Err("Invalid DIB header".to_string());
    }
    let bit_count = u16::from_le_bytes([dib_bytes[14], dib_bytes[15]]);
    let compression = u32::from_le_bytes([dib_bytes[16], dib_bytes[17], dib_bytes[18], dib_bytes[19]]);
    let clr_used = u32::from_le_bytes([dib_bytes[32], dib_bytes[33], dib_bytes[34], dib_bytes[35]]);
    let mask_bytes: u32 = if bi_size == 40 && compression == 3 { 12 } else { 0 };
    let palette_entries = if clr_used > 0 {
        clr_used.min(256)
    } else if bit_count <= 8 {
        1u32 << bit_count
    } else {
        0
    };
    let palette_bytes = palette_entries * 4;
    let off_bits = 14u32
        .saturating_add(bi_size)
        .saturating_add(mask_bytes)
        .saturating_add(palette_bytes);
    let file_size = (14usize + dib_bytes.len()).min(u32::MAX as usize) as u32;

    let mut bmp = Vec::with_capacity(14 + dib_bytes.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&off_bits.to_le_bytes());
    bmp.extend_from_slice(dib_bytes);

    let dest = next_dropped_path("png")?;
    let wic_res = unsafe {
        CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("WIC factory failed: {e}"))
            .and_then(|wic| {
                let stream = wic.CreateStream().map_err(|e| format!("WIC stream failed: {e}"))?;
                stream
                    .InitializeFromMemory(&bmp)
                    .map_err(|e| format!("WIC memory init failed: {e}"))?;
                let decoder = wic
                    .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                    .map_err(|e| format!("DIB decode failed: {e}"))?;
                let frame = decoder.GetFrame(0).map_err(|e| format!("DIB frame failed: {e}"))?;
                let (mut w, mut h) = (0u32, 0u32);
                frame.GetSize(&mut w, &mut h).map_err(|e| format!("DIB size failed: {e}"))?;
                if w == 0 || h == 0 {
                    return Err("Empty DIB image".to_string());
                }
                let conv = wic
                    .CreateFormatConverter()
                    .map_err(|e| format!("WIC converter failed: {e}"))?;
                conv.Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeMedianCut,
                )
                .map_err(|e| format!("DIB convert failed: {e}"))?;
                let src: IWICBitmapSource = conv.into();
                encode_wic_source_to_png(&wic, &src, w, h, &dest)
            })
    };
    if wic_res.is_ok() {
        return Ok(dest);
    }
    save_dropped_bytes(None, Some("image/bmp"), &bmp)
}

pub fn decode_data_image_uri(uri: &str) -> Result<(Option<String>, Vec<u8>), String> {
    let trimmed = uri.trim();
    let rest = trimmed
        .strip_prefix("data:")
        .ok_or_else(|| "Not a data URI".to_string())?;
    let (meta, payload) = rest
        .split_once(',')
        .ok_or_else(|| "Invalid data URI".to_string())?;
    if !meta.to_ascii_lowercase().contains(";base64") {
        return Err("Only base64 data URIs are supported".to_string());
    }
    let mime = meta.split(';').next().unwrap_or("").trim();
    if !mime.to_ascii_lowercase().starts_with("image/") {
        return Err("Data URI is not an image".to_string());
    }
    let bytes = decode_base64(payload).ok_or_else(|| "Invalid base64 image payload".to_string())?;
    Ok((Some(mime.to_ascii_lowercase()), bytes))
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedHttpUrl {
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_http_url(url: &str) -> Option<ParsedHttpUrl> {
    let trimmed = url.trim();
    let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };
    let (authority, path_and_query) = match rest.find(['/', '?', '#']) {
        Some(idx) => {
            let (auth, tail) = rest.split_at(idx);
            let clean_tail = tail.split('#').next().unwrap_or(tail);
            let pq = if clean_tail.is_empty() {
                "/".to_string()
            } else if clean_tail.starts_with('/') {
                clean_tail.to_string()
            } else {
                format!("/{clean_tail}")
            };
            (auth, pq)
        }
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let default_port = if https { 443 } else { 80 };
    let (host, port) = if let Some(bracket_end) = authority.strip_prefix('[').and_then(|s| s.find(']')) {
        let host = &authority[1..=bracket_end];
        let port = authority[bracket_end + 2..]
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(default_port);
        (host.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().ok()?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return None;
    }
    Some(ParsedHttpUrl {
        https,
        host,
        port,
        path_and_query,
    })
}

fn filename_from_url(url: &str) -> Option<String> {
    let without_frag = url.split('#').next()?.split('?').next()?;
    let after_scheme = without_frag.split_once("://")?.1;
    let path_part = after_scheme.split_once('/')?.1;
    let last = path_part.rsplit('/').next()?.trim();
    if last.is_empty() {
        None
    } else {
        Some(last.to_string())
    }
}

struct WinHttpGuard(*mut core::ffi::c_void);
impl Drop for WinHttpGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

pub fn download_url_to_captures(url: &str) -> Result<PathBuf, String> {
    const MAX_DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;
    let parsed = parse_http_url(url).ok_or_else(|| "Unsupported image URL".to_string())?;
    let host_w: Vec<u16> = parsed.host.encode_utf16().chain([0]).collect();
    let path_w: Vec<u16> = parsed.path_and_query.encode_utf16().chain([0]).collect();
    let req_headers: Vec<u16> = "Accept: image/*,*/*;q=0.8\r\n".encode_utf16().collect();

    let (bytes, content_type) = unsafe {
        let session = WinHttpGuard(WinHttpOpen(
            w!("DynamicTaskbar/0.1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("WinHTTP init failed".to_string());
        }
        let _ = WinHttpSetTimeouts(session.0, 6000, 6000, 6000, 15000);
        let conn = WinHttpGuard(WinHttpConnect(
            session.0,
            PCWSTR(host_w.as_ptr()),
            parsed.port,
            0,
        ));
        if conn.0.is_null() {
            return Err("Could not connect to host".to_string());
        }
        let flags = if parsed.https {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let req = WinHttpGuard(WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if req.0.is_null() {
            return Err("Could not open HTTP request".to_string());
        }
        let disabled = WINHTTP_DISABLE_COOKIES.to_ne_bytes();
        let _ = WinHttpSetOption(Some(req.0), WINHTTP_OPTION_DISABLE_FEATURE, Some(&disabled));
        WinHttpSendRequest(req.0, Some(&req_headers), None, 0, 0, 0)
            .and_then(|_| WinHttpReceiveResponse(req.0, std::ptr::null_mut()))
            .map_err(|e| format!("HTTP request failed: {e}"))?;

        let mut status = 0u32;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("HTTP status failed: {e}"))?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP error {status}"));
        }

        let mut ct_buf = [0u16; 128];
        let mut ct_len = (ct_buf.len() * 2) as u32;
        let content_type = if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_TYPE,
            PCWSTR::null(),
            Some(ct_buf.as_mut_ptr().cast()),
            &mut ct_len,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            let units = (ct_len as usize) / 2;
            Some(String::from_utf16_lossy(&ct_buf[..units.min(ct_buf.len())]).trim_end_matches('\0').to_string())
        } else {
            None
        };

        let mut out = Vec::new();
        let mut buf = [0u8; 16384];
        loop {
            let mut read = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                .map_err(|e| format!("HTTP read failed: {e}"))?;
            if read == 0 {
                break;
            }
            if out.len() + read as usize > MAX_DOWNLOAD_BYTES {
                return Err("Image too large".to_string());
            }
            out.extend_from_slice(&buf[..read as usize]);
        }
        (out, content_type)
    };

    if content_type
        .as_deref()
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"))
        && infer_ext_from_magic(&bytes).is_none()
    {
        return Err("Dropped URL returned HTML instead of an image".to_string());
    }

    let suggested = filename_from_url(url);
    save_dropped_bytes(suggested.as_deref(), content_type.as_deref(), &bytes)
}

pub fn save_hbitmap_to_png(hbmp: HBITMAP, dest: &Path) -> Result<(), String> {
    if hbmp.is_invalid() {
        return Err("Invalid clipboard bitmap".to_string());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create folder: {e}"))?;
    }
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("WIC factory failed: {e}"))?;
        let bmp = wic
            .CreateBitmapFromHBITMAP(hbmp, HPALETTE::default(), WICBitmapIgnoreAlpha)
            .map_err(|e| format!("CreateBitmapFromHBITMAP failed: {e}"))?;
        let (mut w, mut h) = (0u32, 0u32);
        bmp.GetSize(&mut w, &mut h)
            .map_err(|e| format!("Bitmap size failed: {e}"))?;
        if w == 0 || h == 0 {
            return Err("Empty clipboard image".to_string());
        }
        let src: IWICBitmapSource = bmp.into();
        encode_wic_source_to_png(&wic, &src, w, h, dest)
    }
}

unsafe fn encode_wic_source_to_png(
    wic: &IWICImagingFactory,
    source: &IWICBitmapSource,
    w: u32,
    h: u32,
    dest: &Path,
) -> Result<(), String> {
    let wide: Vec<u16> = dest
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let stream = wic
            .CreateStream()
            .map_err(|e| format!("WIC stream failed: {e}"))?;
        stream
            .InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)
            .map_err(|e| format!("Open output PNG failed: {e}"))?;

        let encoder = wic
            .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
            .map_err(|e| format!("PNG encoder failed: {e}"))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| format!("PNG encoder init failed: {e}"))?;

        let mut frame = None;
        encoder
            .CreateNewFrame(&mut frame, std::ptr::null_mut())
            .map_err(|e| format!("PNG frame failed: {e}"))?;
        let frame = frame.ok_or_else(|| "Missing PNG frame".to_string())?;
        frame
            .Initialize(None)
            .map_err(|e| format!("PNG frame init failed: {e}"))?;
        frame
            .SetSize(w, h)
            .map_err(|e| format!("PNG frame size failed: {e}"))?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame
            .SetPixelFormat(&mut fmt)
            .map_err(|e| format!("PNG pixel format failed: {e}"))?;
        frame
            .WriteSource(source, std::ptr::null())
            .map_err(|e| format!("PNG encode failed: {e}"))?;
        frame
            .Commit()
            .map_err(|e| format!("PNG frame commit failed: {e}"))?;
        encoder
            .Commit()
            .map_err(|e| format!("PNG commit failed: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn shelf_size_formatting() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn shelf_add_dedup_and_remove() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("dynamic_taskbar_shelf_{stamp}.txt"));
        fs::write(&tmp, b"hello dynamic taskbar").unwrap();

        let mut items = Vec::new();
        assert!(add_paths(&mut items, vec![tmp.clone()]));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].ext, "TXT");
        assert!(items[0].exists);

        // Adding the same file again should deduplicate
        assert!(!add_paths(&mut items, vec![tmp.clone()]));
        assert_eq!(items.len(), 1);

        let id = items[0].id.clone();
        assert!(remove_item(&mut items, &id).is_some());
        assert!(items.is_empty());

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn saves_hbitmap_screenshot_to_png_without_dropping_opaque_alpha() {
        use windows::Win32::Graphics::Gdi::{
            BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
        };
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dest = std::env::temp_dir().join(format!("dynamic_taskbar_clip_{stamp}.png"));

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 8,
                biHeight: -8,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }.unwrap();
        unsafe {
            let slice = std::slice::from_raw_parts_mut(bits.cast::<u8>(), 8 * 8 * 4);
            for px in slice.chunks_exact_mut(4) {
                px[0] = 240; // B
                px[1] = 180; // G
                px[2] = 60;  // R
                px[3] = 0;   // Alpha = 0 (like PrintScreen BGRX)
            }
        }

        let res = save_hbitmap_to_png(bmp, &dest);
        unsafe {
            let _ = DeleteObject(bmp.into());
            CoUninitialize();
        }
        res.expect("save screenshot png");
        let bytes = fs::read(&dest).unwrap();
        assert!(bytes.len() > 24);
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let _ = fs::remove_file(&dest);
    }

    #[test]
    fn dropped_bytes_infer_extension_sanitize_names_and_dedup() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("dynamic_taskbar_drop_bytes_{stamp}"));

        // Magic JPEG overrides noisy name extension; query string is stripped and invalid chars sanitized
        let jpg_bytes = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let p1 = save_dropped_bytes_in_dir(
            &dir,
            Some("C:\\fake\\board:photo.webp?width=800"),
            Some("image/webp"),
            &jpg_bytes,
        )
        .unwrap();
        assert_eq!(p1.file_name().unwrap().to_str().unwrap(), "board_photo.jpg");

        let p2 = save_dropped_bytes_in_dir(&dir, Some("board:photo.jpg"), None, &jpg_bytes).unwrap();
        assert_eq!(p2.file_name().unwrap().to_str().unwrap(), "board_photo_1.jpg");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_data_image_uri_and_parses_discord_cdn_urls() {
        let data_uri = "data:image/png;base64,iVBORw0KGgo=";
        let (ct, bytes) = decode_data_image_uri(data_uri).unwrap();
        assert_eq!(ct.as_deref(), Some("image/png"));
        assert_eq!(bytes, b"\x89PNG\r\n\x1a\n");

        let url = "https://media.discordapp.net/attachments/111/222/circuit_photo.jpg?ex=67&is=68&hm=abc#frag";
        let parsed = parse_http_url(url).unwrap();
        assert!(parsed.https);
        assert_eq!(parsed.host, "media.discordapp.net");
        assert_eq!(parsed.port, 443);
        assert_eq!(
            parsed.path_and_query,
            "/attachments/111/222/circuit_photo.jpg?ex=67&is=68&hm=abc"
        );
        assert_eq!(filename_from_url(url).as_deref(), Some("circuit_photo.jpg"));
    }

    #[test]
    fn parses_valid_hex_colors_and_rejects_noise() {
        assert_eq!(
            parse_hex_color("  #5865f2 \r\n"),
            Some(("#5865F2".to_string(), (0x58, 0x65, 0xF2)))
        );
        assert_eq!(
            parse_hex_color("#0f8"),
            Some(("#00FF88".to_string(), (0x00, 0xFF, 0x88)))
        );
        assert_eq!(parse_hex_color("5865f2"), None);
        assert_eq!(parse_hex_color("#1234"), None);
        assert_eq!(parse_hex_color("hello world"), None);
        assert_eq!(parse_hex_color(&"#5865F2 ".repeat(10)), None);
    }
}
