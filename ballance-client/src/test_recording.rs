//! Input fixture loader for host tests that exercise the shipped replay corpus.
use crate::player::ReplaySource;
use ballance_core::{
    Error, Result,
    input::{InputFrame, InputState},
    physics::DeltaTime,
};
use std::io::Read;

#[derive(Clone)]
pub(crate) struct TestRecording(pub(crate) Vec<InputFrame>);

impl TestRecording {
    pub(crate) fn new(frames: Vec<(DeltaTime, u32)>) -> Result<Self> {
        let frames = frames
            .into_iter()
            .map(|(delta, keys)| {
                let mut state = InputState::default();
                for (bit, scan) in [0xc8, 0xd0, 0xcb, 0xcd, 0x2a, 0x39, 0x10, 0x01]
                    .into_iter()
                    .enumerate()
                {
                    state.keyboard.set(scan, keys & (1 << bit) != 0, false);
                }
                InputFrame { delta, state }
            })
            .collect();
        Ok(Self(frames))
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&bytes[4..])
            .read_to_end(&mut raw)
            .map_err(|error| Error(error.to_string()))?;
        assert_eq!(
            raw.len(),
            u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize
        );
        let (frames, tail) = raw.as_chunks::<8>();
        assert!(tail.is_empty());
        Self::new(
            frames
                .iter()
                .map(|bytes| {
                    let delta = f32::from_le_bytes(bytes[..4].try_into().unwrap());
                    Ok((
                        DeltaTime::from_millis(delta).map_err(|error| Error(error.0))?,
                        u32::from_le_bytes(bytes[4..].try_into().unwrap()),
                    ))
                })
                .collect::<Result<_>>()?,
        )
    }
}

impl ReplaySource for TestRecording {
    fn frame_count(&self) -> usize {
        self.0.len()
    }
    fn input_at(&self, index: usize) -> Option<InputFrame> {
        self.0.get(index).cloned()
    }
}
