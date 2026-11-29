use std::cell::Cell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINTL, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBITMAP, HBRUSH};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, IStream, TYMED_GDI, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK,
    DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{
    BHID_DataObject, DragQueryFileW, FILEGROUPDESCRIPTORW, HDROP, IShellItem,
    SHCreateItemFromParsingName, SHDoDragDrop,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EVENT_SYSTEM_CAPTUREEND,
    EVENT_SYSTEM_CAPTURESTART, GetClassNameW, LWA_ALPHA, PostMessageW, RegisterClassW, SW_HIDE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos, ShowWindow,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Error, PCWSTR, Ref, Result, implement, w};

use crate::shelf;

pub const WM_DROP_TRIGGER: u32 = WM_APP + 3;
pub const TRIGGER_CAPTURE_ENDED: usize = 0;
pub const TRIGGER_CAPTURE_STARTED: usize = 1;
pub const TRIGGER_REJECTED: usize = 2;
const SHELF_DROP_EFFECTS: DROPEFFECT =
    DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 | DROPEFFECT_MOVE.0);

thread_local! {
    static CAPTURE_TARGET: Cell<Option<(HWND, Option<HWND>)>> = const { Cell::new(None) };
}

pub enum FileDrag {
    Enter,
    Leave,
    Drop(Vec<PathBuf>),
    DropUrl(String),
}

pub fn register(hwnd: HWND, blocked: impl Fn() -> bool + 'static, notify: impl Fn(FileDrag) + 'static) -> Result<()> {
    register_target(hwnd, blocked, notify, None)
}

fn register_target(
    hwnd: HWND,
    blocked: impl Fn() -> bool + 'static,
    notify: impl Fn(FileDrag) + 'static,
    trigger_owner: Option<HWND>,
) -> Result<()> {
    let target: IDropTarget = FileDropTarget {
        allowed: Cell::new(DROPEFFECT_NONE),
        blocked: Box::new(blocked),
        notify: Box::new(notify),
        trigger_owner,
    }
    .into();
    unsafe { RegisterDragDrop(hwnd, &target) }
}

pub struct DropTrigger {
    hwnd: HWND,
    hook: HWINEVENTHOOK,
    active: bool,
    visible_at: Option<RECT>,
}

