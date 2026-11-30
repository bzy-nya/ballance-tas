//! Prepared collision geometry. The digest identifies the exact construction inputs.
mod binary;
use crate::{
    Error, Result,
    error::physics_error,
    physics::world::{
        Shape,
        collision::{CollisionMesh, MeshImage},
    },
};
use ballance_host::assets::geometry::Mesh;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

pub(crate) type SurfaceKey = [u8; 32];
pub(crate) type PtrSurfaceKey = ([u64; 3], Vec<(bool, usize, usize, usize)>);

pub(crate) fn ptr_key(scale: [f64; 3], parts: &[(bool, &Mesh)]) -> PtrSurfaceKey {
    (
        scale.map(f64::to_bits),
        parts
            .iter()
            .map(|&(convex, mesh)| {
                (
                    convex,
                    mesh as *const Mesh as usize,
                    mesh.positions.len(),
                    mesh.triangles.len(),
                )
            })
            .collect(),
    )
}

pub(crate) fn fingerprint(scale: [f64; 3], parts: &[(bool, &Mesh)]) -> SurfaceKey {
    let mut hash = Sha256::new();
    let mut buf = [0u8; 4096];
    let mut len = 0usize;
    let push_bytes = |hash: &mut Sha256, buf: &mut [u8; 4096], len: &mut usize, bytes: &[u8]| {
        if *len + bytes.len() > buf.len() {
            hash.update(&buf[..*len]);
            *len = 0;
        }
        buf[*len..*len + bytes.len()].copy_from_slice(bytes);
        *len += bytes.len();
    };
    for axis in scale {
        push_bytes(&mut hash, &mut buf, &mut len, &axis.to_bits().to_le_bytes());
    }
    push_bytes(
        &mut hash,
        &mut buf,
        &mut len,
        &(parts.len() as u64).to_le_bytes(),
    );
    for &(convex, mesh) in parts {
        push_bytes(&mut hash, &mut buf, &mut len, &[u8::from(convex)]);
        push_bytes(
            &mut hash,
            &mut buf,
            &mut len,
            &(mesh.positions.len() as u64).to_le_bytes(),
        );
        for pos in &mesh.positions {
            if len + 12 > buf.len() {
                hash.update(&buf[..len]);
                len = 0;
            }
            buf[len..len + 4].copy_from_slice(&pos[0].to_bits().to_le_bytes());
            buf[len + 4..len + 8].copy_from_slice(&pos[1].to_bits().to_le_bytes());
            buf[len + 8..len + 12].copy_from_slice(&pos[2].to_bits().to_le_bytes());
            len += 12;
        }
        if !convex {
            push_bytes(
                &mut hash,
                &mut buf,
                &mut len,
                &(mesh.triangles.len() as u64).to_le_bytes(),
            );
            for tri in &mesh.triangles {
                if len + 6 > buf.len() {
                    hash.update(&buf[..len]);
                    len = 0;
                }
                buf[len..len + 2].copy_from_slice(&tri[0].to_le_bytes());
                buf[len + 2..len + 4].copy_from_slice(&tri[1].to_le_bytes());
                buf[len + 4..len + 6].copy_from_slice(&tri[2].to_le_bytes());
                len += 6;
            }
        }
    }
    if len > 0 {
        hash.update(&buf[..len]);
    }
    hash.finalize().into()
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SurfaceImage(Vec<(SurfaceKey, Part)>);

impl SurfaceImage {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn write_binary(
        &self,
        writer: &mut crate::resources::native::geometry::Writer<impl std::io::Write>,
    ) -> Result<()> {
        writer.list(&self.0, |writer, (key, surface)| {
            writer.bytes(key)?;
            surface.write_binary(writer)
        })
    }

    pub(crate) fn read_binary(
        reader: &mut crate::resources::native::geometry::Reader<'_>,
    ) -> Result<Self> {
        Ok(Self(reader.list(36, |reader| {
            let key = reader.take(32)?.try_into().unwrap();
            Ok((key, Part::read_binary(reader, true)?))
        })?))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Part {
    Convex(MeshImage),
    Concave(MeshImage),
    Compound(Vec<Part>),
}

impl Part {
    fn write_binary(
        &self,
        writer: &mut crate::resources::native::geometry::Writer<impl std::io::Write>,
    ) -> Result<()> {
        writer.u32(match self {
            Self::Convex(_) => 0,
            Self::Concave(_) => 1,
            Self::Compound(_) => 2,
        })?;
        match self {
            Self::Convex(mesh) | Self::Concave(mesh) => binary::write_mesh(mesh, writer),
            Self::Compound(parts) => writer.list(parts, |writer, part| part.write_binary(writer)),
        }
    }

    fn read_binary(
        reader: &mut crate::resources::native::geometry::Reader<'_>,
        compound: bool,
    ) -> Result<Self> {
        Ok(match reader.u32()? {
            0 => Self::Convex(binary::read_mesh(reader)?),
            1 => Self::Concave(binary::read_mesh(reader)?),
            2 if compound => {
                Self::Compound(reader.list(4, |reader| Self::read_binary(reader, false))?)
            }
            _ => return Err(Error("invalid native collision surface type".into())),
        })
    }
    fn capture(shape: &Shape) -> Self {
        match shape {
            Shape::Convex(mesh) => Self::Convex(mesh.image()),
            Shape::TriangleMesh(mesh) => Self::Concave(mesh.image()),
            Shape::Compound(parts) => Self::Compound(parts.iter().map(Self::capture).collect()),
            Shape::Sphere(_) => unreachable!("spheres bypass surface construction"),
        }
    }

    fn load(self) -> Result<Shape> {
        Ok(match self {
            Self::Convex(mesh) => Shape::Convex(Arc::new(
                CollisionMesh::from_image(mesh).map_err(physics_error)?,
            )),
            Self::Concave(mesh) => Shape::TriangleMesh(Arc::new(
                CollisionMesh::from_image(mesh).map_err(physics_error)?,
            )),
            Self::Compound(parts) => {
                if parts.is_empty() || parts.iter().any(|p| matches!(p, Self::Compound(_))) {
                    return Err(Error("invalid prepared compound surface".into()));
                }
                Shape::Compound(parts.into_iter().map(Self::load).collect::<Result<_>>()?)
            }
        })
    }
}

#[derive(Debug)]
pub(crate) enum SurfaceCache {
    Prepared {
        by_digest: BTreeMap<SurfaceKey, Shape>,
        by_ptr: Mutex<HashMap<PtrSurfaceKey, Shape>>,
    },
    Capture(Mutex<BTreeMap<SurfaceKey, Shape>>),
}

impl SurfaceCache {
    pub(crate) fn load(image: SurfaceImage) -> Result<Option<Arc<Self>>> {
        if image.is_empty() {
            return Ok(None);
        }
        let mut shapes = BTreeMap::new();
        for (digest, part) in image.0 {
            if shapes.insert(digest, part.load()?).is_some() {
                return Err(Error("duplicate prepared collision surface".into()));
            }
        }
        Ok(Some(Arc::new(Self::Prepared {
            by_digest: shapes,
            by_ptr: Mutex::new(HashMap::new()),
        })))
    }

    pub(crate) fn get_by_ptr(&self, key: &PtrSurfaceKey) -> Option<Shape> {
        match self {
            Self::Prepared { by_ptr, .. } => by_ptr.lock().unwrap().get(key).cloned(),
            Self::Capture(_) => None,
        }
    }

    pub(crate) fn record_ptr(&self, key: PtrSurfaceKey, shape: &Shape) {
        if let Self::Prepared { by_ptr, .. } = self {
            by_ptr
                .lock()
                .unwrap()
                .entry(key)
                .or_insert_with(|| shape.clone());
        }
    }

    pub(crate) fn get(&self, key: &SurfaceKey) -> Option<Shape> {
        match self {
            Self::Prepared { by_digest, .. } => by_digest.get(key).cloned(),
            Self::Capture(entries) => entries.lock().unwrap().get(key).cloned(),
        }
    }

    pub(crate) fn record(&self, key: SurfaceKey, shape: &Shape) {
        if let Self::Capture(entries) = self {
            entries
                .lock()
                .unwrap()
                .entry(key)
                .or_insert_with(|| shape.clone());
        }
    }

    pub(crate) fn image(&self) -> SurfaceImage {
        let Self::Capture(entries) = self else {
            return SurfaceImage::default();
        };
        SurfaceImage(
            entries
                .lock()
                .unwrap()
                .iter()
                .map(|(&key, shape)| (key, Part::capture(shape)))
                .collect(),
        )
    }
}
