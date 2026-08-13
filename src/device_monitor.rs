//! Device change monitor: USB drive hotplug via RegisterDeviceNotification.
//! Falls back to 2s polling if window/notification registration fails.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

// Win32 constants
const WM_DEVICECHANGE: u32 = 0x0219;
const WM_QUIT: u32 = 0x0012;
const DBT_DEVICEARRIVAL: u32 = 0x8000;
const DBT_DEVICEQUERYREMOVE: u32 = 0x8001;  // Early warning: device about to be removed
const DBT_DEVICEREMOVECOMPLETE: u32 = 0x8004;
const DBT_DEVTYP_VOLUME: u32 = 2;           // Logical volume
const DEVICE_NOTIFY_WINDOW_HANDLE: u32 = 0; // Notify via window handle

/// DEV_BROADCAST_HDR header
#[repr(C)]
struct DevBroadcastHdr {
    dbch_size: u32,
    dbch_devicetype: u32,
    dbch_reserved: u32,
}

/// DEV_BROADCAST_VOLUME filter for RegisterDeviceNotification
#[repr(C)]
struct DevBroadcastVolume {
    dbcv_size: u32,
    dbcv_devicetype: u32,
    dbcv_reserved: u32,
    dbcv_unitmask: u32, // Bitmask: bit 0=A, 0xFFFFFFFF=all drives
    dbcv_flags: u16,    // 0=normal, 0x0001=removable, 0x0002=network
}

/// HWND_MESSAGE = (HWND)-3
const HWND_MESSAGE: *mut c_void = -3isize as *mut c_void;

// user32.dll externs
#[link(name = "user32")]
extern "system" {
    /// Register device notification → WM_DEVICECHANGE to hwnd
    fn RegisterDeviceNotificationW(
        hRecipient: *mut c_void,
        NotificationFilter: *const c_void,
        Flags: u32,
    ) -> *mut c_void;

    /// Unregister device notification
    fn UnregisterDeviceNotification(Handle: *mut c_void) -> i32;
}

// Cross-thread communication

/// Device change flag, set by window proc, read/cleared by sync thread
static DEVICE_CHANGED: AtomicBool = AtomicBool::new(false);

/// Monitor window handle for graceful shutdown via WM_QUIT
static MONITOR_HWND: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Check and clear device change flag
pub fn take_device_changed() -> bool {
    DEVICE_CHANGED.swap(false, Ordering::Acquire)
}

/// Set the device-change flag so the auto-sync thread runs a sync immediately.
/// Used e.g. by the "retry failed files" button in the fail-log dialog:
/// after clearing failure records, ask the sync thread to re-index right away.
pub fn notify_device_changed() {
    DEVICE_CHANGED.store(true, Ordering::Release);
}

/// Gracefully stop device monitor: send WM_QUIT to message window
pub fn stop_device_monitor() {
    let hwnd = MONITOR_HWND.swap(std::ptr::null_mut(), Ordering::Acquire);
    if !hwnd.is_null() {
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd, WM_QUIT, 0, 0);
        }
        // Brief pause for WM_QUIT
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Window may not exist (polling fallback), no cleanup
}

/// Window proc: handle device change notifications
unsafe extern "system" fn window_proc(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    if msg == WM_DEVICECHANGE {
        let event = wparam as u32;

        // DBT_DEVICEQUERYREMOVE: early warning, drive still accessible
        if event == DBT_DEVICEARRIVAL
            || event == DBT_DEVICEQUERYREMOVE
            || event == DBT_DEVICEREMOVECOMPLETE
        {
            if lparam != 0 {
                let hdr = &*(lparam as *const DevBroadcastHdr);
                if hdr.dbch_devicetype == DBT_DEVTYP_VOLUME {
                    DEVICE_CHANGED.store(true, Ordering::Release);
                }
            }
        }
    }
    windows_sys::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Start device monitor thread with RegisterDeviceNotification
pub fn start_device_monitor() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, RegisterClassExW, TranslateMessage, MSG,
        WNDCLASSEXW,
    };

    std::thread::spawn(|| unsafe {
        let class_name: Vec<u16> = "EveryDocDevMon\0".encode_utf16().collect();

        let mut wc: WNDCLASSEXW = std::mem::zeroed();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(window_proc);
        wc.lpszClassName = class_name.as_ptr();

        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            eprintln!("[device-monitor] Failed to register window class, falling back to polling-only mode");
            return;
        }

        let hwnd = CreateWindowExW(
            0,                       // dwExStyle
            class_name.as_ptr(),     // lpClassName
            class_name.as_ptr(),     // lpWindowName (unused)
            0,                       // dwStyle: message-only, no style
            0, 0, 0, 0,              // x, y, w, h
            HWND_MESSAGE,            // message-only parent
            std::ptr::null_mut(),    // hMenu
            std::ptr::null_mut(),    // hInstance
            std::ptr::null(),        // lpParam
        );
        if hwnd.is_null() {
            eprintln!("[device-monitor] Failed to create window, falling back to polling-only mode");
            return;
        }

        // RegisterDeviceNotification for HWND_MESSAGE window
        let mut filter: DevBroadcastVolume = std::mem::zeroed();
        filter.dbcv_size = std::mem::size_of::<DevBroadcastVolume>() as u32;
        filter.dbcv_devicetype = DBT_DEVTYP_VOLUME;
        filter.dbcv_unitmask = 0xFFFFFFFF; // Monitor all drives A: ~ Z:

        let notify_handle = RegisterDeviceNotificationW(
            hwnd,
            &filter as *const _ as *const c_void,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        );

        if notify_handle.is_null() {
            eprintln!("[device-monitor] RegisterDeviceNotification failed, falling back to polling-only mode");
            // Window exists but notification failed, fallback to broadcast
        } else {
            println!(
                "[device-monitor] Started, watching USB/removable drive events (early warning {})",
                if DBT_DEVICEQUERYREMOVE != 0 { "DBT_DEVICEQUERYREMOVE" } else { "" }
            );
        }

        // Store hwnd for graceful shutdown
        MONITOR_HWND.store(hwnd, Ordering::Release);

        // Message loop: GetMessageW returns 0 on WM_QUIT
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Cleanup notification on exit
        if !notify_handle.is_null() {
            UnregisterDeviceNotification(notify_handle);
        }

        println!("[device-monitor] Stopped");
    });
}