impl DropTrigger {
    pub fn new(owner: HWND, hinstance: HINSTANCE, notify: impl Fn(FileDrag) + 'static) -> Result<Self> {
        let class = w!("DynamicTaskbarDropTrigger");
        unsafe {
            let _ = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(trigger_window_proc),
                hInstance: hinstance,
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: class,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class, w!(""), WS_POPUP, 0, 0, 1, 1, None, None, Some(hinstance), None,
            )?;
            let mut trigger = Self { hwnd, hook: HWINEVENTHOOK::default(), active: false, visible_at: None };
            // The drag target needs nonzero alpha for Windows to hit-test it.
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)?;
            register_target(hwnd, || false, notify, Some(owner))?;
            CAPTURE_TARGET.set(Some((owner, None)));
            trigger.hook = SetWinEventHook(
                EVENT_SYSTEM_CAPTURESTART, EVENT_SYSTEM_CAPTUREEND, None, Some(capture_event),
                0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if trigger.hook.is_invalid() {
                return Err(Error::from_win32());
            }
            Ok(trigger)
        }
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    pub fn sync(&mut self, dock: HWND, bounds: Option<RECT>) {
        let bounds = bounds.filter(|_| self.active);
        if bounds == self.visible_at {
            return;
        }
        unsafe {
            if let Some(rect) = bounds {
                if SetWindowPos(
                    self.hwnd, Some(dock), rect.left, rect.top, rect.right - rect.left,
                    rect.bottom - rect.top, SWP_NOACTIVATE | SWP_SHOWWINDOW,
                ).is_err() {
                    return;
                }
            } else {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        self.visible_at = bounds;
    }
}

impl Drop for DropTrigger {
    fn drop(&mut self) {
        CAPTURE_TARGET.set(None);
        unsafe {
            if !self.hook.is_invalid() {
                let _ = UnhookWinEvent(self.hook);
            }
            let _ = RevokeDragDrop(self.hwnd);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn trigger_window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn capture_event(
    _: HWINEVENTHOOK, event: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32,
) {
    let Some((owner, capture)) = CAPTURE_TARGET.get() else { return };
    if hwnd.0.is_null() {
        return;
    }
    if event == EVENT_SYSTEM_CAPTURESTART {
        // Windows' OLE drag loop puts mouse capture on its clipboard helper window.
        let mut class = [0u16; 32];
        let len = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
        if class[..len].iter().copied().eq("CLIPBRDWNDCLASS".encode_utf16()) {
            CAPTURE_TARGET.set(Some((owner, Some(hwnd))));
            post_trigger(owner, TRIGGER_CAPTURE_STARTED);
        }
    } else if capture == Some(hwnd) {
        CAPTURE_TARGET.set(Some((owner, None)));
        post_trigger(owner, TRIGGER_CAPTURE_ENDED);
    }
}

fn post_trigger(owner: HWND, action: usize) {
    unsafe { let _ = PostMessageW(Some(owner), WM_DROP_TRIGGER, WPARAM(action), LPARAM(0)); }
}

fn shell_file_data(path: &str) -> Result<IDataObject> {
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None)?;
        item.BindToHandler(None, &BHID_DataObject)
    }
}

pub fn drag_file_out(hwnd: HWND, path: &str) -> Result<DROPEFFECT> {
    let data = shell_file_data(path)?;
    unsafe { SHDoDragDrop(Some(hwnd), &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE) }
}

#[implement(IDropTarget)]
struct FileDropTarget {
    allowed: Cell<DROPEFFECT>,
    blocked: Box<dyn Fn() -> bool>,
    notify: Box<dyn Fn(FileDrag)>,
    trigger_owner: Option<HWND>,
}

impl IDropTarget_Impl for FileDropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let allowed = data.as_ref().filter(|_| !(self.blocked)())
            .map_or(DROPEFFECT_NONE, supported_drop_effects);
        let accepts = set_drop_effect(effect, allowed);
        self.allowed.set(if accepts { allowed } else { DROPEFFECT_NONE });
        if accepts {
            (self.notify)(FileDrag::Enter);
        } else if let Some(owner) = self.trigger_owner {
            post_trigger(owner, TRIGGER_REJECTED);
        }
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        set_drop_effect(effect, self.allowed.get());
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        if self.allowed.replace(DROPEFFECT_NONE) != DROPEFFECT_NONE {
            (self.notify)(FileDrag::Leave);
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let allowed = self.allowed.replace(DROPEFFECT_NONE);
        let payload = if set_drop_effect(effect, allowed) {
            let can_copy = unsafe { effect.as_ref() }.is_some_and(|effect| *effect == DROPEFFECT_COPY);
            data.as_ref().and_then(|data| extract_drop_payload(data, can_copy))
        } else {
            None
        };
        if payload.is_none() {
            set_drop_effect(effect, DROPEFFECT_NONE);
        }
        if allowed != DROPEFFECT_NONE {
            match payload {
                Some(DropPayload::Files(paths)) if !paths.is_empty() => {
                    (self.notify)(FileDrag::Drop(paths));
                }
                Some(DropPayload::Url(url)) => {
                    (self.notify)(FileDrag::DropUrl(url));
                }
                _ => {
                    (self.notify)(FileDrag::Leave);
                }
            }
        }
        Ok(())
    }
}

fn set_drop_effect(effect: *mut DROPEFFECT, allowed: DROPEFFECT) -> bool {
    let Some(effect) = (unsafe { effect.as_mut() }) else {
        return false;
    };
    let available = DROPEFFECT(effect.0 & allowed.0);
    let chosen = if available.contains(DROPEFFECT_COPY) {
        DROPEFFECT_COPY
    } else if available.contains(DROPEFFECT_LINK) {
        DROPEFFECT_LINK
    } else if available.contains(DROPEFFECT_MOVE) {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_NONE
    };
    *effect = chosen;
    chosen != DROPEFFECT_NONE
}

fn registered_format(cell: &'static OnceLock<u16>, name: PCWSTR) -> u16 {
    *cell.get_or_init(|| unsafe { RegisterClipboardFormatW(name) as u16 })
}

fn cf_fgd_w() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    registered_format(&CF, w!("FileGroupDescriptorW"))
}

fn cf_file_contents() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    registered_format(&CF, w!("FileContents"))
}

