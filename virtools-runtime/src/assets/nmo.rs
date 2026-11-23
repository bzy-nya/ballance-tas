//! Checked reader for Virtools v8 containers and v6/v7 state chunks. The CK2
//! CKFile/CKStateChunk serialization code is the format reference. This module
//! preserves unknown classes and identifiers; decoding a file does not execute it.

use std::collections::BTreeSet;
use std::io::Read;

use crate::{Error, Result};

const MAX_BLOCK: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Document {
    pub engine_version: u32,
    pub product_version: u32,
    pub product_build: u32,
    pub objects: Vec<Object>,
    pub managers: Vec<Manager>,
    pub dependencies: Vec<PluginDependency>,
    pub attachments: Vec<Attachment>,
}

#[derive(Debug, Clone)]
pub struct Attachment {
    pub name: Vec<u8>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Object {
    pub saved_id: u32,
    pub class_id: u32,
    pub file_offset: u32,
    /// Original bytes, without assuming UTF-8 for the legacy game encoding.
    pub name: Vec<u8>,
    pub chunk: Option<StateChunk>,
}

#[derive(Debug, Clone)]
pub struct Manager {
    pub guid: [u32; 2],
    pub chunk: Option<StateChunk>,
}

#[derive(Debug, Clone)]
pub struct PluginDependency {
    pub category: u32,
    pub guids: Vec<[u32; 2]>,
}

#[derive(Debug, Clone)]
pub struct StateChunk {
    pub class_id: u8,
    pub data_version: u8,
    pub chunk_version: u8,
    pub options: u8,
    pub data: Vec<u8>,
    pub object_id_locations: Vec<u32>,
    pub subchunk_locations: Vec<u32>,
    pub manager_locations: Vec<u32>,
}

#[derive(Debug, Clone, Copy)]
pub struct Section<'a> {
    pub identifier: u32,
    pub data: &'a [u8],
}

impl Document {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut input = Cursor::new(bytes);
        if input.take(8)? != b"Nemo Fi\0" {
            return invalid("signature");
        }
        let expected_crc = input.word()?;
        let engine_version = input.word()?;
        if input.word()? != 8 {
            return invalid("unsupported file version (requires v8)");
        }
        input.word()?;
        let mode = input.word()?;
        // FORVIEWER only omits editor data; it does not encrypt the file.
        if mode & !12 != 0 {
            return invalid("unsupported write mode");
        }
        let header_packed = input.size()?;
        let data_packed = input.size()?;
        let data_unpacked = input.size()?;
        let manager_count = input.count(12)?;
        let object_count = input.count(16)?;
        input.word()?; // maximum saved id
        let product_version = input.word()?;
        let product_build = input.word()?;
        let header_unpacked = input.size()?;
        let header_bytes = input.take(header_packed)?;
        let data_bytes = input.take(data_packed)?;
        let crc = adler(
            adler(adler(adler(0, &bytes[..8]), &[0; 4]), &bytes[12..64]),
            header_bytes,
        );
        if adler(crc, data_bytes) != expected_crc {
            return invalid("checksum");
        }
        let header = unpack(
            header_bytes,
            header_unpacked,
            header_packed != header_unpacked,
        )?;
        let data = unpack(data_bytes, data_unpacked, mode & 8 != 0)?;
        let mut header = Cursor::new(&header);
        let mut objects = Vec::new();
        let mut saved_ids = BTreeSet::new();
        for _ in 0..object_count {
            let saved_id = header.word()?;
            if !saved_ids.insert(saved_id) {
                return invalid("duplicate saved object id");
            }
            let class_id = header.word()?;
            let file_offset = header.word()?;
            let size = header.size()?;
            let name = header.take(size)?.to_vec();
            objects.push(Object {
                saved_id,
                class_id,
                file_offset,
                name,
                chunk: None,
            });
        }
        let mut dependencies = Vec::new();
        let count = header.count(8)?;
        for _ in 0..count {
            let category = header.word()?;
            let count = header.count(8)?;
            let mut guids = Vec::new();
            for _ in 0..count {
                guids.push([header.word()?, header.word()?]);
            }
            dependencies.push(PluginDependency { category, guids });
        }
        let included_size = header.size()?;
        let mut declared_attachments = 0;
        if included_size != 0 {
            let mut included = Cursor::new(header.take(included_size)?);
            declared_attachments = included.size()?;
        }
        header.finish()?;
        let mut data = Cursor::new(&data);
        let mut managers = Vec::new();
        for _ in 0..manager_count {
            let guid = [data.word()?, data.word()?];
            let chunk = data.chunk()?;
            managers.push(Manager { guid, chunk });
        }
        for object in &mut objects {
            object.chunk = data.chunk()?;
        }
        data.finish()?;
        let mut attachments = Vec::new();
        while input.position < input.bytes.len() {
            let name_length = input.size()?;
            let name = input.take(name_length)?.to_vec();
            let size = input.size()?;
            let bytes = input.take(size)?.to_vec();
            attachments.push(Attachment { name, bytes });
        }
        if attachments.len() < declared_attachments {
            return invalid("missing embedded files");
        }
        Ok(Self {
            engine_version,
            product_version,
            product_build,
            objects,
            managers,
            dependencies,
            attachments,
        })
    }
}

