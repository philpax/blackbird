//! The implementation for the platform being compiled for. Each has a
//! `MediaControls` with the methods of [`crate::MediaControls`].

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::MediaControls;

#[cfg(target_os = "windows")]
mod hidden_window;
#[cfg(any(target_os = "windows", target_os = "macos"))]
mod souvlaki;
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub(crate) use self::souvlaki::MediaControls;

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod unsupported;
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub(crate) use unsupported::MediaControls;
