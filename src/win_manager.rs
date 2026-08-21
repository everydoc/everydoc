//! Window manager: multi-window registry, single-instance IPC, "activate most recent window".
//!
//! - Registry tracks every search window (Weak ref + HWND + last-hidden timestamp).
//! - Single instance via named mutex; a second launch posts a registered message to a
//!   hidden top-level IPC window of the first instance, which activates the most recent window.
//! - "Most recent" = topmost visible window in z-order (covers normal / covered / minimized);
//!   if all windows are hidden to tray, the most recently hidden one wins.
//! - White-flash prevention on restore: each window is subclassed to erase its
//!   GDI surface with the app background color, and tray/taskbar restores cloak
//!   the window until the renderer has presented its first frame.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, RECT, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect};
use windows_sys::Win32::System::Threading::{AttachThreadInput, CreateMutexW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_MENU};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::MainWindow;

// ===== Window registry =====

// ===== White-flash prevention on restore =====

/// Window background color. Keep in sync with `background: #1a1a28` in ui/main.slint.
/// COLORREF byte layout is 0x00BBGGRR.
const WINDOW_BG_COLORREF: u32 = 0x00_28_1a_1a;

const BG_ERASE_SUBCLASS_ID: usize = 0x4556_4F43;

/// Two complementary defenses against the white flash when the window becomes
/// visible again:
///
/// 1. `WM_ERASEBKGND` (this subclass): winit registers its window class with a
///    NULL background brush, so the GDI surface starts out white. Before the GPU
///    has presented its first frame, that surface is what DWM composes. Fill it
///    with the app's background color instead. This covers every show path,
///    including restoring from the taskbar, which never goes through our code.
///
/// 2. DWM cloaking (see `set_cloaked`): while a window is minimized, its
///    swap-chain buffers may be discarded; on restore the undefined (often
///    white) buffer would be composited for a few frames until wgpu presents.
///    A cloaked window is excluded from composition entirely (but keeps its
///    taskbar button), so nothing can flash.
unsafe extern "system" fn dark_background_subclass_proc(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
    _subclass_id: usize,
    _ref_data: usize,
) -> isize {
    if msg == WM_ERASEBKGND {
        let mut rc: RECT = std::mem::zeroed();
        if GetClientRect(hwnd, &mut rc) != 0 {
            let brush = CreateSolidBrush(WINDOW_BG_COLORREF);
            if !brush.is_null() {
                FillRect(wparam as *mut c_void, &rc, brush);
                DeleteObject(brush);
            }
        }
        return 1; // background erased
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// Install the WM_ERASEBKGND subclass. Idempotent: re-installing on an already
/// subclassed window just replaces the proc.
/// winit may destroy and recreate the native window across hide()/show() cycles,
/// which silently drops the subclass — callers must re-install whenever they
/// touch the window.
fn install_dark_erase(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        SetWindowSubclass(
            hwnd as *mut c_void,
            Some(dark_background_subclass_proc),
            BG_ERASE_SUBCLASS_ID,
            0,
        );
    }
}

/// Exclude a window from DWM composition (cloaked) or include it again.
/// A cloaked window is invisible but keeps its taskbar button and focus ability.
fn set_cloaked(hwnd: *mut c_void, cloaked: bool) {
    let value: i32 = if cloaked { 1 } else { 0 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK as u32,
            &value as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

struct WindowEntry {
    weak: slint::Weak<MainWindow>,
    hwnd: isize, // 0 = unknown (handle not ready)
    last_hidden: Option<Instant>,
}

static WINDOWS: Mutex<Vec<WindowEntry>> = Mutex::new(Vec::new());

/// Extract Win32 HWND from a slint window (0 on failure / not yet created)
pub fn slint_hwnd(window: &slint::Window) -> isize {
    let handle = window.window_handle();
    if let Ok(raw) = handle.window_handle() {
        if let RawWindowHandle::Win32(h) = raw.as_raw() {
            return h.hwnd.get();
        }
    }
    0
}

/// Register a search window (HWND must already exist)
fn register_window(app: &MainWindow) {
    let hwnd = slint_hwnd(app.window());
    if hwnd == 0 {
        return;
    }
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    // Avoid duplicate registration
    if windows.iter().any(|e| e.hwnd == hwnd) {
        return;
    }
    windows.push(WindowEntry {
        weak: app.as_weak(),
        hwnd,
        last_hidden: None,
    });
    // Dark erase subclass: no white flash when this window becomes visible again
    install_dark_erase(hwnd);
    println!("[window] Registered window hwnd=0x{:x}, total {}", hwnd, windows.len());
}

/// Register a window once its native handle exists.
/// The winit window is created only after the first event loop iteration following show(),
/// so retry briefly (100ms interval, up to ~3s).
pub fn register_window_deferred(app_weak: slint::Weak<MainWindow>) {
    let timer = std::rc::Rc::new(slint::Timer::default());
    let timer_clone = std::rc::Rc::clone(&timer);
    let attempts = std::cell::Cell::new(0u32);
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(100),
        move || {
            attempts.set(attempts.get() + 1);
            let done = match app_weak.upgrade() {
                Some(app) => {
                    if slint_hwnd(app.window()) != 0 {
                        register_window(&app);
                        true
                    } else {
                        attempts.get() >= 30
                    }
                }
                None => true, // window gone
            };
            if done {
                timer_clone.stop();
            }
        },
    );
    // Timer must outlive registration; stop makes the leak harmless
    std::mem::forget(timer);
}

/// Record the moment a window is hidden to tray (for "most recent" ordering)
pub fn mark_hidden(app: &MainWindow) {
    let hwnd = slint_hwnd(app.window());
    if hwnd == 0 {
        return;
    }
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = windows.iter_mut().find(|e| e.hwnd == hwnd) {
        e.last_hidden = Some(Instant::now());
    }
}

/// Run a closure on every alive window (lock released before callbacks)
pub fn for_each_window(mut f: impl FnMut(&MainWindow)) {
    let apps: Vec<MainWindow> = {
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|e| e.weak.upgrade().is_some());
        windows.iter().filter_map(|e| e.weak.upgrade()).collect()
    };
    for app in &apps {
        f(app);
    }
}

/// Topmost of our windows in z-order that is visible (minimized counts as visible)
unsafe fn topmost_visible(hwnds: &[isize]) -> Option<isize> {
    let mut hwnd = GetTopWindow(std::ptr::null_mut());
    while !hwnd.is_null() {
        let v = hwnd as isize;
        if hwnds.contains(&v) && IsWindowVisible(hwnd) != 0 {
            return Some(v);
        }
        hwnd = GetWindow(hwnd, GW_HWNDNEXT);
    }
    None
}

/// Resolve the most recently used window:
/// 1. topmost visible window in z-order (covers normal / covered / minimized-to-taskbar)
/// 2. else the most recently hidden one (all windows in tray)
/// Clears the hidden marker of the chosen window. Returns a weak ref.
fn resolve_target_window() -> Option<slint::Weak<MainWindow>> {
    let entries: Vec<(slint::Weak<MainWindow>, isize, Option<Instant>)> = {
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|e| e.weak.upgrade().is_some());
        windows
            .iter()
            .map(|e| (e.weak.clone(), e.hwnd, e.last_hidden))
            .collect()
    };
    if entries.is_empty() {
        return None;
    }

    let hwnds: Vec<isize> = entries.iter().map(|e| e.1).filter(|h| *h != 0).collect();
    let target_hwnd = unsafe { topmost_visible(&hwnds) }
        .or_else(|| {
            entries
                .iter()
                .filter(|e| e.1 != 0 && e.2.is_some())
                .max_by_key(|e| e.2.unwrap())
                .map(|e| e.1)
        })
        .unwrap_or(entries[0].1);

    // Clear hidden marker
    {
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = windows.iter_mut().find(|e| e.hwnd == target_hwnd) {
            e.last_hidden = None;
        }
    }

    entries
        .iter()
        .find(|e| e.1 == target_hwnd)
        .map(|(weak, _, _)| weak.clone())
}

