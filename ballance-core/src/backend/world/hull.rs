//! Restore polygonal facets before the surface builder's 2D triangulation.
//! An incremental hull's arbitrary coplanar diagonals change sector events.
use super::math::*;
use crate::backend::numerics::{load, square_root, store_double};
use crate::{Error, Result};
use crate::backend::numerics::Extended;

fn plane_dot(a: V, b: V) -> Extended {
    let [x, y, z] = std::array::from_fn(|i| load(a[i]) * load(b[i]));
    (z + y) + x
}

// qh_sethyperplane_gauss, 0x10050630, with the 3D row layout from
// qh_setfacetplane (qhull_geom.cxx, 0x1004fc20).
fn gaussian_plane(a: V, b: V, c: V, orientation: V) -> (V, f64) {
    let mut rows = [sub(b, a), sub(c, a)];
    if rows[1][0].abs() > rows[0][0].abs() {
        rows.swap(0, 1);
    }
    let [first, mut second] = rows;
    if first[0] != 0. {
        let factor = load(second[0]) / load(first[0]);
        for axis in 1..3 {
            second[axis] =
                store_double(load(second[axis]) - (factor * load(first[axis])));
        }
    }
    let mut normal = [0., 0., 1.];
    for (i, row) in [(1, second), (0, first)] {
        if row[i] == 0. {
            normal[i] = 1.;
            normal[(i + 1)..].fill(0.);
            continue;
        }
        let mut component = 0.;
        for axis in (i + 1)..3 {
            component = store_double(
                load(component) - (load(row[axis]) * load(normal[axis])),
            );
        }
        normal[i] = store_double(load(component) / load(row[i]));
    }
    let length = square_root(plane_dot(normal, normal));
    let divisor = if plane_dot(normal, orientation) < load(0.) {
        -length
    } else {
        length
    };
    normal = normal.map(|v| store_double(load(v) / divisor));
    let mut offset = 0.;
    for axis in 0..3 {
        offset = store_double(load(offset) - (load(a[axis]) * load(normal[axis])));
    }
    (normal, offset)
}

