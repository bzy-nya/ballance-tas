//! The Core asset pack encoding of prepared collision geometry.
use crate::{
    Result,
    resources::native::geometry::{Reader, Writer},
};
use ballance_physics::world::collision::{MeshImage, MeshNodeImage, Triangle};
use std::io::Write;

pub(super) fn write_mesh(image: &MeshImage, writer: &mut Writer<impl Write>) -> Result<()> {
    writer.list(&image.vertices, |w, vertex| {
        for &value in vertex {
            w.f64(value)?;
        }
        Ok(())
    })?;
    writer.list(&image.triangles, |w, triangle| {
        for &value in triangle.vertices.iter().flatten() {
            w.f64(value)?;
        }
        w.u32(triangle.feature)
    })?;
    writer.list(&image.nodes, |w, node| {
        for value in node.bounds().into_iter().flatten() {
            w.f64(value)?;
        }
        w.count(node.start)?;
        w.count(node.end)?;
        if let Some([left, right]) = node.children {
            w.count(left)?;
            w.count(right)
        } else {
            w.u32(u32::MAX)?;
            w.u32(u32::MAX)
        }
    })
}

pub(super) fn read_mesh(reader: &mut Reader<'_>) -> Result<MeshImage> {
    Ok(MeshImage {
        vertices: reader.list(24, Reader::doubles)?,
        triangles: reader.list(76, |r| {
            Ok(Triangle {
                vertices: [r.doubles()?, r.doubles()?, r.doubles()?],
                feature: r.u32()?,
            })
        })?,
        nodes: reader.list(64, |r| {
            let bounds = [r.doubles()?, r.doubles()?];
            let start = r.u32()? as usize;
            let end = r.u32()? as usize;
            let left = r.u32()?;
            let right = r.u32()?;
            let children =
                (left != u32::MAX || right != u32::MAX).then_some([left as usize, right as usize]);
            Ok(MeshNodeImage::new(bounds, start, end, children))
        })?,
    })
}
