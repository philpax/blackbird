//! The implementation for the platform being compiled for. Each has a
//! `MediaControls` with the methods of [`crate::MediaControls`].

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::MediaControls;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub(crate) use self::windows::MediaControls;

// The part of it that isn't specific to Windows is tested everywhere.
#[cfg(all(test, not(target_os = "windows")))]
#[path = "windows/plan.rs"]
mod windows_plan;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod unsupported;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) use unsupported::MediaControls;
