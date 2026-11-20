//! Shared Ballance playback transport, scene rendering, and desktop host.
#[cfg(feature = "gui")]
pub mod gui;
#[cfg(feature = "gui")]
mod playback_audio;
pub mod player;
#[cfg(feature = "gui")]
pub mod render;

#[cfg(test)]
mod test_recording;
