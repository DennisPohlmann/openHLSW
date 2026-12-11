//! Windows only: gives the keyboard focus back to the program's active window when it has
//! none. Windows then sends every key as WM_SYSKEYDOWN / WM_SYSCHAR to the active window, and
//! the default handling of WM_SYSCHAR without Alt is the error sound: every typed letter
//! beeped until the program was restarted. Happens when the active window loses the focus
//! without being deactivated, e.g. when it is hidden and shown again right at the start.

#[link(name = "user32")]
unsafe extern "system" {
    fn GetActiveWindow() -> isize;
    fn GetFocus() -> isize;
    fn IsIconic(hwnd: isize) -> i32;
    fn SetFocus(hwnd: isize) -> isize;
}

/// Called every frame; does nothing while a window of ours has the focus.
pub fn restore_keyboard_focus() {
    // SAFETY: plain Win32 calls; GetActiveWindow only returns a window of this thread.
    unsafe {
        let active = GetActiveWindow();
        // A minimized window gets no focus (as DefWindowProc does on WM_ACTIVATE).
        if active != 0 && GetFocus() == 0 && IsIconic(active) == 0 {
            SetFocus(active);
        }
    }
}
