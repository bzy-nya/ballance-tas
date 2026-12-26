//! Legacy `.tas`: u32 LE uncompressed byte length, then a zlib stream of
//! (f32 LE milliseconds, u32 LE key bits) pairs. No level or state is embedded.
//! [`Recording::inputs`] maps these file frames to the shared [`InputFrame`].

use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use std::io::Write;

use ballance_core::input::{InputFrame, InputState};
use ballance_core::physics::DeltaTime;
use ballance_core::{Error, Result};

pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;

/// Logical keys in the legacy TAS bitfield. The playback profile decides
/// whether bit 8 (Enter) is injected along with the first eight keys.
#[derive(Debug, Clone, Copy)]
#[repr(u32)]
pub enum Button {
    Up = 1,
    Down = 2,
    Left = 4,
    Right = 8,
    Shift = 16,
    Space = 32,
    Q = 64,
    Escape = 128,
    Enter = 256,
}

/// Keeps all 32 bits, including reserved/unused bits from historical files.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Buttons(pub u32);

impl Buttons {
    pub fn contains(self, key: Button) -> bool {
        self.0 & key as u32 != 0
    }
}

/// Maps the six configurable TAS channels to CK/DirectInput scan codes,
/// not platform virtual-key codes or Unicode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBindings {
    /// Up, down, left, right, shift, space. Q and Escape are fixed by TAS.
    pub movement: [u8; 6],
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            movement: [0xc8, 0xd0, 0xcb, 0xcd, 0x2a, 0x39],
        }
    }
}

/// Original file frame. Keep it separate from the expanded engine input so
/// reserved key bits survive a decode/encode round trip.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TasFrame {
    pub delta: DeltaTime,
    pub keys: Buttons,
}

#[derive(Debug, Clone)]
pub struct Recording {
    frames: std::sync::Arc<Vec<TasFrame>>,
    duration_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyboardSemantics {
    /// Audited historical TASSupport: held bit only.
    LegacyHeldOnly,
    /// Audited doyaGu/BallanceTAS: held + released on the last held frame.
    LookAheadRelease,
    /// TASSupport R3 reading legacy files injects all nine held bits.
    TasSupportR3HeldOnly,
}

impl Recording {
    pub fn new(frames: Vec<TasFrame>) -> Result<Self> {
        if frames.is_empty() || frames.len() > MAX_RECORD_BYTES / 8 {
            return Err(Error("recording must contain 1..=8388608 frames".into()));
        }
        let duration_ms = frames.iter().map(|f| f64::from(f.delta.millis())).sum();
        Ok(Self {
            frames: frames.into(),
            duration_ms,
        })
    }

    pub fn frames(&self) -> &[TasFrame] {
        &self.frames
    }

    #[cfg(feature = "gui")]
    pub fn replace_frames(
        &mut self,
        range: std::ops::Range<usize>,
        frame: Option<TasFrame>,
    ) -> Result<()> {
        if range.start > range.end || range.end > self.frames.len() {
            return Err(Error("Frame index is outside the recording".into()));
        }
        let len = self.frames.len() - range.len() + usize::from(frame.is_some());
        if len == 0 || len > MAX_RECORD_BYTES / 8 {
            return Err(Error("recording must contain 1..=8388608 frames".into()));
        }
        std::sync::Arc::make_mut(&mut self.frames).splice(range, frame);
        self.duration_ms = self
            .frames
            .iter()
            .map(|f| f64::from(f.delta.millis()))
            .sum();
        Ok(())
    }

    pub fn duration_millis(&self) -> f64 {
        self.duration_ms
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let header: [u8; 4] = bytes
            .get(..4)
            .ok_or_else(|| Error("truncated TAS header".into()))?
            .try_into()
            .expect("four-byte slice");
        let size = u32::from_le_bytes(header) as usize;
        if size == 0 || !size.is_multiple_of(8) || size > MAX_RECORD_BYTES {
            return Err(Error("invalid or excessive TAS decompressed size".into()));
        }
        let mut decoder = Decompress::new(true);
        let mut raw = Vec::with_capacity(size + 1);
        let status = decoder
            .decompress_vec(&bytes[4..], &mut raw, FlushDecompress::Finish)
            .map_err(|e| Error(format!("invalid TAS zlib stream: {e}")))?;
        if status != Status::StreamEnd
            || raw.len() != size
            || decoder.total_in() as usize != bytes.len() - 4
        {
            return Err(Error(
                "TAS length, checksum, or stream boundary mismatch".into(),
            ));
        }
        let mut frames = Vec::with_capacity(size / 8);
        for (index, frame) in raw.as_chunks::<8>().0.iter().enumerate() {
            let delta = DeltaTime::from_millis(f32::from_le_bytes(frame[..4].try_into().unwrap()))
                .map_err(|e| Error(format!("frame {index}: {e}")))?;
            let keys = Buttons(u32::from_le_bytes(frame[4..].try_into().unwrap()));
            frames.push(TasFrame { delta, keys });
        }
        Self::new(frames)
    }

    /// Re-encodes identical frame bytes; compressed bytes need not be identical.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        for frame in self.frames.iter() {
            encoder
                .write_all(&frame.delta.millis().to_le_bytes())
                .and_then(|()| encoder.write_all(&frame.keys.0.to_le_bytes()))
                .map_err(|e| Error(e.to_string()))?;
        }
        let payload = encoder.finish().map_err(|e| Error(e.to_string()))?;
        let mut bytes = ((self.frames.len() * 8) as u32).to_le_bytes().to_vec();
        bytes.extend(payload);
        Ok(bytes)
    }

    /// Expand lazily to engine inputs using the target playback semantics.
    pub fn inputs(
        &self,
        bindings: KeyBindings,
        semantics: KeyboardSemantics,
    ) -> impl ExactSizeIterator<Item = InputFrame> + '_ {
        self.frames
            .iter()
            .enumerate()
            .map(move |(index, frame)| self.expand_input(index, frame, bindings, semantics))
    }

    pub(crate) fn input_frame(
        &self,
        index: usize,
        bindings: KeyBindings,
        semantics: KeyboardSemantics,
    ) -> Option<InputFrame> {
        self.frames
            .get(index)
            .map(|frame| self.expand_input(index, frame, bindings, semantics))
    }

    fn expand_input(
        &self,
        index: usize,
        frame: &TasFrame,
        bindings: KeyBindings,
        semantics: KeyboardSemantics,
    ) -> InputFrame {
        let next = self.frames.get(index + 1).map_or(Buttons(0), |f| f.keys);
        let mut state = InputState::default();
        for (bit, scan_code) in bindings
            .movement
            .into_iter()
            .chain([0x10, 0x01])
            .enumerate()
        {
            let held = frame.keys.0 & (1 << bit) != 0;
            let released = semantics == KeyboardSemantics::LookAheadRelease
                && held
                && next.0 & (1 << bit) == 0;
            state.keyboard.set(scan_code, held, released);
        }
        if semantics == KeyboardSemantics::TasSupportR3HeldOnly {
            state
                .keyboard
                .set(0x1c, frame.keys.contains(Button::Enter), false);
        }
        InputFrame {
            delta: frame.delta,
            state,
        }
    }
}

#[cfg(feature = "gui")]
impl ballance_client::player::ReplaySource for Recording {
    fn frame_count(&self) -> usize {
        self.frames().len()
    }
}
