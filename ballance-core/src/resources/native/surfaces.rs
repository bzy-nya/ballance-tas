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
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use virtools_runtime::assets::geometry::Mesh;

pub(crate) type SurfaceKey = [u8; 32];

pub(crate) fn fingerprint(scale: [f64; 3], parts: &[(bool, &Mesh)]) -> SurfaceKey {
    let mut hash = Sha256::new();
    for axis in scale {
        hash.update(axis.to_bits().to_le_bytes());
    }
    hash.update((parts.len() as u64).to_le_bytes());
    for &(convex, mesh) in parts {
        hash.update([u8::from(convex)]);
        hash.update((mesh.positions.len() as u64).to_le_bytes());
        for value in mesh.positions.iter().flatten() {
            hash.update(value.to_bits().to_le_bytes());
        }
        if !convex {
            hash.update((mesh.triangles.len() as u64).to_le_bytes());
            for index in mesh.triangles.iter().flatten() {
                hash.update(index.to_le_bytes());
            }
        }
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
            Self::Convex(mesh) => Shape::Convex(Arc::new(CollisionMesh::from_image(mesh).map_err(physics_error)?)),
            Self::Concave(mesh) => Shape::TriangleMesh(Arc::new(CollisionMesh::from_image(mesh).map_err(physics_error)?)),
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
    Prepared(BTreeMap<SurfaceKey, Shape>),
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
        Ok(Some(Arc::new(Self::Prepared(shapes))))
    }

    pub(crate) fn get(&self, key: &SurfaceKey) -> Option<Shape> {
        match self {
            Self::Prepared(entries) => entries.get(key).cloned(),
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