fn cf_png() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    registered_format(&CF, w!("PNG"))
}

fn cf_html() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    registered_format(&CF, w!("HTML Format"))
}

fn cf_url_w() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    registered_format(&CF, w!("UniformResourceLocatorW"))
}

fn cf_url_a() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    registered_format(&CF, w!("UniformResourceLocator"))
}

fn format_etc(cf: u16, tymed: u32, lindex: i32) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        dwAspect: DVASPECT_CONTENT.0,
        lindex,
        tymed,
        ..Default::default()
    }
}

fn file_format() -> FORMATETC {
    format_etc(CF_HDROP.0, TYMED_HGLOBAL.0 as u32, -1)
}

fn has_format(data: &IDataObject, cf: u16, tymed: u32, lindex: i32) -> bool {
    unsafe { data.QueryGetData(&format_etc(cf, tymed, lindex)).is_ok() }
}

fn supported_drop_effects(data: &IDataObject) -> DROPEFFECT {
    let hglobal = TYMED_HGLOBAL.0 as u32;
    let hglobal_or_stream = hglobal | TYMED_ISTREAM.0 as u32;
    if has_format(data, CF_HDROP.0, hglobal, -1)
        || has_format(data, cf_fgd_w(), hglobal, -1)
        || has_format(data, cf_png(), hglobal_or_stream, -1)
        || has_format(data, CF_DIBV5.0, hglobal, -1)
        || has_format(data, CF_DIB.0, hglobal, -1)
        || has_format(data, CF_BITMAP.0, TYMED_GDI.0 as u32, -1)
        || (has_format(data, cf_html(), hglobal, -1) && extract_html_image_url(data).is_some())
        || extract_locator_url(data).is_some_and(|u| is_droppable_url(&u))
    {
        SHELF_DROP_EFFECTS
    } else if has_format(data, CF_UNICODETEXT.0, hglobal, -1) {
        DROPEFFECT_COPY
    } else {
        DROPEFFECT_NONE
    }
}

enum DropPayload {
    Files(Vec<PathBuf>),
    Url(String),
}

fn extract_drop_payload(data: &IDataObject, can_copy: bool) -> Option<DropPayload> {
    if let Some(files) = dropped_files(data) {
        if !files.is_empty() {
            return Some(DropPayload::Files(files));
        }
    }
    let virtual_files = extract_virtual_files(data);
    if !virtual_files.is_empty() {
        return Some(DropPayload::Files(virtual_files));
    }
    if let Some(png_bytes) = read_bytes_format(data, cf_png(), -1) {
        if let Ok(path) = shelf::save_dropped_bytes(None, Some("image/png"), &png_bytes) {
            return Some(DropPayload::Files(vec![path]));
        }
    }
    if let Some(dib) = read_hglobal_format(data, CF_DIBV5.0, -1)
        .or_else(|| read_hglobal_format(data, CF_DIB.0, -1))
    {
        if let Ok(path) = shelf::save_dib_to_png(&dib) {
            return Some(DropPayload::Files(vec![path]));
        }
    }
    if let Some(path) = extract_gdi_bitmap(data) {
        return Some(DropPayload::Files(vec![path]));
    }
    if let Some(img_url) = extract_html_image_url(data) {
        return resolve_url_to_payload(&img_url);
    }
    if let Some(url) = extract_locator_url(data).filter(|u| is_droppable_url(u)) {
        return resolve_url_to_payload(&url);
    }
    if can_copy {
        let bytes = read_hglobal_format(data, CF_UNICODETEXT.0, -1)?;
        let text = decode_wide_text(&bytes);
        if !text.trim().is_empty() {
            let path = shelf::save_dropped_text(&text).ok()?;
            return Some(DropPayload::Files(vec![path]));
        }
    }
    None
}

