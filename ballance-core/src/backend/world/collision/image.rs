use super::{MeshImage, Node, Triangle};
use crate::{
    Result,
    backend::world::math::Aabb,
    resources::native::geometry::{Reader, Writer},
};
use std::io::Write;

impl MeshImage {
    pub(crate) fn write_binary(&self, writer: &mut Writer<impl Write>) -> Result<()> {
        writer.list(&self.vertices, |w, vertex| {
            for &value in vertex {
                w.f64(value)?;
            }
            Ok(())
        })?;
        writer.list(&self.triangles, |w, triangle| {
            for &value in triangle.vertices.iter().flatten() {
                w.f64(value)?;
            }
            w.u32(triangle.feature)
        })?;
        writer.list(&self.nodes, |w, node| {
            for value in node.bounds.min.into_iter().chain(node.bounds.max) {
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

    pub(crate) fn read_binary(reader: &mut Reader<'_>) -> Result<Self> {
        Ok(Self {
            vertices: reader.list(24, Reader::doubles)?,
            triangles: reader.list(76, |r| {
                Ok(Triangle {
                    vertices: [r.doubles()?, r.doubles()?, r.doubles()?],
                    feature: r.u32()?,
                })
            })?,
            nodes: reader.list(64, |r| {
                let bounds = Aabb {
                    min: r.doubles()?,
                    max: r.doubles()?,
                };
                let start = r.u32()? as usize;
                let end = r.u32()? as usize;
                let left = r.u32()?;
                let right = r.u32()?;
                Ok(Node {
                    bounds,
                    start,
                    end,
                    children: (left != u32::MAX || right != u32::MAX)
                        .then_some([left as usize, right as usize]),
                })
            })?,
        })
    }
}
