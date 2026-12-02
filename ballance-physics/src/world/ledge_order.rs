//! Order of triangle ledges in the balanced compact-surface tree.
//! This affects equal-time mindist events even though the BVH query geometry
//! itself can use a different acceleration structure.
use super::{
    collision::{CompactLeaf, Triangle},
    math::*,
};
use crate::numerics::{Extended, load, square_root, store_double, store_single};
use rustc_apfloat::Round;
use std::{borrow::Cow, collections::BTreeMap};

struct Leaf {
    center: V,
    min: [f32; 3],
    max: [f32; 3],
    negative_min_rounded_to_zero: [bool; 3],
    positive_max_rounded_to_zero: [bool; 3],
}
impl Leaf {
    fn new(bounds: Aabb) -> Self {
        let center = std::array::from_fn(|i| bounds.max[i] * 0.5 + bounds.min[i] * 0.5);
        let delta = sub(bounds.max, center).map(load);
        let square = ((delta[0] * delta[0]) + (delta[1] * delta[1])) + (delta[2] * delta[2]);
        let radius = store_double(square_root(square));
        let step = load(radius) * load(1. / 250.);
        let size = std::array::from_fn::<_, 3, _>(|i| {
            (((load(bounds.max[i]) - load(center[i])) / step)
                .to_i128_r(32, Round::TowardZero, &mut false)
                .value
                + 1)
            .clamp(0, 255) as u32
        });
        let edges = size.map(|s| step * load(f64::from(s)));
        let min = std::array::from_fn(|i| {
            let v = load(center[i]) - edges[i];
            if i == 2 { v } else { load(store_double(v)) }
        });
        let max = std::array::from_fn(|i| {
            let v = load(center[i]) + load(store_double(edges[i]));
            if i == 0 { v } else { load(store_double(v)) }
        });
        Self::from_extents(center, min, max)
    }

    fn from_extents(center: V, min: [Extended; 3], max: [Extended; 3]) -> Self {
        let rounded_min = min.map(store_single);
        let rounded_max = max.map(store_single);
        // calculate_boundingbox compares an x87 value with the saved f32
        // then stores f32 (0x10038bfb–0x10038c70). Nearest-even rounding is
        // monotone. Only equal numeric f32 values with different zero signs
        // can require a store that the rounded comparison would skip.
        let negative_min_rounded_to_zero = std::array::from_fn(|axis| {
            rounded_min[axis].to_bits() == (-0.0_f32).to_bits() && !min[axis].is_zero()
        });
        let positive_max_rounded_to_zero =
            std::array::from_fn(|axis| rounded_max[axis].to_bits() == 0 && !max[axis].is_zero());
        Self {
            center,
            min: rounded_min,
            max: rounded_max,
            negative_min_rounded_to_zero,
            positive_max_rounded_to_zero,
        }
    }
}

#[derive(Debug, Clone)]
struct Node {
    bounds: CompactLeaf,
    item: CompactItem,
}
#[derive(Debug, Clone, Copy)]
enum CompactItem {
    Branch { end: usize },
    Triangle(usize),
}

#[derive(Debug, Clone)]
pub(super) struct Tree {
    triangles: Vec<Triangle>,
    nodes: Vec<Node>,
    ranks: BTreeMap<u32, usize>,
}
impl Tree {
    pub fn new(triangles: &[Triangle]) -> Self {
        let mut input = triangles.to_vec();
        input.sort_by_key(|t| t.feature);
        let leaves = input
            .iter()
            .map(|triangle| Leaf::new(triangle.bounds()))
            .collect::<Vec<_>>();
        let mut ordered = Vec::new();
        let mut nodes = Vec::new();
        partition(
            &input,
            &leaves,
            &(0..leaves.len()).collect::<Vec<_>>(),
            &mut ordered,
            &mut nodes,
        );
        let ranks = ordered
            .into_iter()
            .enumerate()
            .map(|(rank, index)| (input[index].feature, rank))
            .collect();
        Self {
            triangles: input,
            nodes,
            ranks,
        }
    }
    pub fn ranks(&self) -> &BTreeMap<u32, usize> {
        &self.ranks
    }
    pub fn query_into(&self, center: V, radius: f64, out: &mut Vec<Triangle>) {
        out.clear();
        // Nodes are in native depth-first order. A rejected internal
        // node skips its whole subtree without touching its triangles.
        let mut i = 0;
        while i < self.nodes.len() {
            let node = &self.nodes[i];
            i += 1;
            match (node.bounds.intersects(center, radius), node.item) {
                (false, CompactItem::Branch { end }) => i = end,
                (true, CompactItem::Triangle(index)) => out.push(self.triangles[index]),
                _ => {}
            }
        }
    }
}

fn bounds(leaves: &[Leaf], ids: &[usize]) -> Aabb {
    let mut min = [1e6_f32; 3];
    let mut max = [-1e6_f32; 3];
    for &index in ids {
        let leaf = &leaves[index];
        for i in 0..3 {
            if leaf.min[i] < min[i]
                || (min[i].to_bits() == 0 && leaf.negative_min_rounded_to_zero[i])
            {
                min[i] = leaf.min[i];
            }
            if leaf.max[i] > max[i]
                || (max[i].to_bits() == (-0.0_f32).to_bits()
                    && leaf.positive_max_rounded_to_zero[i])
            {
                max[i] = leaf.max[i];
            }
        }
    }
    Aabb {
        min: min.map(f64::from),
        max: max.map(f64::from),
    }
}