/// Show + foreground a window and focus its search box.
/// Cloaks the window while it transitions from minimized/hidden to visible so the
/// undefined swap-chain content during those first frames is never composited.
fn activate_window(weak: &slint::Weak<MainWindow>) {
    let Some(app) = weak.upgrade() else {
        return;
    };
    let mut hwnd = slint_hwnd(app.window());

    // Re-install the subclass: the native window may have been recreated since
    // registration (winit destroys it while hidden), which drops the subclass.
    install_dark_erase(hwnd);

    let mut cloaked = false;

    // Native restore first, independent of any state cached in the slint/winit
    // layers: if the window is iconic or hidden, cloak it BEFORE making it
    // visible so DWM never composites the stale/undefined surface.
    if hwnd != 0 {
        unsafe {
            let ptr = hwnd as *mut c_void;
            let iconic = IsIconic(ptr) != 0;
            let hidden = IsWindowVisible(ptr) == 0;
            println!(
                "[window] activate: hwnd=0x{:x} iconic={} visible={}",
                hwnd,
                iconic,
                !hidden
            );
            if iconic || hidden {
                set_cloaked(ptr, true);
                cloaked = true;
                if iconic {
                    ShowWindow(ptr, SW_RESTORE);
                    // Some winit/slint state combinations can leave the window
                    // iconic right after the first call; retry once so the
                    // restore is deterministic.
                    if IsIconic(ptr) != 0 {
                        ShowWindow(ptr, SW_RESTORE);
                    }
                } else {
                    ShowWindow(ptr, SW_SHOW);
                }
            }
        }
    }

    // Sync slint-side state BEFORE show(): show() internally runs
    // update_window_properties(), which re-applies a stale `minimized` flag to
    // the winit window (ShowWindow(SW_MINIMIZE)) if it is still set, undoing the
    // native restore above. Clearing it first makes the order deterministic.
    app.window().set_minimized(false);
    let _ = app.window().show();

    // show() may have recreated the native window (hidden windows get destroyed
    // by winit) — pick up the new handle and cloak the fresh surface too.
    if hwnd == 0 {
        hwnd = slint_hwnd(app.window());
        if hwnd != 0 {
            install_dark_erase(hwnd);
            set_cloaked(hwnd as *mut c_void, true);
            cloaked = true;
        }
    }

    if hwnd != 0 {
        bring_hwnd_to_foreground(hwnd as *mut c_void);
    }
    // Render a frame right away instead of waiting for the next event-loop tick.
    app.window().request_redraw();
    app.invoke_focus_search();

    // Un-cloak after the renderer has had time to present the first frame.
    // 50ms ≈ 3 compositor frames; increase if the flash persists.
    if cloaked && hwnd != 0 {
        let ptr = hwnd as *mut c_void;
        slint::Timer::single_shot(std::time::Duration::from_millis(50), move || {
            set_cloaked(ptr, false);
        });
    }
}

