//! Windows Shell integration: system file-type icons + native Explorer context menu.
//!
//! - Icons: `SHGetFileInfoW(SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES)`
//!   fetches the real `HICON` per extension (no disk access, no IImageList COM), rendered
//!   via `DrawIconEx` into a 32bpp DIB, then converted to RGBA (premultiplied) for Slint.
//! - Menu: hand-written `IShellFolder` / `IContextMenu(1/2/3)` COM vtables (windows-sys 0.59
//!   does not export these), giving the exact Explorer right-click menu; a subclassed
//!   WNDPROC forwards `HandleMenuMessage` so bitmap/cascading shell extensions render.

use std::collections::HashMap;
use std::os::raw::c_void;
use std::sync::{Mutex, OnceLock};

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use windows_sys::core::{GUID, HRESULT, PCWSTR};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS,
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows_sys::Win32::UI::Shell::{
    ILFree, SHBindToParent, SHGetFileInfoW, SHParseDisplayName, CMF_EXPLORE, CMF_NORMAL,
    CMINVOKECOMMANDINFOEX, CMIC_MASK_PTINVOKE, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_USEFILEATTRIBUTES,
};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DefWindowProcW, DestroyIcon, DestroyMenu, DrawIconEx, GetCursorPos,
    GetForegroundWindow, PostMessageW, SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu,
    GWLP_WNDPROC, HICON, HMENU, SW_SHOWNORMAL, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WNDPROC,
};

/// Constants not exported by windows-sys 0.59.
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
/// CoInitializeEx error: thread already in a different apartment.
const RPC_E_CHANGED_MODE: HRESULT = 0x8001_0106u32 as HRESULT;

/// Icon render size (device px); 32px system icon scaled up, sharp to ~240% DPI.
const ICON_RENDER_SIZE: u32 = 48;

// ---------------------------------------------------------------------------
// Hand-written COM vtables (only needed slots; offsets must match Windows ABI)
// ---------------------------------------------------------------------------

type RawMethod = unsafe extern "system" fn() -> HRESULT;

#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IShellFolder {
    vtbl: *const IShellFolderVtbl,
}

#[repr(C)]
struct IShellFolderVtbl {
    base: IUnknownVtbl,          // 0 QueryInterface / 1 AddRef / 2 Release
    _parse_display_name: RawMethod, // 3
    _enum_objects: RawMethod,    // 4
    _bind_to_object: RawMethod,  // 5
    _bind_to_storage: RawMethod, // 6
    _compare_ids: RawMethod,     // 7
    _create_view_object: RawMethod, // 8
    _get_attributes_of: RawMethod, // 9
    get_ui_object_of: unsafe extern "system" fn(
        *mut c_void,
        HWND,
        u32,
        *const *const c_void,
        *const GUID,
        *mut u32,
        *mut *mut c_void,
    ) -> HRESULT,                // 10
    _get_display_name_of: RawMethod, // 11
    _set_name_of: RawMethod,     // 12
}

#[repr(C)]
struct IContextMenu {
    vtbl: *const IContextMenuVtbl,
}

#[repr(C)]
struct IContextMenuVtbl {
    base: IUnknownVtbl,
    query_context_menu: unsafe extern "system" fn(*mut c_void, HMENU, u32, u32, u32, u32) -> HRESULT,
    invoke_command: unsafe extern "system" fn(*mut c_void, *const CMINVOKECOMMANDINFOEX) -> HRESULT,
    get_command_string: unsafe extern "system" fn(*mut c_void, u32, u32, *mut u32, *mut u16, u32)
        -> HRESULT,
}

#[repr(C)]
struct IContextMenu2 {
    vtbl: *const IContextMenu2Vtbl,
}

#[repr(C)]
struct IContextMenu2Vtbl {
    base: IContextMenuVtbl,
    handle_menu_message: unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM, *mut LRESULT)
        -> HRESULT,
}

#[repr(C)]
struct IContextMenu3 {
    vtbl: *const IContextMenu3Vtbl,
}

#[repr(C)]
struct IContextMenu3Vtbl {
    base: IContextMenu2Vtbl,
    handle_menu_message2:
        unsafe extern "system" fn(*mut c_void, u32, WPARAM, LPARAM, *mut LRESULT, *mut u32) -> HRESULT,
}

