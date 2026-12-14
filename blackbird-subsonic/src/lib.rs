//! A client for the Subsonic API.
//!
//! The `opensubsonic` feature (enabled by default) adds the endpoints that are
//! specific to [OpenSubsonic](https://opensubsonic.netlify.app/) servers:
//! structured lyrics, extension discovery, sonic similarity, and `search3`
//! (which OpenSubsonic requires to return everything for an empty query).
#![deny(missing_docs)]

mod client;
pub use client::*;

mod album;
pub use album::*;

mod artist;
pub use artist::*;

mod song;
pub use song::*;

mod misc;
pub use misc::*;

mod similar;

#[cfg(feature = "opensubsonic")]
mod search;
#[cfg(feature = "opensubsonic")]
pub use search::*;

#[cfg(feature = "opensubsonic")]
mod lyrics;
#[cfg(feature = "opensubsonic")]
pub use lyrics::*;

#[cfg(feature = "opensubsonic")]
mod extensions;
#[cfg(feature = "opensubsonic")]
pub use extensions::*;

mod request;
pub use request::{ByteStream, PROFILE_TARGET};