/// Activate the most recently used window (plain activation, no search).
pub fn activate_most_recent() {
    if let Some(weak) = resolve_target_window() {
        activate_window(&weak);
    }
}

/// Bring a specific HWND to foreground via AttachThreadInput
pub fn bring_hwnd_to_foreground(hwnd: *mut c_void) {
    if hwnd.is_null() {
        return;
    }
    unsafe {
        // Restore FIRST: a window minimized via a taskbar-button click keeps its
        // foreground status while iconic, so the check below would wrongly
        // conclude there is nothing to do and leave the window minimized.
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }

        let foreground = GetForegroundWindow();
        if foreground == hwnd {
            return; // already foreground
        }

        let fg_thread = GetWindowThreadProcessId(foreground, std::ptr::null_mut());
        let target_thread = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());

        // AttachThreadInput bypasses the SetForegroundWindow restriction by
        // sharing the foreground thread's input queue with this thread.
        if fg_thread != target_thread && fg_thread != 0 {
            AttachThreadInput(fg_thread, target_thread, 1);
            AttachThreadInput(target_thread, fg_thread, 1);
        }

        // SW_RESTORE would also un-maximize a maximized window; only use it for
        // actually-minimized windows (handled above).
        ShowWindow(hwnd, SW_SHOW);

        // Raise the window in the z-order too, so it comes above any window
        // overlapping it even if the foreground lock blocks a full activation.
        let _ = BringWindowToTop(hwnd);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );

        // The OS only lets a process set the foreground window when it received
        // the last input event; right after a tray double-click that belongs to
        // the shell, so the call above may be refused. Synthesizing an ALT
        // press/release is the classic, reliable workaround — do that, then
        // retry the activation.
        if SetForegroundWindow(hwnd) == 0 {
            keybd_event(VK_MENU as u8, 0, 0, 0);
            keybd_event(VK_MENU as u8, 0, KEYEVENTF_KEYUP, 0);
            let _ = SetForegroundWindow(hwnd);
        }

        if fg_thread != target_thread && fg_thread != 0 {
            AttachThreadInput(fg_thread, target_thread, 0);
            AttachThreadInput(target_thread, fg_thread, 0);
        }
    }
}