impl StateChunk {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut cursor = Cursor::new(bytes);
        let packed = cursor.word()?;
        let chunk_version = (packed >> 16) as u8;
        if chunk_version != 6 && chunk_version != 7 {
            return invalid("unsupported state chunk version");
        }
        let options = (packed >> 24) as u8;
        if options & 0xe0 != 0 {
            return invalid("unsupported state chunk options");
        }
        let words = cursor.count(4)?;
        let data = cursor.take(words * 4)?.to_vec();
        let object_id_locations = cursor.list(options & 1 != 0)?;
        let subchunk_locations = cursor.list(options & 4 != 0)?;
        let manager_locations = cursor.list(options & 2 != 0)?;
        cursor.finish()?;
        Ok(Self {
            class_id: (packed >> 8) as u8,
            data_version: packed as u8,
            chunk_version,
            options,
            data,
            object_id_locations,
            subchunk_locations,
            manager_locations,
        })
    }

    /// Ordered identifier blocks. Rejects loops, backward links, truncated words
    /// and overlapping blocks rather than guessing an object's layout.
    pub fn sections(&self) -> Result<Vec<Section<'_>>> {
        if self.data.is_empty() {
            return Ok(Vec::new());
        }
        let mut result = Vec::new();
        let mut position = 0;
        loop {
            let mut cursor = Cursor::new(&self.data[position..]);
            let identifier = cursor.word()?;
            let next = cursor
                .size()?
                .checked_mul(4)
                .ok_or_else(|| Error("NMO section overflow".into()))?;
            let end = if next == 0 { self.data.len() } else { next };
            if end < position + 8 || end > self.data.len() {
                return invalid("state chunk identifier link");
            }
            result.push(Section {
                identifier,
                data: &self.data[position + 8..end],
            });
            if next == 0 {
                break;
            }
            position = next;
        }
        Ok(result)
    }

    pub fn section(&self, identifier: u32) -> Result<Option<&[u8]>> {
        Ok(self
            .sections()?
            .into_iter()
            .find(|s| s.identifier == identifier)
            .map(|s| s.data))
    }
}

pub(super) struct Cursor<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) position: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }
    pub(super) fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(size)
            .ok_or_else(|| Error("NMO size overflow".into()))?;
        let result = self
            .bytes
            .get(self.position..end)
            .ok_or_else(|| Error(format!("truncated NMO block at byte {}", self.position)))?;
        self.position = end;
        Ok(result)
    }
    pub(super) fn word(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }
    pub(super) fn size(&mut self) -> Result<usize> {
        let value = self.word()? as usize;
        if value > MAX_BLOCK {
            return invalid("block exceeds 256 MiB limit");
        }
        Ok(value)
    }
    pub(super) fn count(&mut self, stride: usize) -> Result<usize> {
        let count = self.size()?;
        if count > MAX_BLOCK / stride {
            return invalid("item count limit");
        }
        Ok(count)
    }
    pub(super) fn list(&mut self, present: bool) -> Result<Vec<u32>> {
        if !present {
            return Ok(Vec::new());
        }
        let count = self.count(4)?;
        let raw = self.take(count * 4)?;
        Ok(raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect())
    }
    /// CK writes a byte length followed by DWORD-aligned data. Padding bytes
    /// are uninitialized in some original files and must not be interpreted.
    pub(super) fn buffer(&mut self) -> Result<Vec<u8>> {
        let length = self.size()?;
        let bytes = self.take(length)?.to_vec();
        self.take((4 - length % 4) % 4)?;
        Ok(bytes)
    }
    pub(super) fn string(&mut self) -> Result<Vec<u8>> {
        let mut bytes = self.buffer()?;
        if !bytes.is_empty() {
            let end = bytes
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| Error("NMO string without terminator".into()))?;
            bytes.truncate(end);
        }
        Ok(bytes)
    }
    fn chunk(&mut self) -> Result<Option<StateChunk>> {
        let size = self.size()?;
        if size == 0 {
            Ok(None)
        } else {
            StateChunk::decode(self.take(size)?).map(Some)
        }
    }
    pub(super) fn finish(&self) -> Result<()> {
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            invalid("unexpected trailing bytes")
        }
    }
}

fn unpack(bytes: &[u8], expected: usize, compressed: bool) -> Result<Vec<u8>> {
    if !compressed {
        if bytes.len() != expected {
            return invalid("uncompressed size");
        }
        return Ok(bytes.to_vec());
    }
    let mut decoder = flate2::bufread::ZlibDecoder::new(bytes);
    let mut output = Vec::new();
    decoder
        .by_ref()
        .take(expected as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|e| Error(format!("NMO zlib: {e}")))?;
    if output.len() != expected || decoder.total_in() != bytes.len() as u64 {
        return invalid("compressed block size");
    }
    Ok(output)
}

// CKComputeDataCRC uses Adler-32 with an initial value of zero.
fn adler(previous: u32, bytes: &[u8]) -> u32 {
    let mut a = previous & 65535;
    let mut b = previous >> 16;
    for block in bytes.chunks(5552) {
        for byte in block {
            a += u32::from(*byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

fn invalid<T>(reason: &str) -> Result<T> {
    Err(Error(format!("invalid NMO: {reason}")))
}