#[derive(Clone)]
struct Facet {
    vertices: Vec<usize>,
    normal: V,
    offset: f64,
    top: bool,
    simplicial: bool,
    ridges: Vec<usize>,
    outside: Vec<usize>,
}
struct Ridge {
    vertices: [usize; 2],
    facets: [usize; 2],
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum PartitionSearch {
    Directed,
    DirectedChecked,
    Cyclic,
}
struct Hull<'a> {
    points: &'a [V],
    interior: V,
    facets: Vec<Facet>,
    order: Vec<usize>,
    ridges: Vec<Ridge>,
}
fn erase<T: PartialEq>(set: &mut Vec<T>, value: T) {
    if let Some(i) = set.iter().position(|v| *v == value) {
        set.swap_remove(i);
    }
}
// qh_getmergeset_initial (0x1005cd80) calls the MSVCRT qsort import
// with qh_comparemerge. Mirror the Env_A runtime's qsort_s ordering
// (msvcrt.dll RVA 0x561f0), including permutations of equal merge types.
fn sort_merge_queue(queue: &mut [(bool, usize, usize)]) {
    if queue.len() <= 8 {
        // Shortsort moves the first strict maximum to the end.
        for end in (1..queue.len()).rev() {
            let mut best = 0;
            for current in 1..=end {
                if queue[current].0 > queue[best].0 {
                    best = current;
                }
            }
            queue.swap(best, end);
        }
        return;
    }
    let end = queue.len() - 1;
    let middle = queue.len() / 2;
    for (a, b) in [(0, middle), (0, end), (middle, end)] {
        if queue[a].0 > queue[b].0 {
            queue.swap(a, b);
        }
    }
    let pivot = queue[middle].0;
    let mut left = 1;
    let mut right = end - 1;
    while left <= right {
        while left <= right && queue[left].0 <= pivot {
            left += 1;
        }
        while left <= right && queue[right].0 > pivot {
            right -= 1;
        }
        if left <= right {
            queue.swap(left, right);
            left += 1;
            right -= 1;
        }
    }
    while right > 0 && queue[right].0 == pivot {
        right -= 1;
    }
    sort_merge_queue(&mut queue[..=right]);
    sort_merge_queue(&mut queue[left..]);
}
impl Hull<'_> {
    fn facet(&mut self, vertices: Vec<usize>) -> usize {
        let [a, b, c] = [vertices[0], vertices[1], vertices[2]].map(|i| self.points[i]);
        let difference = |p: V| std::array::from_fn::<_, 3, _>(|i| load(p[i]) - load(a[i]));
        let [u, v] = [difference(b), difference(c)];
        let raw = std::array::from_fn(|i| {
            let j = (i + 1) % 3;
            let k = (i + 2) % 3;
            store_double((u[j] * v[k]) - (u[k] * v[j]))
        });
        // Qhull's determinant normal is the negative of this cross product.
        let top = plane_dot(raw, sub(self.interior, a)) > load(0.);
        let length = square_root(plane_dot(raw, raw));
        let mut normal = if length > load(0.) {
            let divisor = if top { -length } else { length };
            raw.map(|v| store_double(load(v) / divisor))
        } else {
            [0., 1., 0.]
        };
        // qh_sethyperplane_det (0x100502e8..0x1005033f) publishes offset
        // as f64 and keeps its wide value for the defining-vertex check.
        let dot_offset = -plane_dot(normal, a);
        let mut offset = store_double(dot_offset);
        if [c, b]
            .into_iter()
            .any(|point| (plane_dot(normal, point) + dot_offset).abs() > load(1e-18))
        {
            (normal, offset) = gaussian_plane(a, b, c, normal);
        }
        let id = self.facets.len();
        self.facets.push(Facet {
            vertices,
            normal,
            offset,
            top,
            simplicial: true,
            ridges: vec![],
            outside: vec![],
        });
        self.order.push(id);
        id
    }
    fn distance(&self, f: usize, p: usize) -> f64 {
        self.distance_from(f, self.points[p])
    }
    fn distance_from(&self, f: usize, point: V) -> f64 {
        let facet = &self.facets[f];
        store_double(plane_dot(facet.normal, point) + load(facet.offset))
    }
    fn centrum(&self, id: usize) -> V {
        let f = &self.facets[id];
        let center = std::array::from_fn(|axis| {
            let sum = f.vertices.iter().fold(0., |acc, &p| {
                store_double(load(acc) + load(self.points[p][axis]))
            });
            store_double(load(sum) / load(f.vertices.len() as f64))
        });
        let dist = load(self.distance_from(id, center));
        std::array::from_fn(|i| {
            store_double(load(center[i]) - (dist * load(f.normal[i])))
        })
    }
    fn checkzero(&self, horizons: &[(usize, usize)]) -> bool {
        // Ordinary 3D check for the horizon/simplex paths.
        horizons.iter().all(|&(facet, horizon)| {
            self.facets[horizon].simplicial
                && self.edges(facet).iter().all(|&(_, neighbor)| {
                    let (top, bottom) = if neighbor == horizon {
                        (horizon, facet)
                    } else {
                        (facet, neighbor)
                    };
                    self.facets[top]
                        .vertices
                        .iter()
                        .find(|v| !self.facets[bottom].vertices.contains(v))
                        .is_some_and(|&vertex| self.distance(bottom, vertex) < -1e-18)
                })
        })
    }
    fn best_neighbor(
        &self,
        source: usize,
        horizon: Option<usize>,
    ) -> Option<(usize, f64, f64, f64)> {
        let mut edges = self.edges(source);
        if let Some(i) = horizon.and_then(|id| edges.iter().position(|&(_, v)| v == id)) {
            let horizon = edges.remove(i);
            edges.insert(0, horizon);
        }
        let mut result = None;
        for (_, target) in edges {
            let mut min = 0_f64;
            let mut max = 0_f64;
            for &p in &self.facets[source].vertices {
                if self.facets[target].vertices.contains(&p) {
                    continue;
                }
                let dist = self.distance(target, p);
                min = min.min(dist);
                max = max.max(dist);
            }
            let error = max.max(-min);
            if result.is_none_or(|(_, best, _, _)| error < best) {
                result = Some((target, error, min, max));
            }
        }
        result
    }
    fn premerge(
        &mut self,
        growth: &[(usize, usize)],
        forced: Vec<(usize, usize)>,
        rank: &[usize],
    ) -> Vec<(usize, usize)> {
        if forced.is_empty() && self.checkzero(growth) {
            return vec![];
        }
        let mut replaced = Vec::new();
        let mut new = growth.iter().map(|&(id, _)| id).collect::<Vec<_>>();
        for (source, target) in forced {
            if !self.order.contains(&source) || !self.order.contains(&target) {
                continue;
            }
            self.merge(source, target);
            replaced.push((source, target));
            self.facets[target]
                .vertices
                .sort_by_key(|&p| std::cmp::Reverse(rank[p]));
            if !new.contains(&target) {
                new.push(target);
            }
        }
        let mut pending = new.clone();
        while !pending.is_empty() {
            let mut seen = std::collections::BTreeSet::new();
            let mut queue = Vec::new();
            for facet in pending.drain(..) {
                if !self.order.contains(&facet) {
                    continue;
                }
                let mut edges = self.edges(facet);
                if let Some(horizon) = growth.iter().find_map(|&(a, b)| (a == facet).then_some(b))
                    && let Some(i) = edges.iter().position(|&(_, b)| b == horizon)
                {
                    let entry = edges.remove(i);
                    edges.insert(0, entry);
                }
                for (_, other) in edges {
                    if !seen.insert([facet.min(other), facet.max(other)]) {
                        continue;
                    }
                    let d0 = self.distance_from(other, self.centrum(facet));
                    let d1 = self.distance_from(facet, self.centrum(other));
                    let radius = 2e-18;
                    let concave = d0 > radius || d1 > radius;
                    if concave || d0 > -radius || d1 > -radius {
                        queue.push((concave, facet, other));
                    }
                }
            }
            sort_merge_queue(&mut queue);
            for (_, mut a, mut b) in queue.into_iter().rev() {
                if !self.order.contains(&a) || !self.order.contains(&b) {
                    continue;
                }
                if !new.contains(&a) {
                    std::mem::swap(&mut a, &mut b);
                }
                let horizon = |id| growth.iter().find_map(|&(f, n)| (f == id).then_some(n));
                let Some((ga, da, _, _)) = self.best_neighbor(a, horizon(a)) else {
                    continue;
                };
                let Some((gb, db, _, _)) = self.best_neighbor(b, horizon(b)) else {
                    continue;
                };
                let (source, target) = if da < db { (a, ga) } else { (b, gb) };
                self.merge(source, target);
                replaced.push((source, target));
                self.facets[target]
                    .vertices
                    .sort_by_key(|&p| std::cmp::Reverse(rank[p]));
                if !new.contains(&target) {
                    new.push(target);
                }
                if !pending.contains(&target) {
                    pending.push(target);
                }
            }
        }
        replaced
    }
    fn other(&self, r: usize, f: usize) -> usize {
        let x = self.ridges[r].facets;
        if x[0] == f { x[1] } else { x[0] }
    }
    fn neighbor(&self, f: usize, edge: [usize; 2]) -> Option<usize> {
        self.order
            .iter()
            .copied()
            .find(|&g| g != f && edge.iter().all(|v| self.facets[g].vertices.contains(v)))
    }
    fn edges(&self, f: usize) -> Vec<([usize; 2], usize)> {
        let facet = &self.facets[f];
        if facet.simplicial {
            (0..3)
                .filter_map(|skip| {
                    let mut v = facet
                        .vertices
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| i != skip)
                        .map(|(_, v)| *v);
                    let edge = [v.next().unwrap(), v.next().unwrap()];
                    self.neighbor(f, edge).map(|g| (edge, g))
                })
                .collect()
        } else {
            facet
                .ridges
                .iter()
                .map(|&r| (self.ridges[r].vertices, self.other(r, f)))
                .collect()
        }
    }
    fn makeridges(&mut self, f: usize) {
        if !self.facets[f].simplicial {
            return;
        }
        let edges = self.edges(f);
        self.facets[f].simplicial = false;
        for (skip, (vertices, g)) in edges.into_iter().enumerate() {
            if self.facets[f].ridges.iter().any(|&r| self.other(r, f) == g) {
                continue;
            }
            let top = self.facets[f].top ^ (skip & 1 != 0);
            let r = self.ridges.len();
            self.ridges.push(Ridge {
                vertices,
                facets: if top { [f, g] } else { [g, f] },
            });
            self.facets[f].ridges.push(r);
            self.facets[g].ridges.push(r);
        }
    }
    fn merge(&mut self, f: usize, g: usize) {
        self.makeridges(f);
        self.makeridges(g);
        // qh_mergefacet selects qh_mergesimplex for a triangular
        // source and qh_mergeridges (0x1005eba0) otherwise. The latter
        // deletes shared ridges from both sets before appending any.
        if self.facets[f].vertices.len() != 3 {
            let mut index = 0;
            while let Some(&r) = self.facets[g].ridges.get(index) {
                if self.other(r, g) == f {
                    self.facets[g].ridges.swap_remove(index);
                    erase(&mut self.facets[f].ridges, r);
                } else {
                    index += 1;
                }
            }
        }
        let ridges = self.facets[f].ridges.clone();
        for r in ridges {
            if self.other(r, f) == g {
                erase(&mut self.facets[g].ridges, r);
            } else {
                self.facets[g].ridges.push(r);
                let ends = &mut self.ridges[r].facets;
                if ends[0] == f {
                    ends[0] = g;
                } else {
                    ends[1] = g;
                }
            }
        }
        let added = self.facets[f].vertices.clone();
        for v in added {
            if !self.facets[g].vertices.contains(&v) {
                self.facets[g].vertices.push(v);
            }
        }
        self.facets[f].ridges.clear();
        self.order.retain(|&i| i != f && i != g);
        self.order.push(g);
    }
    fn add_outside(&mut self, facet: usize, point: usize, distance: f64) {
        // The final entry is the furthest point. The remaining entries keep
        // insertion order when a visible facet gives up its outside points.
        let outside = &self.facets[facet].outside;
        let index = match outside.last() {
            Some(&last) if self.distance(facet, last) >= distance => outside.len() - 1,
            _ => outside.len(),
        };
        self.facets[facet].outside.insert(index, point);
    }
    fn partition(&mut self, points: impl IntoIterator<Item = usize>, faces: &[usize]) {
        // qh_partitionall (0x1004d230) assigns points well outside each
        // initial face first, then partitions the remaining points together.
        let mut remaining = points.into_iter().collect::<Vec<_>>();
        for &facet in faces {
            remaining.retain(|&point| {
                let distance = self.distance(facet, point);
                if distance < 4e-14 {
                    return true;
                }
                self.add_outside(facet, point, distance);
                false
            });
        }
        self.partition_new(
            remaining,
            faces[0],
            faces,
            &[],
            &mut PartitionSearch::Cyclic,
        );
    }
    fn directed_partition(
        &self,
        point: usize,
        start: usize,
        facts: &[usize],
        horizons: &[(usize, usize)],
    ) -> (usize, f64, Vec<usize>) {
        let mut best = (start, self.distance(start, point));
        let mut visited = vec![start];
        if best.1 >= 1e-14 {
            return (best.0, best.1, visited);
        }
        let mut pending = vec![start];
        'search: while let Some(facet) = pending.pop() {
            let mut changed = false;
            for (_, neighbor) in self.ordered_edges(facet, horizons) {
                if !facts.contains(&neighbor) || visited.contains(&neighbor) {
                    continue;
                }
                visited.push(neighbor);
                let d = self.distance(neighbor, point);
                if d >= 1e-14 {
                    return (neighbor, d, visited);
                }
                if d < best.1 - 2e-18 {
                    continue;
                }
                if d > best.1 + 2e-18 {
                    best = (neighbor, d);
                    pending.clear();
                    pending.push(neighbor);
                    if changed {
                        visited.clear();
                        visited.push(neighbor);
                    }
                    continue 'search;
                }
                if d > best.1 {
                    best = (neighbor, d);
                    changed = true;
                }
                pending.push(neighbor);
            }
        }
        (best.0, best.1, visited)
    }
    fn ordered_edges(&self, facet: usize, horizons: &[(usize, usize)]) -> Vec<([usize; 2], usize)> {
        let mut edges = self.edges(facet);
        if let Some(horizon) = horizons
            .iter()
            .find_map(|&(f, h)| (f == facet).then_some(h))
            && let Some(i) = edges.iter().position(|&(_, h)| h == horizon)
        {
            let edge = edges.remove(i);
            edges.insert(0, edge);
        }
        edges
    }
    fn partition_new(
        &mut self,
        points: Vec<usize>,
        start: usize,
        faces: &[usize],
        horizons: &[(usize, usize)],
        search: &mut PartitionSearch,
    ) {
        for point in points {
            let (mut facet, mut distance) = (start, self.distance(start, point));
            if *search == PartitionSearch::Cyclic {
                let i = faces.iter().position(|&id| id == start).unwrap();
                for &candidate in faces[i..].iter().chain(&faces[..i]) {
                    let d = self.distance(candidate, point);
                    if d > distance {
                        facet = candidate;
                        distance = d;
                    }
                    if distance >= 4e-14 {
                        break;
                    }
                }
                if distance < 4e-14 {
                    for (_, neighbor) in self.ordered_edges(facet, horizons) {
                        if faces.contains(&neighbor) {
                            continue;
                        }
                        let d = self.distance(neighbor, point);
                        if d > distance {
                            facet = neighbor;
                            distance = d;
                        }
                    }
                }
            } else {
                let visited;
                (facet, distance, visited) = self.directed_partition(point, start, faces, horizons);
                if distance < 1e-14 {
                    if distance < -1e-18 && *search == PartitionSearch::Directed {
                        let quadrant = |id: usize| self.facets[id].normal.map(|n| n > 0.);
                        let first = quadrant(faces[0]);
                        *search = if faces.iter().any(|&f| quadrant(f) != first) {
                            PartitionSearch::Cyclic
                        } else {
                            PartitionSearch::DirectedChecked
                        };
                        for &candidate in faces.iter().filter(|f| !visited.contains(f)) {
                            let d = self.distance(candidate, point);
                            if d > distance {
                                facet = candidate;
                                distance = d;
                            }
                        }
                    }
                    if let Some((_, horizon)) = self.ordered_edges(facet, horizons).first() {
                        let d = self.distance(*horizon, point);
                        if d > distance {
                            facet = *horizon;
                            distance = d;
                        }
                    }
                }
            }
            if distance >= 1e-14 {
                if !faces.contains(&facet) && self.facets[facet].outside.is_empty() {
                    self.order.retain(|&f| f != facet);
                    self.order.push(facet);
                }
                self.add_outside(facet, point, distance);
            }
        }
    }
    fn extend(&mut self, f: usize, p: usize, rank: &mut [usize], next_rank: usize) {
        rank[p] = next_rank;
        // Visit visible facets through their ordered neighbor sets, starting
        // with the facet owning this outside point.
        let mut visible = vec![f];
        let mut at = 0;
        while at < visible.len() {
            for (_, g) in self.edges(visible[at]) {
                if !visible.contains(&g) && self.distance(g, p) > 2e-18 {
                    visible.push(g);
                }
            }
            at += 1;
        }
        let mut orphan = Vec::new();
        for &v in &visible {
            orphan.push(
                self.facets[v]
                    .outside
                    .iter()
                    .copied()
                    .filter(|&x| x != p)
                    .collect::<Vec<_>>(),
            );
        }
        let mut new = Vec::new();
        let mut merges = Vec::new();
        let mut starts = Vec::new();
        let mut horizons = Vec::new();
        let mut last_simplex_facet = None;
        let mut last_ridge_facet = None;
        for &v in &visible {
            // Existing ridges precede implicit simplex edges. This order also
            // determines which ridge becomes first on a merged polygon.
            let mut edges: Vec<_> = self.facets[v]
                .ridges
                .iter()
                .map(|&r| (self.ridges[r].vertices, self.other(r, v), Some(r)))
                .collect();
            if self.facets[v].simplicial {
                for (e, g) in self.edges(v) {
                    if !edges.iter().any(|x| x.1 == g) {
                        edges.push((e, g, None));
                    }
                }
            }
            // qh_makenewfacets (0x10041d10) uses the last facet from
            // qh_makenew_nonsimplicial in preference to the simplicial result.
            // A skipped builder leaves its previous result in the local.
            if !self.facets[v].ridges.is_empty() {
                last_ridge_facet = None;
            }
            if self.facets[v].simplicial {
                last_simplex_facet = None;
            }
            for (edge, g, ridge) in edges {
                if visible.contains(&g) {
                    continue;
                }
                let mut vertices = vec![p, edge[0], edge[1]];
                vertices.sort_by_key(|&x| std::cmp::Reverse(rank[x]));
                let n = self.facet(vertices);
                new.push(n);
                horizons.push((n, g));
                if let Some(r) = ridge {
                    last_ridge_facet = Some(n);
                    erase(&mut self.facets[v].ridges, r);
                    if self.facets[g].simplicial {
                        erase(&mut self.facets[g].ridges, r);
                    } else {
                        self.facets[n].ridges.push(r);
                        let ends = &mut self.ridges[r].facets;
                        if ends[0] == v {
                            ends[0] = n;
                        } else {
                            ends[1] = n;
                        }
                    }
                } else {
                    last_simplex_facet = Some(n);
                }
                if self.distance(g, p) > -2e-18 {
                    merges.push((n, g));
                }
            }
            last_simplex_facet = last_ridge_facet.or(last_simplex_facet);
            starts.push(last_simplex_facet);
        }
        self.order.retain(|v| !visible.contains(v));
        let replaced = self.premerge(&horizons, merges, rank);
        // qh_willdelete (0x10060710) prepends each merge source to
        // visible_list, so qh_partitionvisible sees it before cone sources.
        for &(source, target) in &replaced {
            orphan.insert(0, std::mem::take(&mut self.facets[source].outside));
            starts.insert(0, Some(target));
        }
        let destinations: Vec<_> = self
            .order
            .iter()
            .copied()
            .filter(|i| new.contains(i) || replaced.iter().any(|&(_, new)| new == *i))
            .collect();
        let mut search = if destinations.iter().any(|&id| !self.facets[id].simplicial) {
            PartitionSearch::Cyclic
        } else {
            PartitionSearch::Directed
        };
        for (points, start) in orphan.into_iter().zip(starts) {
            let start = start
                .map(|mut id| {
                    while let Some(target) = replaced
                        .iter()
                        .find_map(|&(from, to)| (from == id).then_some(to))
                    {
                        id = target;
                    }
                    id
                })
                .filter(|f| destinations.contains(f))
                .or_else(|| destinations.first().copied());
            if let Some(start) = start {
                self.partition_new(points, start, &destinations, &horizons, &mut search);
            }
        }
    }
    fn triangles(&self) -> Vec<[usize; 3]> {
        let mut groups = Vec::new();
        for &f in self.order.iter().rev() {
            let facet = &self.facets[f];
            if facet.simplicial {
                let v = &facet.vertices;
                let [a, b, c] = if facet.top {
                    [v[0], v[1], v[2]]
                } else {
                    [v[1], v[0], v[2]]
                };
                // The projected facet builder starts with the first line.
                // Mirroring its 2D axes changes the starting vertex.
                let (_, mirrored) = projection_axes(facet.normal);
                groups.push(if mirrored { [b, a, c] } else { [a, c, b] });
                continue;
            }
            let r = facet.ridges[0];
            let ridge = &self.ridges[r];
            let [mut a, mut b] = ridge.vertices;
            if ridge.facets[0] != f {
                std::mem::swap(&mut a, &mut b);
            }
            // facet3vertex starts at the endpoint after the next ridge;
            // template lines reverse the resulting clockwise boundary.
            let mut clockwise = vec![a, b];
            while clockwise.len() < facet.vertices.len() {
                let last = *clockwise.last().unwrap();
                let next = facet
                    .ridges
                    .iter()
                    .filter(|&&r| r != facet.ridges[0])
                    .find_map(|&r| {
                        let ridge = &self.ridges[r];
                        let [a, b] = ridge.vertices;
                        let (a, b) = if ridge.facets[0] == f { (a, b) } else { (b, a) };
                        (a == last).then_some(b)
                    })
                    .expect("closed convex facet ridges");
                clockwise.push(next);
            }
            clockwise.rotate_left(2);
            let boundary = (0..clockwise.len())
                .map(|i| (clockwise[(i + 1) % clockwise.len()], clockwise[i]))
                .collect();
            groups.extend(triangulate_facet(self.points, facet.normal, boundary));
        }
        groups
    }
}