// ===== Single instance (named mutex + hidden IPC window) =====

const MUTEX_NAME: &str = "Local\\EveryDocSingleInstanceMutex";
const IPC_CLASS_NAME: &str = "EveryDocIPCWindow";
const ACTIVATE_MSG_NAME: &str = "EveryDocActivateMostRecentWindow";

static ACTIVATE_MSG_ID: AtomicU32 = AtomicU32::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Try to become the single instance. Returns true if this is the first instance.
/// The mutex handle is intentionally leaked (kept alive until process exit).
pub fn acquire_single_instance() -> bool {
    unsafe {
        let name = wide(MUTEX_NAME);
        let h = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if h.is_null() {
            eprintln!("[single-instance] Failed to create mutex, continuing as first instance");
            return true;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(h);
            return false;
        }
        true
    }
}

/// Second instance: ask the first instance to activate its most recent window, then exit.
/// Retries briefly in case the first instance is still starting up.
pub fn notify_first_instance_and_exit() -> ! {
    unsafe {
        let msg_name = wide(ACTIVATE_MSG_NAME);
        let msg_id = RegisterWindowMessageW(msg_name.as_ptr());
        let class = wide(IPC_CLASS_NAME);
        let mut notified = false;
        for _ in 0..30 {
            let hwnd = FindWindowW(class.as_ptr(), std::ptr::null());
            if !hwnd.is_null() && msg_id != 0 {
                PostMessageW(hwnd, msg_id, 0, 0);
                notified = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if !notified {
            eprintln!("[single-instance] First-instance IPC window not found, exiting");
        }
    }
    std::process::exit(0);
}

/// IPC window proc: on activate message, forward to slint event loop
unsafe extern "system" fn ipc_window_proc(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    let activate = ACTIVATE_MSG_ID.load(Ordering::Acquire);
    if activate != 0 && msg == activate {
        let _ = slint::invoke_from_event_loop(activate_most_recent);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Start the IPC listener thread (hidden top-level window, findable via FindWindowW)
pub fn start_ipc_listener() {
    std::thread::spawn(|| unsafe {
        let class = wide(IPC_CLASS_NAME);
        let msg_name = wide(ACTIVATE_MSG_NAME);
        let msg_id = RegisterWindowMessageW(msg_name.as_ptr());
        ACTIVATE_MSG_ID.store(msg_id, Ordering::Release);

        let mut wc: WNDCLASSEXW = std::mem::zeroed();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(ipc_window_proc);
        wc.lpszClassName = class.as_ptr();

        if RegisterClassExW(&wc) == 0 {
            eprintln!("[single-instance] Failed to register IPC window class");
            return;
        }

        // Top-level (parent = NULL) so FindWindowW can locate it; never shown
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0, // WS_OVERLAPPED, no WS_VISIBLE
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            eprintln!("[single-instance] Failed to create IPC window");
            return;
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}