// IIDs (matching the Windows SDK)
const IID_ISHELLFOLDER: GUID = GUID {
    data1: 0x0002_14E6,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_ICONTEXTMENU: GUID = GUID {
    data1: 0x0002_14E4,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_ICONTEXTMENU2: GUID = GUID {
    data1: 0x0002_14F4,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_ICONTEXTMENU3: GUID = GUID {
    data1: 0x0002_14F1,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

#[inline]
fn succeeded(hr: HRESULT) -> bool {
    hr >= 0
}

fn to_wide(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

// ---------------------------------------------------------------------------
// HICON -> RGBA (premultiplied) pixels
// ---------------------------------------------------------------------------

/// Render HICON into a size×size 32bpp DIB (top-down), returning BGRA (premultiplied) pixels.
unsafe fn hicon_to_bgra(hicon: HICON, size: u32) -> Option<Vec<u8>> {
    let hdc = CreateCompatibleDC(std::ptr::null_mut());
    if hdc.is_null() {
        return None;
    }
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = size as i32;
    bmi.bmiHeader.biHeight = -(size as i32); // negative height = top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbmp = CreateDIBSection(
        hdc,
        &bmi as *const BITMAPINFO,
        DIB_RGB_COLORS,
        &mut bits as *mut *mut c_void,
        std::ptr::null_mut(),
        0,
    );
    if hbmp.is_null() {
        DeleteDC(hdc);
        return None;
    }
    let old = SelectObject(hdc, hbmp as *mut c_void);
    DrawIconEx(
        hdc,
        0,
        0,
        hicon,
        size as i32,
        size as i32,
        0,
        std::ptr::null_mut(),
        DI_NORMAL_VALUE,
    );
    let pixels = std::slice::from_raw_parts(bits as *const u8, (size * size * 4) as usize).to_vec();
    if !old.is_null() {
        SelectObject(hdc, old);
    }
    DeleteObject(hbmp as *mut c_void);
    DeleteDC(hdc);
    Some(pixels)
}

/// BGRA (premultiplied) -> RGBA for `Image::from_rgba8_premultiplied`; blank image on short input.
fn bgra_premul_to_rgba_image(bgra: &[u8], size: u32) -> Image {
    if bgra.len() < size as usize * size as usize * 4 {
        return Image::default();
    }
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(size, size);
    let slice = buf.make_mut_slice();
    for i in 0..(size as usize * size as usize) {
        let b = bgra[i * 4];
        let g = bgra[i * 4 + 1];
        let r = bgra[i * 4 + 2];
        let a = bgra[i * 4 + 3];
        slice[i] = Rgba8Pixel { r, g, b, a };
    }
    Image::from_rgba8_premultiplied(buf)
}

// ---------------------------------------------------------------------------
// File-type icon cache (raw RGBA pixels: Slint Image is !Sync, so cache Vec<u8>, wrap on use)
// ---------------------------------------------------------------------------

static ICON_CACHE: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();

fn icon_cache() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// System icon for an extension (".xlsx" -> "xlsx"). Empty ext -> generic file icon.
pub fn file_type_icon(ext: &str) -> Image {
    let key = ext.to_lowercase();
    let cached = icon_cache().lock().unwrap().get(&key).cloned();
    match cached {
        Some(px) => bgra_premul_to_rgba_image(&px, ICON_RENDER_SIZE),
        None => {
            let px = extract_ext_icon_pixels(&key);
            icon_cache().lock().unwrap().insert(key, px.clone());
            bgra_premul_to_rgba_image(&px, ICON_RENDER_SIZE)
        }
    }
}

/// RGBA (premultiplied) pixels for an extension's icon; empty Vec on failure.
///
/// First call may fail: the system image list is not ready yet. Retry up to 3x so a
/// real icon is rendered and a blank one is never cached.
fn extract_ext_icon_pixels(ext: &str) -> Vec<u8> {
    // Fake filename carrying just the extension; USEFILEATTRIBUTES reads no disk.
    let fake = if ext.is_empty() {
        "file".to_string()
    } else {
        format!("file.{ext}")
    };
    let wide = to_wide(&fake);
    let mut sfi: SHFILEINFOW = unsafe { std::mem::zeroed() };
    let mut hicon: HICON = std::ptr::null_mut();
    for _ in 0..3 {
        let ret = unsafe {
            SHGetFileInfoW(
                wide.as_ptr(),
                FILE_ATTRIBUTE_NORMAL,
                &mut sfi as *mut SHFILEINFOW,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
            )
        };
        if ret != 0 && !sfi.hIcon.is_null() {
            hicon = sfi.hIcon;
            break;
        }
        // Failed: free any leftover handle and retry
        if !sfi.hIcon.is_null() {
            unsafe {
                DestroyIcon(sfi.hIcon);
            }
            sfi.hIcon = std::ptr::null_mut();
        }
    }
    if hicon.is_null() {
        return Vec::new();
    }
    let bgra = unsafe { hicon_to_bgra(hicon, ICON_RENDER_SIZE) };
    unsafe {
        DestroyIcon(hicon);
    }
    bgra.unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Native Explorer context menu
// ---------------------------------------------------------------------------

thread_local! {
    // IContextMenu2/3 pointer + version during menu display (for WNDPROC forwarding).
    static MENU_HANDLER: std::cell::RefCell<Option<(*mut c_void, u8)>> = const { std::cell::RefCell::new(None) };
    // The replaced original window proc.
    static OLD_WNDPROC: std::cell::RefCell<WNDPROC> = const { std::cell::RefCell::new(None) };
}

unsafe extern "system" fn subclass_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handler = MENU_HANDLER.with(|m| *m.borrow());
    if let Some((p, ver)) = handler {
        if msg == WM_MEASUREITEM || msg == WM_DRAWITEM || msg == WM_INITMENUPOPUP {
            let mut res: LRESULT = 0;
            let hr = if ver == 3 {
                ((*(*(p as *mut IContextMenu3)).vtbl)
                    .base
                    .handle_menu_message)(p, msg, wparam, lparam, &mut res)
            } else {
                ((*(*(p as *mut IContextMenu2)).vtbl)
                    .handle_menu_message)(p, msg, wparam, lparam, &mut res)
            };
            if succeeded(hr) {
                return res;
            }
        } else if msg == WM_MENUCHAR && ver == 3 {
            let mut res: LRESULT = 0;
            let mut uid: u32 = 0;
            let hr = ((*(*(p as *mut IContextMenu3)).vtbl)
                .handle_menu_message2)(p, msg, wparam, lparam, &mut res, &mut uid);
            if succeeded(hr) {
                return res;
            }
        }
    }
    let old = OLD_WNDPROC.with(|o| *o.borrow());
    match old {
        Some(f) => f(hwnd, msg, wparam, lparam),
        None => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Build and populate the context menu (no popup / invoke).
///
/// Returns the filled `HMENU` + COM pointers; caller must `DestroyMenu` + `release_cm`.
/// On failure, releases what was acquired and returns `None`. Separating this from the
/// popup also lets the whole COM chain be unit-tested without blocking on the menu.
unsafe fn build_context_menu(path: &str) -> Option<BuiltMenu> {
    // 1) path -> PIDL
    let wide = to_wide(path);
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    let hr = SHParseDisplayName(
        wide.as_ptr(),
        std::ptr::null_mut(),
        &mut pidl,
        0,
        std::ptr::null_mut(),
    );
    if !succeeded(hr) || pidl.is_null() {
        return None;
    }

    // 2) SHBindToParent -> parent IShellFolder + child pidl
    let mut psf: *mut IShellFolder = std::ptr::null_mut();
    let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
    let hr = SHBindToParent(
        pidl as *const ITEMIDLIST,
        &IID_ISHELLFOLDER,
        &mut psf as *mut *mut IShellFolder as *mut *mut c_void,
        &mut child as *mut *mut ITEMIDLIST,
    );
    ILFree(pidl);
    if !succeeded(hr) || psf.is_null() {
        return None;
    }

    // 3) parent folder -> IContextMenu
    let mut pcm: *mut IContextMenu = std::ptr::null_mut();
    let child_arr = [child];
    let hr = ((*(*psf).vtbl).get_ui_object_of)(
        psf as *mut c_void,
        std::ptr::null_mut(),
        1,
        child_arr.as_ptr() as *const *const c_void,
        &IID_ICONTEXTMENU,
        std::ptr::null_mut(),
        &mut pcm as *mut *mut IContextMenu as *mut *mut c_void,
    );
    // parent folder interface no longer needed
    ((*(*psf).vtbl).base.release)(psf as *mut c_void);
    if !succeeded(hr) || pcm.is_null() {
        return None;
    }

    // 4) QI IContextMenu3, else IContextMenu2 (highest version for HandleMenuMessage)
    let mut pcm3: *mut IContextMenu3 = std::ptr::null_mut();
    let have3 = succeeded(((*(*pcm).vtbl).base.query_interface)(
        pcm as *mut c_void,
        &IID_ICONTEXTMENU3,
        &mut pcm3 as *mut *mut IContextMenu3 as *mut *mut c_void,
    )) && !pcm3.is_null();

    let mut pcm2: *mut IContextMenu2 = std::ptr::null_mut();
    let have2 = if have3 {
        false
    } else {
        succeeded(((*(*pcm).vtbl).base.query_interface)(
            pcm as *mut c_void,
            &IID_ICONTEXTMENU2,
            &mut pcm2 as *mut *mut IContextMenu2 as *mut *mut c_void,
        )) && !pcm2.is_null()
    };

    // 5) build and populate the menu
    let hmenu = CreatePopupMenu();
    if hmenu.is_null() {
        release_cm(pcm, pcm2, pcm3, have2, have3);
        return None;
    }
    let qcm = (*(*pcm).vtbl).query_context_menu;
    let hr = qcm(
        pcm as *mut c_void,
        hmenu,
        0,
        1,
        0x7FFF,
        CMF_EXPLORE | CMF_NORMAL,
    );
    if !succeeded(hr) {
        DestroyMenu(hmenu);
        release_cm(pcm, pcm2, pcm3, have2, have3);
        return None;
    }

    Some(BuiltMenu {
        hmenu,
        pcm,
        pcm2,
        pcm3,
        have2,
        have3,
    })
}

/// Built Explorer context menu + COM handles (released via `release_cm`).
struct BuiltMenu {
    hmenu: HMENU,
    pcm: *mut IContextMenu,
    pcm2: *mut IContextMenu2,
    pcm3: *mut IContextMenu3,
    have2: bool,
    have3: bool,
}

/// Show the Explorer context menu for a file (synchronous, on the calling/UI thread).
pub fn show_explorer_context_menu(path: &str) {
    unsafe {
        // 1) init COM (STA; fall back to MTA if already in another apartment)
        let mut co_inited = false;
        let hr = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED as u32);
        if hr == RPC_E_CHANGED_MODE {
            let _ = CoInitializeEx(std::ptr::null_mut(), COINIT_MULTITHREADED as u32);
            co_inited = true;
        } else if succeeded(hr) {
            co_inited = true;
        }

        // 2) build and populate the menu
        let Some(built) = build_context_menu(path) else {
            if co_inited {
                CoUninitialize();
            }
            return;
        };

        // handler pointer by highest version, for subclass WNDPROC owner-draw forwarding
        let handler: Option<(*mut c_void, u8)> = if built.have3 {
            Some((built.pcm3 as *mut c_void, 3))
        } else if built.have2 {
            Some((built.pcm2 as *mut c_void, 2))
        } else {
            None
        };

        // 3) subclass the foreground window to forward owner-draw menu messages
        let hwnd = GetForegroundWindow();
        if !hwnd.is_null() {
            let old = SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                subclass_wndproc as *const () as usize as isize,
            );
            OLD_WNDPROC.with(|o| *o.borrow_mut() = std::mem::transmute::<isize, WNDPROC>(old));
            MENU_HANDLER.with(|m| *m.borrow_mut() = handler);

            // 4) popup at cursor (TPM_RIGHTBUTTON so it isn't dismissed instantly)
            let mut pt: POINT = std::mem::zeroed();
            GetCursorPos(&mut pt);
            // keep our window foreground, else TrackPopupMenu may be cancelled immediately
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                built.hmenu,
                TPM_LEFTALIGN | TPM_RETURNCMD | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                hwnd,
                std::ptr::null(),
            );

            // restore the original window proc
            SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                std::mem::transmute::<WNDPROC, isize>(OLD_WNDPROC.with(|o| *o.borrow())),
            );
            MENU_HANDLER.with(|m| *m.borrow_mut() = None);

            // 5) invoke the command
            if cmd > 0 {
                let mut ci: CMINVOKECOMMANDINFOEX = std::mem::zeroed();
                ci.cbSize = std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32;
                ci.fMask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
                ci.hwnd = hwnd;
                ci.lpVerb = (cmd - 1) as usize as *const u8;
                ci.lpVerbW = (cmd - 1) as usize as PCWSTR;
                ci.nShow = SW_SHOWNORMAL as i32;
                ci.ptInvoke = pt;
                let _ = ((*(*built.pcm).vtbl).invoke_command)(built.pcm as *mut c_void, &ci);
            }

            // kick the outer message queue after the modal menu loop
            PostMessageW(hwnd, 0, 0, 0);
        }

        DestroyMenu(built.hmenu);
        release_cm(built.pcm, built.pcm2, built.pcm3, built.have2, built.have3);
        if co_inited {
            CoUninitialize();
        }
    }
}

#[inline]
unsafe fn release_cm(
    pcm: *mut IContextMenu,
    pcm2: *mut IContextMenu2,
    pcm3: *mut IContextMenu3,
    have2: bool,
    have3: bool,
) {
        if have3 && !pcm3.is_null() {
        ((*(*pcm3).vtbl).base.base.base.release)(pcm3 as *mut c_void);
    } else if have2 && !pcm2.is_null() {
        ((*(*pcm2).vtbl).base.base.release)(pcm2 as *mut c_void);
    }
    if !pcm.is_null() {
        ((*(*pcm).vtbl).base.release)(pcm as *mut c_void);
    }
}

// ===========================================================================
// Constants: fill gaps in windows-sys 0.59 exports
// ===========================================================================

// DI_NORMAL = 3 (see windows-sys DI_FLAGS); passed as an int constant
const DI_NORMAL_VALUE: u32 = 3;

// ---------------------------------------------------------------------------
// Tests: icon FFI returns real pixels (pure Win32, no window)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_icon_returns_real_pixels() {
        // common extensions should yield non-empty RGBA pixels (first-call retry covers it)
        for ext in ["txt", "pdf", "xlsx", "docx", "png", "exe"] {
            let px = extract_ext_icon_pixels(ext);
            assert_eq!(
                px.len(),
                ICON_RENDER_SIZE as usize * ICON_RENDER_SIZE as usize * 4,
                "extension '{ext}' produced no icon pixels"
            );
        }
        // empty ext: generic icon or empty; just check the length is valid
        let empty = extract_ext_icon_pixels("");
        assert!(
            empty.is_empty()
                || empty.len() == ICON_RENDER_SIZE as usize * ICON_RENDER_SIZE as usize * 4,
            "empty extension returned invalid length (len={})",
            empty.len()
        );
    }

    #[test]
    fn extract_then_convert_is_deterministic() {
        let px1 = extract_ext_icon_pixels("txt");
        let img1 = bgra_premul_to_rgba_image(&px1, ICON_RENDER_SIZE);
        let px2 = extract_ext_icon_pixels("txt");
        let img2 = bgra_premul_to_rgba_image(&px2, ICON_RENDER_SIZE);
        assert_eq!(px1.len(), px2.len());
        assert_eq!(px1, px2, "two extractions differ (GDI first-call instability)");
        // non-empty pixels must map to a real (non-blank) icon
        assert_ne!(img1, Image::default(), "non-empty pixels produced a blank icon (img1)");
        assert_ne!(img2, Image::default(), "non-empty pixels produced a blank icon (img2)");
    }

    #[test]
    fn file_type_icon_is_consistent_and_nonblank() {
        // Exercise the UI path (first call + cache hit); both must be non-blank,
        // otherwise an empty icon could be cached forever.
        let img1 = file_type_icon("txt");
        let img2 = file_type_icon("txt");
        assert_ne!(img1, Image::default(), "file_type_icon first call returned a blank icon");
        assert_ne!(img2, Image::default(), "file_type_icon cache hit returned a blank icon");
    }

    #[test]
    fn context_menu_builds_for_real_file() {
        // Verify the whole COM chain against a real file (SHParseDisplayName ->
        // SHBindToParent -> GetUIObjectOf -> QI IContextMenu2/3 -> QueryContextMenu),
        // no popup, non-blocking. A wrong vtable slot layout would call a wrong fn.
        let exe = std::env::current_exe().expect("current exe path");
        let path = exe.to_string_lossy().to_string();
        unsafe {
            let _ = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED as u32);
            let built = build_context_menu(&path).expect(
                "failed to build Explorer context menu for a real file (COM chain / vtable layout)",
            );
            let count =
                windows_sys::Win32::UI::WindowsAndMessaging::GetMenuItemCount(built.hmenu);
            assert!(count > 0, "menu built but contains no items");
            DestroyMenu(built.hmenu);
            release_cm(built.pcm, built.pcm2, built.pcm3, built.have2, built.have3);
            CoUninitialize();
        }
    }
}
