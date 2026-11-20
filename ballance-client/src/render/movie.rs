//! The intro uses 16-bit Microsoft Video 1 frames in an AVI container.
use std::{ops::Range, sync::Arc};

type Chunk<'a> = (&'a [u8], &'a [u8]);

fn chunks(mut bytes: &[u8]) -> impl Iterator<Item = Chunk<'_>> {
    std::iter::from_fn(move || {
        let header = bytes.get(..8)?;
        let size = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
        let end = 8usize.checked_add(size)?;
        let data = bytes.get(8..end)?;
        bytes = bytes.get(end.checked_add(size % 2)?..)?;
        Some((&header[..4], data))
    })
}

fn list<'a>(bytes: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    chunks(bytes).find_map(|(kind, contents)| {
        (kind == b"LIST")
            .then(|| contents.strip_prefix(name))
            .flatten()
    })
}

pub(super) struct Movie {
    bytes: Arc<[u8]>,
    frames: Vec<Range<usize>>,
    width: usize,
    height: usize,
    next: usize,
    pixels: Vec<u16>,
}

impl Movie {
    pub(super) fn load(bytes: Arc<[u8]>) -> Option<Self> {
        let (kind, contents) = chunks(&bytes).next()?;
        if kind != b"RIFF" {
            return None;
        }
        let avi = contents.strip_prefix(b"AVI ")?;
        let headers = list(avi, b"hdrl")?;
        let streams = chunks(headers).filter_map(|(kind, contents)| {
            (kind == b"LIST")
                .then(|| contents.strip_prefix(b"strl"))
                .flatten()
        });
        let (stream, format) = streams.enumerate().find_map(|(stream, bytes)| {
            let header = chunks(bytes).find(|(kind, _)| *kind == b"strh")?.1;
            let format = chunks(bytes).find(|(kind, _)| *kind == b"strf")?.1;
            (header.starts_with(b"vids")
                && matches!(format.get(16..20)?, b"CRAM" | b"MSVC" | b"WHAM"))
            .then_some((stream, format))
        })?;
        let dimension = |offset| {
            let raw = i32::from_le_bytes(format.get(offset..offset + 4)?.try_into().ok()?);
            usize::try_from(raw)
                .ok()
                .filter(|n| (4..=4096).contains(n) && n % 4 == 0)
        };
        let (width, height) = (dimension(4)?, dimension(8)?);
        if format.get(14..16)? != [16, 0] || stream > 99 {
            return None;
        }
        let track = [b'0' + (stream / 10) as u8, b'0' + (stream % 10) as u8];
        let movi = list(avi, b"movi")?;
        let mut frames = Vec::new();
        let origin = bytes.as_ptr().addr();
        let mut frame = |(kind, data): Chunk<'_>| {
            if kind.starts_with(&track) && matches!(&kind[2..], b"dc" | b"db") {
                let start = data.as_ptr().addr() - origin;
                frames.push(start..start + data.len());
            }
        };
        for (kind, data) in chunks(movi) {
            if kind == b"LIST"
                && let Some(record) = data.strip_prefix(b"rec ")
            {
                chunks(record).for_each(&mut frame);
            } else {
                frame((kind, data));
            }
        }
        (!frames.is_empty()).then(|| Self {
            bytes,
            frames,
            width,
            height,
            next: 0,
            pixels: vec![0; width * height],
        })
    }

    pub(super) fn size(&self) -> [u32; 2] {
        [self.width as u32, self.height as u32]
    }

    pub(super) fn current_slot(&self) -> Option<usize> {
        self.next.checked_sub(1)
    }

    pub(super) fn frame(&mut self, slot: usize, rgba: &mut Vec<u8>) -> Option<()> {
        if slot >= self.frames.len() {
            return None;
        }
        if self.current_slot().is_some_and(|current| slot < current) {
            self.pixels.fill(0);
            self.next = 0;
        }
        while self.next <= slot {
            let data = &self.bytes[self.frames[self.next].clone()];
            decode(data, self.width, &mut self.pixels)?;
            self.next += 1;
        }
        rgba.clear();
        rgba.extend(self.pixels.iter().flat_map(|&pixel| {
            let channel = |shift| {
                let value = ((pixel >> shift) & 31u16) as u8;
                (value << 3) | (value >> 2)
            };
            [channel(10), channel(5), channel(0), 255]
        }));
        Some(())
    }
}

fn word(bytes: &mut &[u8]) -> Option<u16> {
    let (word, rest) = bytes.split_first_chunk()?;
    *bytes = rest;
    Some(u16::from_le_bytes(*word))
}

fn decode(mut data: &[u8], width: usize, pixels: &mut [u16]) -> Option<()> {
    // Empty AVI samples repeat the previous image.
    if data.is_empty() {
        return Some(());
    }
    let columns = width / 4;
    let blocks = pixels.len() / 16;
    let mut block = 0;
    while block < blocks {
        let code = word(&mut data)?;
        if code & 0xfc00 == 0x8400 {
            let skip = usize::from(code & 0x03ff);
            if skip == 0 || skip > blocks - block {
                return None;
            }
            block += skip;
            continue;
        }
        let mut colors = [code; 8];
        let (mask, quadrants) = if code & 0x8000 == 0 {
            colors[0] = word(&mut data)?;
            colors[1] = word(&mut data)?;
            let quadrants = colors[0] & 0x8000 != 0;
            if quadrants {
                for color in &mut colors[2..] {
                    *color = word(&mut data)?;
                }
            }
            (code, quadrants)
        } else {
            (0, false)
        };
        let column = (block % columns) * 4;
        let bottom = pixels.len() / width - 1 - (block / columns) * 4;
        for y in 0..4 {
            for x in 0..4 {
                let pair = if quadrants {
                    (2 * (y / 2) + x / 2) * 2
                } else {
                    0
                };
                let selected = usize::from(mask & (1 << (y * 4 + x)) == 0);
                pixels[(bottom - y) * width + column + x] = colors[pair + selected];
            }
        }
        block += 1;
    }
    Some(())
}
