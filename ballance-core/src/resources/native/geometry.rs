//! Lossless fixed-width geometry records for native packs.
use crate::{Error, Result};
use std::io::Write;
use virtools_runtime::assets::geometry::Mesh;

pub(crate) struct Writer<W>(pub W);

macro_rules! numbers {
    ($(($read:ident, $write:ident, $type:ty, $width:expr)),*) => {
        impl<W: Write> Writer<W> {
            $(pub(crate) fn $write(&mut self, value: $type) -> Result<()> {
                self.bytes(&value.to_le_bytes())
            })*
        }
        impl Reader<'_> {
            $(pub(crate) fn $read(&mut self) -> Result<$type> {
                Ok(<$type>::from_le_bytes(self.take($width)?.try_into().unwrap()))
            })*
        }
    };
}
numbers!(
    (u16, u16, u16, 2),
    (u32, u32, u32, 4),
    (f32, f32, f32, 4),
    (f64, f64, f64, 8)
);

impl<W: Write> Writer<W> {
    pub(crate) fn bytes(&mut self, data: &[u8]) -> Result<()> {
        self.0
            .write_all(data)
            .map_err(|error| Error(error.to_string()))
    }
    pub(crate) fn count(&mut self, value: usize) -> Result<()> {
        self.u32(
            value
                .try_into()
                .map_err(|_| Error("native geometry count exceeds u32".into()))?,
        )
    }
    pub(crate) fn list<T>(
        &mut self,
        values: &[T],
        mut write: impl FnMut(&mut Self, &T) -> Result<()>,
    ) -> Result<()> {
        self.count(values.len())?;
        for value in values {
            write(self, value)?;
        }
        Ok(())
    }
}

pub(crate) struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .0
            .split_at_checked(size)
            .ok_or_else(|| Error("truncated native geometry".into()))?;
        self.0 = tail;
        Ok(head)
    }
    pub(crate) fn count(&mut self, width: usize) -> Result<usize> {
        let len = self.u32()? as usize;
        if len > self.0.len() / width {
            return Err(Error("native geometry count exceeds its section".into()));
        }
        Ok(len)
    }
    pub(crate) fn list<T>(
        &mut self,
        width: usize,
        mut read: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<Vec<T>> {
        let len = self.count(width)?;
        (0..len).map(|_| read(self)).collect()
    }
    pub(crate) fn finish(self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error("trailing native geometry bytes".into()))
        }
    }
    pub(crate) fn doubles<const N: usize>(&mut self) -> Result<[f64; N]> {
        let mut values = [0.; N];
        for value in &mut values {
            *value = self.f64()?;
        }
        Ok(values)
    }
    fn floats<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut values = [0.; N];
        for value in &mut values {
            *value = self.f32()?;
        }
        Ok(values)
    }
}

pub(super) fn write_mesh(writer: &mut Writer<impl Write>, mesh: &Mesh) -> Result<()> {
    writer.u32(mesh.flags)?;
    fn floats<const N: usize, W: Write>(writer: &mut Writer<W>, values: &[f32; N]) -> Result<()> {
        for &value in values {
            writer.f32(value)?;
        }
        Ok(())
    }
    writer.list(&mesh.positions, floats)?;
    writer.list(&mesh.normals, floats)?;
    writer.list(&mesh.uvs, floats)?;
    writer.list(&mesh.colors, floats)?;
    writer.list(&mesh.triangles, |writer, values| {
        for &value in values {
            writer.u16(value)?;
        }
        Ok(())
    })?;
    writer.list(&mesh.material_indices, |w, &value| w.u16(value))?;
    writer.list(&mesh.materials, |w, &value| {
        w.u32(value.unwrap_or(u32::MAX))
    })
}

pub(super) fn read_mesh(reader: &mut Reader<'_>) -> Result<Mesh> {
    Ok(Mesh {
        flags: reader.u32()?,
        positions: reader.list(12, Reader::floats)?,
        normals: reader.list(12, Reader::floats)?,
        uvs: reader.list(8, Reader::floats)?,
        colors: reader.list(16, Reader::floats)?,
        triangles: reader.list(6, |r| Ok([r.u16()?, r.u16()?, r.u16()?]))?,
        material_indices: reader.list(2, Reader::u16)?,
        materials: reader.list(4, |r| {
            let value = r.u32()?;
            Ok((value != u32::MAX).then_some(value))
        })?,
    })
}