pub(super) fn build(points: &[V]) -> Result<Vec<[usize; 3]>> {
    let mut min = 0;
    let mut max = 0;
    for i in 1..points.len() {
        if points[i][0] < points[min][0] {
            min = i;
        }
        if points[i][0] > points[max][0] {
            max = i;
        }
    }
    if min == max {
        return Err(Error("convex hull is coplanar".into()));
    }
    let mut simplex = vec![min, max];
    for dim in 2..4 {
        let mut best = None;
        let mut determinant = -1.;
        for (p, &x) in points.iter().enumerate() {
            if simplex.contains(&p) {
                continue;
            }
            let row = |i: usize| sub(points[simplex[i]], x).map(load);
            let [a, b] = [row(0), row(1)];
            let wide = if dim == 2 {
                (a[0] * b[1]) - (a[1] * b[0])
            } else {
                // qh_determinant expands the 3x3 determinant along the
                // first column, with these x87 evaluation boundaries.
                let c = row(2);
                let yz = |x: [Extended; 3], y: [Extended; 3]| {
                    (x[1] * y[2]) - (x[2] * y[1])
                };
                let x = a[0] * yz(b, c);
                let y = b[0] * yz(a, c);
                let z = c[0] * yz(a, b);
                (x - y) + z
            }
            .abs();
            // qh_maxsimplex compares the returned x87 magnitude against
            // the preceding maximum, which was stored as a double.
            if wide > load(determinant) {
                determinant = store_double(wide);
                best = Some(p);
            }
        }
        if determinant <= 1e-18 {
            return Err(Error("convex hull is coplanar".into()));
        }
        simplex.push(best.unwrap());
    }
    let interior = scale(
        simplex.iter().fold([0.; 3], |a, &i| add(a, points[i])),
        0.25,
    );
    let mut rank = vec![0; points.len()];
    for (i, &p) in simplex.iter().enumerate() {
        rank[p] = i + 1;
    }
    simplex.reverse();
    let mut hull = Hull {
        points,
        interior,
        facets: vec![],
        order: vec![],
        ridges: vec![],
    };
    for skip in 0..4 {
        hull.facet(
            simplex
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != skip)
                .map(|(_, v)| *v)
                .collect(),
        );
    }
    hull.partition(
        (0..points.len()).filter(|p| !simplex.contains(p)),
        &hull.order.clone(),
    );
    // The builder promotes the furthest initial facet once, then extends
    // the remaining facets in list order.
    if let Some(f) = hull
        .order
        .iter()
        .rev()
        .copied()
        .filter(|&f| !hull.facets[f].outside.is_empty())
        .max_by(|&a, &b| {
            let best = |f: usize| {
                hull.facets[f]
                    .outside
                    .iter()
                    .map(|&p| hull.distance(f, p))
                    .fold(f64::NEG_INFINITY, f64::max)
            };
            best(a).total_cmp(&best(b))
        })
    {
        hull.order.retain(|&i| i != f);
        hull.order.insert(0, f);
    }
    let mut next_rank = 5;
    while let Some(f) = hull
        .order
        .iter()
        .copied()
        .find(|&f| !hull.facets[f].outside.is_empty())
    {
        let best = *hull.facets[f].outside.last().unwrap();
        hull.extend(f, best, &mut rank, next_rank);
        next_rank += 1;
    }

    Ok(hull.triangles())
}