fn resolve_url_to_payload(url: &str) -> Option<DropPayload> {
    let trimmed = url.trim();
    if let Some(path) = file_url_to_path(trimmed) {
        return Some(DropPayload::Files(vec![path]));
    }
    if trimmed.to_ascii_lowercase().starts_with("data:image/") {
        if let Ok((ct, bytes)) = shelf::decode_data_image_uri(trimmed) {
            if let Ok(path) = shelf::save_dropped_bytes(None, ct.as_deref(), &bytes) {
                return Some(DropPayload::Files(vec![path]));
            }
        }
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Some(DropPayload::Url(trimmed.to_string()));
    }
    None
}

fn read_hglobal_bytes(hglobal: windows::Win32::Foundation::HGLOBAL) -> Option<Vec<u8>> {
    if hglobal.0.is_null() {
        return None;
    }
    unsafe {
        let size = GlobalSize(hglobal);
        if size == 0 || size > 64 * 1024 * 1024 {
            return None;
        }
        let ptr = GlobalLock(hglobal) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(hglobal);
        Some(bytes)
    }
}

fn read_istream_bytes(stream: &IStream) -> Option<Vec<u8>> {
    const MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;
    let mut out = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let mut read = 0u32;
        let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read)) };
        if hr.is_err() {
            return None;
        }
        if read == 0 {
            break;
        }
        if out.len() + read as usize > MAX_STREAM_BYTES {
            return None;
        }
        out.extend_from_slice(&buf[..read as usize]);
    }
    (!out.is_empty()).then_some(out)
}

fn read_hglobal_format(data: &IDataObject, cf: u16, lindex: i32) -> Option<Vec<u8>> {
    unsafe {
        let mut medium = data.GetData(&format_etc(cf, TYMED_HGLOBAL.0 as u32, lindex)).ok()?;
        let bytes = (medium.tymed == TYMED_HGLOBAL.0 as u32)
            .then(|| read_hglobal_bytes(medium.u.hGlobal))
            .flatten();
        ReleaseStgMedium(&mut medium);
        bytes
    }
}

fn read_bytes_format(data: &IDataObject, cf: u16, lindex: i32) -> Option<Vec<u8>> {
    let tymeds = TYMED_HGLOBAL.0 as u32 | TYMED_ISTREAM.0 as u32;
    unsafe {
        let mut medium = data.GetData(&format_etc(cf, tymeds, lindex)).ok()?;
        let bytes = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            read_hglobal_bytes(medium.u.hGlobal)
        } else if medium.tymed == TYMED_ISTREAM.0 as u32 {
            medium.u.pstm.as_ref().and_then(read_istream_bytes)
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        bytes
    }
}

