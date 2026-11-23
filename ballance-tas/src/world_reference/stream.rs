//! Pinned 32-bit retail ABI. Addresses only associate blocks inside one capture.
use super::{
    Error,
    compare::{BodySample, Sample},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

pub struct CoreField {
    pub name: &'static str,
    pub offset: usize,
    pub format: &'static str,
    pub count: usize,
    pub stride: usize,
}
pub const CORE_FIELDS: &[CoreField] = &[
    CoreField {
        name: "mass",
        offset: 0x20,
        format: "f32",
        count: 1,
        stride: 4,
    },
    CoreField {
        name: "inverse_mass",
        offset: 0x40,
        format: "f32",
        count: 1,
        stride: 4,
    },
    CoreField {
        name: "inertia",
        offset: 0x14,
        format: "f32",
        count: 3,
        stride: 4,
    },
    CoreField {
        name: "inverse_inertia",
        offset: 0x34,
        format: "f32",
        count: 3,
        stride: 4,
    },
    CoreField {
        name: "angular_velocity_core",
        offset: 0x94,
        format: "f32",
        count: 3,
        stride: 4,
    },
    CoreField {
        name: "velocity",
        offset: 0xa4,
        format: "f32",
        count: 3,
        stride: 4,
    },
    CoreField {
        name: "angular_velocity_change_core",
        offset: 0x74,
        format: "f32",
        count: 3,
        stride: 4,
    },
    CoreField {
        name: "velocity_change",
        offset: 0x84,
        format: "f32",
        count: 3,
        stride: 4,
    },
    CoreField {
        name: "last_psi_orientation",
        offset: 0xe8,
        format: "f64",
        count: 4,
        stride: 8,
    },
    CoreField {
        name: "next_psi_orientation",
        offset: 0x108,
        format: "f64",
        count: 4,
        stride: 8,
    },
    CoreField {
        name: "last_psi_position",
        offset: 0xb8,
        format: "f64",
        count: 3,
        stride: 8,
    },
    CoreField {
        name: "interpolation_velocity",
        offset: 0xd8,
        format: "f32",
        count: 3,
        stride: 4,
    },
    CoreField {
        name: "inverse_interpolation_duration",
        offset: 0x70,
        format: "f32",
        count: 1,
        stride: 4,
    },
    CoreField {
        name: "last_psi_time",
        offset: 0x68,
        format: "f64",
        count: 1,
        stride: 8,
    },
    CoreField {
        name: "last_psi_matrix",
        offset: 0x128,
        format: "f64",
        count: 9,
        stride: 8,
    },
];
pub struct WorldFrame {
    pub sequence: u32,
    pub display_frame: u32,
    pub input_index: usize,
    pub bodies: Vec<BodySample>,
    pub sphere_addresses: BTreeMap<Vec<u8>, u32>,
}

struct EntityMatrix {
    sequence: u32,
    address: u32,
    bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TasCursor {
    position: u32,
    range: [u32; 2],
}

impl TasCursor {
    fn count(self) -> u32 {
        (self.range[1] - self.range[0]) / 8
    }
}

pub struct WorldReader<R> {
    reader: R,
    blocks: BTreeMap<(u32, u32, u32), Vec<u8>>,
    names: BTreeMap<u32, Vec<u8>>,
    entity_matrices: BTreeMap<u32, EntityMatrix>,
    last_sequence: Option<u32>,
    last_input: Option<usize>,
    last_input_label: Option<u32>,
    tas_cursor: Option<TasCursor>,
    last_input_cursor: Option<TasCursor>,
    terminal_seen: bool,
    offset: i64,
    matrices: bool,
    pub capture_sphere_addresses: bool,
    pub frames: u64,
    pub records: u64,
    pub footer_verified: bool,
    pub terminal_non_input_frames: u64,
}
fn word(b: &[u8], offset: usize) -> Result<u32, Error> {
    Ok(u32::from_le_bytes(
        b.get(offset..offset + 4)
            .ok_or("truncated native structure")?
            .try_into()?,
    ))
}
impl<R: Read> WorldReader<R> {
    pub fn new(mut reader: R, offset: i64, matrices: bool) -> Result<Self, Error> {
        let mut magic = [0; 8];
        reader.read_exact(&mut magic)?;
        if &magic != b"BTASWRL2" {
            return Err("unsupported original-world magic".into());
        }
        Ok(Self {
            reader,
            blocks: BTreeMap::new(),
            names: BTreeMap::new(),
            entity_matrices: BTreeMap::new(),
            last_sequence: None,
            last_input: None,
            last_input_label: None,
            tas_cursor: None,
            last_input_cursor: None,
            terminal_seen: false,
            offset,
            matrices,
            capture_sphere_addresses: false,
            frames: 0,
            records: 0,
            footer_verified: false,
            terminal_non_input_frames: 0,
        })
    }
    fn block(&self, kind: u32, id: u32, key: u32) -> Result<&[u8], Error> {
        self.blocks
            .get(&(kind, id, key))
            .map(Vec::as_slice)
            .ok_or_else(|| {
                format!("missing delta block kind={kind} object={id} key=0x{key:x}").into()
            })
    }
    pub fn next_frame(&mut self) -> Result<Option<WorldFrame>, Error> {
        let mut begin = None;
        let mut members = BTreeMap::new();
        let mut entities = BTreeSet::new();
        let mut contacts = 0;
        let mut diagnostics = Vec::new();
        loop {
            let mut h = [0; 24];
            match self.reader.read(&mut h[..1])? {
                0 if self.footer_verified => return Ok(None),
                0 => return Err("world stream ended without an orderly footer".into()),
                _ => self.reader.read_exact(&mut h[1..])?,
            }
            if self.footer_verified {
                return Err("world records after footer".into());
            }
            self.records += 1;
            let (seq, frame, kind, id, key, size) = (
                word(&h, 0)?,
                word(&h, 4)?,
                word(&h, 8)?,
                word(&h, 12)?,
                word(&h, 16)?,
                word(&h, 20)? as usize,
            );
            if size > 64 * 1024 * 1024 {
                return Err("oversize world record".into());
            }
            let mut bytes = vec![0; size];
            self.reader.read_exact(&mut bytes)?;
            match kind {
                1 => {
                    if begin.is_some() || size != 20 {
                        return Err("invalid/repeated frame begin".into());
                    }
                    if self
                        .last_sequence
                        .is_some_and(|s| s.checked_add(1) != Some(seq))
                    {
                        return Err("missing original process sequence".into());
                    }
                    begin = Some((seq, frame));
                }
                9 => {
                    if begin != Some((seq, frame))
                        || size != 12
                        || members.insert(id, word(&bytes, 4)?).is_some()
                    {
                        return Err("invalid/duplicate body membership".into());
                    }
                }
                16 => {
                    self.names.insert(id, bytes);
                }
                // world_entities emits kind 6 for every live CK3dEntity,
                // followed by a kind 7 delta of GetWorldMatrix when needed.
                6 if self.matrices => {
                    if begin != Some((seq, frame)) || size != 8 {
                        return Err("invalid entity membership".into());
                    }
                    entities.insert(id);
                }
                7 if self.matrices => {
                    if begin != Some((seq, frame)) || !entities.contains(&id) || size != 64 {
                        return Err("invalid entity matrix".into());
                    }
                    if self
                        .entity_matrices
                        .get(&id)
                        .is_some_and(|matrix| matrix.sequence == seq && matrix.address != key)
                    {
                        return Err(format!("ambiguous entity matrix for {id}").into());
                    }
                    self.entity_matrices.insert(
                        id,
                        EntityMatrix {
                            sequence: seq,
                            address: key,
                            bytes,
                        },
                    );
                }
                11 | 12 => {
                    self.blocks.insert((kind, id, key), bytes);
                }
                29 => {
                    if begin != Some((seq, frame)) || size != 12 {
                        return Err("contact outside world frame".into());
                    }
                    contacts += 1;
                }
                3 => {
                    diagnostics.push((id, word(&bytes, 0)?));
                }
                23 => {
                    if size != 0x44 {
                        return Err("invalid TAS cursor block".into());
                    }
                    let (start, end) = (word(&bytes, 0x38)?, word(&bytes, 0x3c)?);
                    if end < start || !(end - start).is_multiple_of(8) {
                        return Err("invalid native input range".into());
                    }
                    let cursor = TasCursor {
                        position: word(&bytes, 0x34)?,
                        range: [start, end],
                    };
                    if cursor.position > cursor.count() {
                        return Err("native cursor exceeds input range".into());
                    }
                    self.tas_cursor = Some(cursor);
                }
                60 => {
                    if size != 8 {
                        return Err("invalid original callback record".into());
                    }
                    if matches!(word(&bytes, 0)?, 26 | 27) && word(&bytes, 4)? == 1 {
                        self.terminal_seen = true;
                    }
                }
                2 => {
                    if begin != Some((seq, frame))
                        || size != 16
                        || word(&bytes, 0)? as usize != members.len()
                        || word(&bytes, 4)? != contacts
                    {
                        return Err("world membership/frame-end mismatch".into());
                    }
                    for (id, code) in &diagnostics {
                        let sphere = members
                            .get(id)
                            .and_then(|o| self.blocks.get(&(11, *id, *o)))
                            .and_then(|b| word(b, 4).ok())
                            == Some(3);
                        if !(*code == 22 && sphere) {
                            return Err(format!(
                                "unresolved original capture diagnostic {code} on {id}"
                            )
                            .into());
                        }
                    }
                    if word(&bytes, 8)? as usize != diagnostics.len() {
                        return Err("world diagnostic count mismatch".into());
                    }
                    self.last_sequence = Some(seq);
                    self.frames += 1;
                    begin = None;
                    // A released CK ID can be assigned to another entity.
                    // A delta from the old lifetime cannot establish its matrix.
                    self.entity_matrices.retain(|id, _| entities.contains(id));
                    entities.clear();
                    let index = if frame == u32::MAX {
                        -1
                    } else {
                        i64::from(frame) + self.offset
                    };
                    if index < 0 {
                        members.clear();
                        contacts = 0;
                        diagnostics.clear();
                        continue;
                    }
                    let mut input_index = usize::try_from(index)?;
                    if self.last_input_label == Some(frame)
                        && let (Some(previous), Some(current)) =
                            (self.last_input_cursor, self.tas_cursor)
                    {
                        // The input hook consumes the last record at 0x1000533f.
                        // The GUI stops drawing the label when cursor == count
                        // (0x10003d50), leaving the previous label in the capture.
                        if self.last_input == Some(input_index)
                            && current.range == previous.range
                            && current.position == current.count()
                            && previous.position.checked_add(1) == Some(current.position)
                            && input_index.checked_add(2) == Some(current.position as usize)
                        {
                            input_index += 1;
                        } else if (self.terminal_seen
                            || (previous.count() != 0 && previous.position == previous.count()))
                            && (current == previous || current.count() == 0)
                        {
                            // OnStop runs at exhaustion (0x10005346) or
                            // after the terminal callback and clears the recording.
                            self.terminal_non_input_frames += 1;
                            members.clear();
                            contacts = 0;
                            diagnostics.clear();
                            continue;
                        }
                    }
                    if self
                        .last_input
                        .map_or(input_index != 0, |i| i.checked_add(1) != Some(input_index))
                    {
                        return Err(
                            format!("missing/repeated reference input {input_index}: previous={:?}, sequence={seq}, terminal={}, cursor={:?}, previous_cursor={:?}",self.last_input,self.terminal_seen,self.tas_cursor,self.last_input_cursor).into()
                        );
                    }
                    self.last_input = Some(input_index);
                    self.last_input_label = Some(frame);
                    self.last_input_cursor = self.tas_cursor;
                    let mut bodies = Vec::new();
                    let mut sphere_addresses = BTreeMap::new();
                    for (id, object) in &members {
                        let raw = self.block(11, *id, *object)?;
                        let core = self.block(12, *id, word(raw, 0xa4)?)?;
                        if core.len() != 0x300 {
                            return Err("unsupported native Core size".into());
                        }
                        let fixed = core[0] & 12 != 0;
                        let mut fields = BTreeMap::from([("fixed".into(), Sample::boolean(fixed))]);
                        if !fixed {
                            // NOT_SIM is sleep. STATIC (16) also occurs during
                            // creation before queued revival, and is not sleep.
                            fields.insert("sleeping".into(), Sample::boolean(core[0x60] == 8));
                            for field in CORE_FIELDS {
                                let mut bits = Vec::new();
                                for i in 0..field.count {
                                    let at = field.offset
                                        + if field.name == "last_psi_matrix" {
                                            i / 3 * 32 + i % 3 * 8
                                        } else {
                                            i * field.stride
                                        };
                                    bits.push(if field.format == "f32" {
                                        u64::from(word(core, at)?)
                                    } else {
                                        u64::from_le_bytes(core[at..at + 8].try_into()?)
                                    });
                                }
                                fields.insert(
                                    format!("core.{}", field.name),
                                    Sample {
                                        format: field.format,
                                        bits,
                                    },
                                );
                            }
                        }
                        if self.matrices {
                            let matrix = self
                                .entity_matrices
                                .get(id)
                                .ok_or_else(|| format!("missing live entity matrix for {id}"))?;
                            fields.insert(
                                "world_matrix".into(),
                                Sample {
                                    format: "f32",
                                    bits: (0..16)
                                        .map(|i| word(&matrix.bytes, i * 4).map(u64::from))
                                        .collect::<Result<_, _>>()?,
                                },
                            );
                        }
                        let name_bytes = self
                            .names
                            .get(id)
                            .ok_or_else(|| format!("unnamed physical object {id}"))?
                            .clone();
                        let name = String::from_utf8_lossy(&name_bytes).into_owned();
                        if self.capture_sphere_addresses && word(raw, 4)? == 3 {
                            sphere_addresses.insert(name_bytes.clone(), word(raw, 0xb0)?);
                        }
                        bodies.push(BodySample {
                            id: *id,
                            name,
                            name_bytes,
                            fields,
                        });
                    }
                    return Ok(Some(WorldFrame {
                        sequence: seq,
                        display_frame: frame,
                        input_index,
                        bodies,
                        sphere_addresses,
                    }));
                }
                255 => {
                    if begin.is_some()
                        || size != 16
                        || u64::from(word(&bytes, 12)?) != self.records - 1
                    {
                        return Err("invalid world shutdown footer".into());
                    }
                    self.footer_verified = true;
                }
                _ => (),
            }
        }
    }
}
