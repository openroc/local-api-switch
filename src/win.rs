//! Win32 helpers for the settings window.
//!
//! The settings window belongs to the tray, so it is shown and hidden far more
//! often than an ordinary window. Two Windows behaviours make the plain
//! "visible / hidden" request of `egui` unreliable here:
//!
//! * a minimized window is still visible for Win32, but `SW_SHOW` does not
//!   restore it. This window has no task bar button, so a minimized window
//!   would be a window that the user can neither see nor get rid of;
//! * a minimized window gets no `WM_PAINT` from Windows, so the egui loop
//!   sleeps while the window is minimized. The tray therefore brings the
//!   window back through these helpers instead of waiting for a frame.
//!
//! The helpers below therefore talk to Win32 directly, and only for the two
//! moments that matter: showing the window again and hiding it. The window is
//! found by the title that `egui` was told to use, so the language of the
//! interface does not matter.

/// Show the settings window and bring it to the front.
///
/// A minimized window is restored, a hidden one is shown as it is. The window
/// handle is returned, so the caller can log what happened.
#[cfg(windows)]
pub fn show(title: &str) -> Option<usize> {
    imp::show(title).map(|hwnd| hwnd as usize)
}

/// Hide the settings window.
///
/// This is the fallback for the close button: `egui` asks the window to
/// disappear, and if that does not happen, Win32 hides it anyway.
#[cfg(windows)]
pub fn hide(title: &str) -> Option<usize> {
    imp::hide(title).map(|hwnd| hwnd as usize)
}

/// Describe the state of the settings window for the log file.
#[cfg(windows)]
pub fn describe(title: &str) -> Option<String> {
    imp::describe(title)
}

/// Nothing to do on other platforms: the tray itself is Windows only.
#[cfg(not(windows))]
pub fn show(_title: &str) -> Option<usize> {
    None
}

/// Nothing to do on other platforms: the tray itself is Windows only.
#[cfg(not(windows))]
pub fn hide(_title: &str) -> Option<usize> {
    None
}

/// Nothing to say on other platforms: the tray itself is Windows only.
#[cfg(not(windows))]
pub fn describe(_title: &str) -> Option<String> {
    None
}

#[cfg(windows)]
mod imp {
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        IsIconic, IsWindowVisible, PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindow,
        HWND_TOP, SC_RESTORE, SW_HIDE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_SHOWWINDOW, WM_SYSCOMMAND, WNDENUMPROC,
    };

    /// The class name that `winit` gives to an ordinary window.
    const WINIT_WINDOW_CLASS: &str = "Window Class";

    /// What the search for the settings window collects.
    struct Search<'a> {
        /// The process that owns the window.
        pid: u32,
        /// The title that `egui` was told to use.
        title: &'a str,
        /// A window with exactly that title.
        exact: Option<HWND>,
        /// A window of the same class, used when the title did not match.
        fallback: Option<HWND>,
    }

    /// Collect the windows of this process while `EnumWindows` walks them.
    unsafe extern "system" fn on_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam as *mut Search<'_>) };

        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != search.pid {
            return 1;
        }

        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len > 0 {
            let mut buf = vec![0u16; len as usize + 1];
            let written = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            if written > 0 {
                let title = String::from_utf16_lossy(&buf[..written as usize]);
                if title == search.title {
                    search.exact = Some(hwnd);
                    // Stop the search: the settings window was found.
                    return 0;
                }
            }
        }

        let mut class = [0u16; 64];
        let written = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
        if written > 0 {
            let class = String::from_utf16_lossy(&class[..written as usize]);
            if class == WINIT_WINDOW_CLASS {
                search.fallback = Some(hwnd);
            }
        }

        1
    }

    /// Find the settings window of this process.
    pub(super) fn find(title: &str) -> Option<HWND> {
        let mut search = Search {
            pid: std::process::id(),
            title,
            exact: None,
            fallback: None,
        };
        unsafe {
            let callback: WNDENUMPROC = Some(on_window);
            EnumWindows(
                callback,
                &mut search as *mut Search<'_> as LPARAM,
            );
        }
        search.exact.or(search.fallback)
    }

    /// Show the window and put it in front of the user.
    ///
    /// A minimized window is restored, a hidden one is shown as it is. The
    /// window is restored with `WM_SYSCOMMAND`/`SC_RESTORE` as well, because
    /// `winit` only learns that a window was restored from that message: a
    /// plain `ShowWindow` leaves `winit` believing that the window is still
    /// minimized, and the next style change puts it back into that state.
    pub fn show(title: &str) -> Option<HWND> {
        let hwnd = find(title)?;
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
                PostMessageW(hwnd, WM_SYSCOMMAND, SC_RESTORE as usize, 0);
            } else if IsWindowVisible(hwnd) == 0 {
                // A hidden window is shown without `ShowWindow`: the first
                // `ShowWindow` call of a thread ignores its parameter and uses
                // the start-up information of the process instead.
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
            }
            SetForegroundWindow(hwnd);
        }
        Some(hwnd)
    }

    /// Hide the window.
    pub fn hide(title: &str) -> Option<HWND> {
        let hwnd = find(title)?;
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
        Some(hwnd)
    }

    /// Describe the window for the log file.
    pub fn describe(title: &str) -> Option<String> {
        let hwnd = find(title)?;
        let (visible, minimized) = unsafe {
            (
                IsWindowVisible(hwnd) != 0,
                IsIconic(hwnd) != 0,
            )
        };
        Some(format!(
            "hwnd=0x{:x} visible={visible} minimized={minimized}",
            hwnd as usize
        ))
    }
}
