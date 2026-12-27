//! The window that the media controls are attached to, which the system
//! requires, and doesn't accept a console's for.

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE,
            WNDCLASSW, WS_OVERLAPPEDWINDOW,
        },
    },
    core::{HSTRING, Result, w},
};

/// A window that is never shown. It belongs to the thread that created it,
/// which has to process its messages, and is destroyed when dropped.
pub(super) struct HiddenWindow(HWND);

impl HiddenWindow {
    pub fn new(title: &str) -> Result<Self> {
        let class_name = w!("BlackbirdMediaControls");
        // SAFETY: the class name and the window procedure are static, and
        // the title outlives the call that copies it.
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            // This fails if the class is registered already, which is as
            // good. If it fails otherwise, so does creating the window.
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hInstance: instance,
                lpszClassName: class_name,
                ..Default::default()
            });
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                &HSTRING::from(title),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
            .map(Self)
        }
    }

    pub fn handle(&self) -> HWND {
        self.0
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: the window is this one's own. `HWND` isn't `Send`, so this
        // is the thread that created it.
        if let Err(e) = unsafe { DestroyWindow(self.0) } {
            tracing::debug!("failed to destroy the media controls' window: {e}");
        }
    }
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: these are the arguments the system called this with.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}