fn projection_axes(normal: V) -> ([usize; 2], bool) {
    let mut axis = 0;
    for i in 1..3 {
        if normal[i].abs() > normal[axis].abs() {
            axis = i;
        }
    }
    let axes = match axis {
        0 => [1, 2],
        1 => [0, 2],
        _ => [0, 1],
    };
    let mirrored = (normal[axis] < 0.) ^ (axis == 1);
    (axes, mirrored)
}

fn triangulate_facet(points: &[V], normal: V, boundary: Vec<(usize, usize)>) -> Vec<[usize; 3]> {
    let mut output = Vec::new();
    let (axes, mirrored) = projection_axes(normal);
    let mut lines: Vec<_> = boundary
        .into_iter()
        .map(|(a, b)| if mirrored { (b, a) } else { (a, b) })
        .collect();
    while !lines.is_empty() {
        let (a, b) = lines[0];
        let side = |c: usize| {
            let x = axes[0];
            let y = axes[1];
            (points[b][x] - points[a][x]) * (points[c][y] - points[a][y])
                - (points[b][y] - points[a][y]) * (points[c][x] - points[a][x])
        };
        let cost = |c: usize| {
            let squared_distance = |p: usize| {
                let [x, y] = axes.map(|i| load(points[c][i]) - load(points[p][i]));
                (x * x) + (y * y)
            };
            // The facet triangulator ranks candidates by the combined
            // squared side lengths before converting vertices to float.
            store_double(squared_distance(a) + squared_distance(b))
        };
        let mut candidates = lines
            .iter()
            .enumerate()
            .filter(|&(_, &(c, _))| c != a && c != b && side(c) > 0.)
            .map(|(index, &(c, _))| (cost(c), index, c))
            .collect::<Vec<_>>();
        candidates.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
        let mut accepted = None;
        for (_, _, c) in candidates {
            let inside = |p: usize| {
                let edge = |a: usize, b: usize| {
                    let x = axes[0];
                    let y = axes[1];
                    (points[b][x] - points[a][x]) * (points[p][y] - points[a][y])
                        - (points[b][y] - points[a][y]) * (points[p][x] - points[a][x])
                };
                edge(a, b) > 0. && edge(b, c) > 0. && edge(c, a) > 0.
            };
            if !lines
                .iter()
                .any(|&(p, _)| p != a && p != b && p != c && inside(p))
            {
                accepted = Some(c);
                break;
            }
        }
        let c = accepted.expect("nondegenerate convex facet has a triangle");
        let mut triangle = [b, c, a];
        if dot(
            cross(sub(points[c], points[b]), sub(points[a], points[b])),
            normal,
        ) < 0.
        {
            triangle.swap(1, 2);
        }
        output.push(triangle);
        lines.remove(0);
        let mut ca = false;
        let mut bc = false;
        lines.retain(|&(x, y)| {
            if (x == c && y == a) || (x == a && y == c) {
                ca = true;
                return false;
            }
            if (x == c && y == b) || (x == b && y == c) {
                bc = true;
                return false;
            }
            true
        });
        if !ca {
            lines.insert(0, (a, c));
        }
        if !bc {
            lines.insert(0, (c, b));
        }
    }
    output
}