fn cost(leaves: &[Leaf], ids: &[usize]) -> crate::numerics::Extended {
    let b = bounds(leaves, ids);
    let d = std::array::from_fn::<_, 3, _>(|i| (load(b.max[i]) - load(b.min[i])).abs());
    (d[2] * d[1]) * d[0]
}
fn partition(
    triangles: &[Triangle],
    leaves: &[Leaf],
    ids: &[usize],
    out: &mut Vec<usize>,
    nodes: &mut Vec<Node>,
) {
    if let [index] = ids {
        out.push(*index);
        nodes.push(Node {
            bounds: CompactLeaf::new(&triangles[*index]),
            item: CompactItem::Triangle(*index),
        });
        return;
    }
    let id = nodes.len();
    nodes.push(Node {
        bounds: CompactLeaf::from_bounds(bounds(leaves, ids)),
        item: CompactItem::Branch { end: 0 },
    });
    let [left, right] = split(leaves, ids);
    partition(triangles, leaves, &left, out, nodes);
    partition(triangles, leaves, &right, out, nodes);
    nodes[id].item = CompactItem::Branch { end: nodes.len() };
}

pub(super) fn compact_ledge_order(bounds: impl IntoIterator<Item = Aabb>) -> Vec<usize> {
    fn visit(leaves: &[Leaf], indices: &[usize], order: &mut Vec<usize>) {
        if indices.len() <= 2 {
            order.extend(indices);
        } else {
            let [left, right] = split(leaves, indices);
            visit(leaves, &left, order);
            visit(leaves, &right, order);
        }
    }
    let leaves = bounds.into_iter().map(Leaf::new).collect::<Vec<_>>();
    let indices = (0..leaves.len()).collect::<Vec<_>>();
    let mut order = Vec::with_capacity(leaves.len());
    visit(&leaves, &indices, &mut order);
    order
}

fn split<'a>(leaves: &[Leaf], ids: &'a [usize]) -> [Cow<'a, [usize]>; 2] {
    if ids.len() == 2 {
        return [Cow::Borrowed(&ids[..1]), Cow::Borrowed(&ids[1..])];
    }
    let box_ = bounds(leaves, ids);
    let splits = std::array::from_fn::<_, 3, _>(|axis| {
        let median = box_.min[axis] + (box_.max[axis] - box_.min[axis]) * 0.5;
        let epsilon = f64::from(1e-6_f32);
        let mut toggle = true;
        let mut left = Vec::new();
        let mut right = Vec::new();
        for (i, &index) in ids.iter().enumerate() {
            let center = leaves[index].center[axis];
            let side = if center < median - epsilon {
                true
            } else if center > median + epsilon {
                false
            } else {
                let neighbor =
                    leaves[ids[if i + 1 == ids.len() { i - 1 } else { i + 1 }]].center[axis];
                if neighbor < median - epsilon {
                    false
                } else if neighbor > median + epsilon {
                    true
                } else {
                    let side = toggle;
                    toggle = !toggle;
                    side
                }
            };
            if side {
                left.push(index);
            } else {
                right.push(index);
            }
        }
        let score = if left.is_empty() || right.is_empty() {
            f32::INFINITY
        } else {
            store_single(cost(leaves, &left) + cost(leaves, &right))
        };
        (left, right, score)
    });
    let axis = if splits[0].2 < splits[1].2 {
        if splits[0].2 < splits[2].2 { 0 } else { 2 }
    } else if splits[1].2 < splits[2].2 {
        1
    } else {
        2
    };
    let (left, right, _) = splits.into_iter().nth(axis).unwrap();
    if left.is_empty() || right.is_empty() {
        let middle = ids.len() / 2;
        [Cow::Borrowed(&ids[..middle]), Cow::Borrowed(&ids[middle..])]
    } else {
        [Cow::Owned(left), Cow::Owned(right)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_leaf_extents_keep_the_original_zero_sign() {
        let tiny = load(1e-49);
        let zero = load(0.0);
        let extents = [
            [[zero, -zero, zero], [-zero, -zero, zero]],
            [[-tiny, zero, -zero], [tiny, zero, -zero]],
        ];
        let leaves = extents.map(|[min, max]| Leaf::from_extents([0.; 3], min, max));
        for indices in [[0, 1], [1, 0]] {
            let mut expected = [[1e6_f32; 3], [-1e6_f32; 3]];
            for index in indices {
                let [min, max] = extents[index];
                for axis in 0..3 {
                    if min[axis] < load(f64::from(expected[0][axis])) {
                        expected[0][axis] = store_single(min[axis]);
                    }
                    if max[axis] > load(f64::from(expected[1][axis])) {
                        expected[1][axis] = store_single(max[axis]);
                    }
                }
            }
            let result = bounds(&leaves, &indices);
            assert_eq!(
                [result.min, result.max].map(|axes| axes.map(f64::to_bits)),
                expected.map(|axes| axes.map(|v| f64::from(v).to_bits())),
            );
        }
    }
}