fn extract_gdi_bitmap(data: &IDataObject) -> Option<PathBuf> {
    unsafe {
        let mut medium = data.GetData(&format_etc(CF_BITMAP.0, TYMED_GDI.0 as u32, -1)).ok()?;
        let saved = if medium.tymed == TYMED_GDI.0 as u32 && !medium.u.hBitmap.0.is_null() {
            shelf::next_dropped_path("png")
                .ok()
                .and_then(|dest| {
                    shelf::save_hbitmap_to_png(HBITMAP(medium.u.hBitmap.0), &dest)
                        .ok()
                        .map(|()| dest)
                })
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        saved
    }
}

fn extract_virtual_files(data: &IDataObject) -> Vec<PathBuf> {
    let Some(fgd_bytes) = read_hglobal_format(data, cf_fgd_w(), -1) else {
        return Vec::new();
    };
    if fgd_bytes.len() < std::mem::size_of::<FILEGROUPDESCRIPTORW>() {
        return Vec::new();
    }
    let count = u32::from_le_bytes([fgd_bytes[0], fgd_bytes[1], fgd_bytes[2], fgd_bytes[3]]) as usize;
    let max_items = count.min(20);
    let desc_size = std::mem::size_of::<windows::Win32::UI::Shell::FILEDESCRIPTORW>();
    let mut saved = Vec::new();

    for idx in 0..max_items {
        let offset = 4 + idx * desc_size;
        if offset + desc_size > fgd_bytes.len() {
            break;
        }
        // `cFileName: [u16; 260]` occupies the trailing 520 bytes of `FILEDESCRIPTORW`.
        let name_bytes = &fgd_bytes[offset + desc_size - 520..offset + desc_size];
        let mut units = Vec::with_capacity(260);
        for chunk in name_bytes.chunks_exact(2) {
            let u = u16::from_le_bytes([chunk[0], chunk[1]]);
            if u == 0 {
                break;
            }
            units.push(u);
        }
        let file_name = String::from_utf16_lossy(&units);
        let suggested = (!file_name.trim().is_empty()).then_some(file_name.as_str());
        if let Some(bytes) = read_bytes_format(data, cf_file_contents(), idx as i32) {
            if let Ok(path) = shelf::save_dropped_bytes(suggested, None, &bytes) {
                saved.push(path);
            }
        }
    }
    saved
}

fn extract_html_image_url(data: &IDataObject) -> Option<String> {
    let raw = read_hglobal_format(data, cf_html(), -1)?;
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let html = String::from_utf8_lossy(&raw[..end]);
    extract_image_url_from_html(&html)
}

fn extract_locator_url(data: &IDataObject) -> Option<String> {
    if let Some(bytes) = read_hglobal_format(data, cf_url_w(), -1) {
        let text = decode_wide_text(&bytes);
        let s = text.trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    if let Some(bytes) = read_hglobal_format(data, cf_url_a(), -1) {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let s = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn decode_wide_text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn extract_image_url_from_html(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut scan = 0usize;
    while let Some(rel) = lower[scan..].find("<img") {
        let tag_start = scan + rel;
        let Some(tag_rel_end) = lower[tag_start..].find('>') else {
            break;
        };
        let tag = &html[tag_start..tag_start + tag_rel_end + 1];
        let tag_low = &lower[tag_start..tag_start + tag_rel_end + 1];
        for (pat, quote) in [("src=\"", '"'), ("src='", '\'')] {
            if let Some(src_pos) = tag_low.find(pat) {
                let val_start = src_pos + pat.len();
                if let Some(val_rel_end) = tag[val_start..].find(quote) {
                    let unescaped = unescape_html_entities(tag[val_start..val_start + val_rel_end].trim());
                    let low = unescaped.to_ascii_lowercase();
                    if low.starts_with("https://")
                        || low.starts_with("http://")
                        || low.starts_with("data:image/")
                        || low.starts_with("file:///")
                    {
                        return Some(unescaped);
                    }
                }
            }
        }
        scan = tag_start + tag_rel_end + 1;
    }
    None
}

fn unescape_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn is_droppable_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("file:///") || lower.starts_with("data:image/") {
        return true;
    }
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return false;
    }
    let path_only = lower.split(['?', '#']).next().unwrap_or(&lower);
    let image_or_doc_ext = [
        ".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp", ".avif", ".svg", ".ico", ".pdf",
    ]
    .iter()
    .any(|ext| path_only.ends_with(ext));
    if image_or_doc_ext {
        return true;
    }
    lower.contains("cdn.discordapp.com/attachments/")
        || lower.contains("media.discordapp.net/attachments/")
        || lower.contains("images-ext")
        || lower.contains("format=png")
        || lower.contains("format=jpg")
        || lower.contains("format=jpeg")
        || lower.contains("format=webp")
}

fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url
        .trim()
        .strip_prefix("file:///")
        .or_else(|| url.trim().strip_prefix("FILE:///"))?;
    let mut bytes = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        bytes.push(if raw[i] == b'/' { b'\\' } else { raw[i] });
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    (!decoded.is_empty()).then(|| PathBuf::from(decoded))
}

fn dropped_files(data: &IDataObject) -> Option<Vec<PathBuf>> {
    unsafe {
        let mut medium = data.GetData(&file_format()).ok()?;
        let paths = (medium.tymed == TYMED_HGLOBAL.0 as u32)
            .then(|| paths_from_hdrop(HDROP(medium.u.hGlobal.0)));
        ReleaseStgMedium(&mut medium);
        paths
    }
}

pub fn paths_from_hdrop(hdrop: HDROP) -> Vec<PathBuf> {
    if hdrop.0.is_null() {
        return Vec::new();
    }

    unsafe {
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        (0..count)
            .filter_map(|index| {
                let len = DragQueryFileW(hdrop, index, None);
                let mut path = vec![0u16; len as usize + 1];
                let len = DragQueryFileW(hdrop, index, Some(&mut path));
                (len > 0).then(|| PathBuf::from(OsString::from_wide(&path[..len as usize])))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

    #[test]
    fn shell_drag_exposes_a_real_file_to_drop_targets() {
        let path = std::env::current_exe().unwrap();
        unsafe { OleInitialize(None) }.unwrap();
        let files = shell_file_data(path.to_str().unwrap())
            .ok()
            .and_then(|data| dropped_files(&data));
        unsafe { OleUninitialize() };
        assert_eq!(files, Some(vec![path]));
    }

    #[test]
    fn html_image_extraction_and_url_drop_filters_handle_discord_and_local_images() {
        let discord_html = r#"Version:0.9
StartHTML:00000100
<!--StartFragment--><img src="https://media.discordapp.net/attachments/123/456/esp32.jpg?ex=11&amp;is=22&amp;hm=33" alt="image"><!--EndFragment-->"#;
        let extracted = extract_image_url_from_html(discord_html).unwrap();
        assert_eq!(
            extracted,
            "https://media.discordapp.net/attachments/123/456/esp32.jpg?ex=11&is=22&hm=33"
        );
        assert!(is_droppable_url(&extracted));
        assert!(!is_droppable_url("https://discord.com/channels/123/456"));
        assert!(is_droppable_url("data:image/png;base64,iVBORw0KGgo="));

        assert_eq!(
            file_url_to_path("file:///C:/Users/demo/My%20Board.png"),
            Some(PathBuf::from(r"C:\Users\demo\My Board.png"))
        );

        // Browser image drags often offer only DROPEFFECT_LINK or DROPEFFECT_COPY | DROPEFFECT_LINK
        let mut link_only = DROPEFFECT_LINK;
        assert!(set_drop_effect(&mut link_only, SHELF_DROP_EFFECTS));
        assert_eq!(link_only, DROPEFFECT_LINK);

        let mut copy_and_link = DROPEFFECT_COPY | DROPEFFECT_LINK;
        assert!(set_drop_effect(&mut copy_and_link, SHELF_DROP_EFFECTS));
        assert_eq!(copy_and_link, DROPEFFECT_COPY);
    }

    #[test]
    fn selected_text_keeps_unicode_and_newlines_and_never_moves_source() {
        let selection = "  Tiếng Việt 🗒\r\nDòng thứ hai ";
        let encoded: Vec<u8> = selection.encode_utf16().chain([0, 0x0041])
            .flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_wide_text(&encoded), selection);
        let mut offered = DROPEFFECT_MOVE | DROPEFFECT_COPY;
        assert!(set_drop_effect(&mut offered, DROPEFFECT_COPY));
        assert_eq!(offered, DROPEFFECT_COPY);
        let mut move_only = DROPEFFECT_MOVE;
        assert!(!set_drop_effect(&mut move_only, DROPEFFECT_COPY));
        assert_eq!(move_only, DROPEFFECT_NONE);
    }
}
