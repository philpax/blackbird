//! Stands in on platforms whose media controls aren't supported.

use std::time::Duration;

use crate::{Config, Error, Metadata, OnCommand, PlaybackStatus, PositionChange};

pub(crate) struct MediaControls;

impl MediaControls {
    pub fn new(_config: Config, _on_command: OnCommand) -> Result<Self, Error> {
        Ok(Self)
    }

    pub fn set_metadata(&mut self, _metadata: Option<Metadata>) {}

    pub fn set_status(&mut self, _status: PlaybackStatus) {}

    pub fn set_position(&mut self, _position: Duration, _change: PositionChange) {}
}
