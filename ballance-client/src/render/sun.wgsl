// A cheap upper bound on the height of any blocker along each of the
// three initial sun rays. An uncertain result always takes the ray path.
const SUN_SIDE: u32 = 256u;
const SUN_SCALE: f32 = 4.;
// Keep heights positive for unsigned atomicMax. All receivers are within
// SHADOW_RANGE of the eye. A zero value therefore denotes an empty column.
const HEIGHT_OFFSET: f32 = 512.;

struct SunDisc {
    u: vec3<f32>,
    v: vec3<f32>,
    rays: mat3x3<f32>,
}

fn sun_disc(d: vec3<f32>) -> SunDisc {
    let axis = select(vec3<f32>(0., 1., 0.), vec3<f32>(1., 0., 0.), abs(d.y) > 0.95);
    let u = normalize(cross(d, axis)) * 0.014;
    let v = cross(d, u);
    let a = 1.2 * u;
    let b = 1.03923 * v - 0.6 * u;
    return SunDisc(u, v, mat3x3<f32>(normalize(d + a), normalize(d + b), normalize(d - a - b)));
}

fn sun_center() -> vec3<f32> {
    return view.world_position.xyz + view_forward() * 43.;
}

// Every point on a ray projects to the same XZ coordinate.
fn sun_project(p: vec3<f32>, slope: vec2<f32>) -> vec2<f32> {
    return (p.xz - slope * p.y) * SUN_SCALE + 0.5 * f32(SUN_SIDE);
}

#ifdef PROBE_PASS
struct CasterBatch {
    span: vec4<u32>,
    world: mat3x4<f32>,
}
struct SunBounds {
    ready: atomic<u32>,
    count: atomic<u32>,
    heights: array<atomic<u32>, 3u * SUN_SIDE * SUN_SIDE>,
    indices: array<u32>,
}
@group(0) @binding(7) var<storage, read> caster_points: array<array<f32, 3>>;
@group(0) @binding(8) var<storage, read> caster_batches: array<CasterBatch>;
@group(0) @binding(9) var<storage, read_write> bounds: SunBounds;

fn caster_vertex(i: u32, world: mat3x4<f32>) -> vec3<f32> {
    let p = caster_points[i];
    return vec4<f32>(p[0], p[1], p[2], 1.) * world - sun_center();
}

// Test one triangle per lane before assigning a whole workgroup to it.
// Keep off-camera geometry if it projects into any of the three layers.
@compute @workgroup_size(64)
fn find_casters(@builtin(global_invocation_id) id: vec3<u32>) {
    let lamp = lighting.lamps[0];
    let d = -lamp.direction.xyz;
    if lighting.counts.x == 0u || lamp.direction.w < 2.5 || d.y < 0.4 { return; }
    let batch = caster_batches[id.x / 64u];
    if id.x % 64u >= batch.span.y { return; }
    if id.x == 0u { atomicMax(&bounds.ready, 1u); }
    let first = 3u * (batch.span.x + id.x % 64u);
    let a = caster_vertex(first, batch.world);
    let b = caster_vertex(first + 1u, batch.world);
    let c = caster_vertex(first + 2u, batch.world);
    // Guard the projection's subcell rounding margin on extreme custom maps.
    if any(max(abs(a), max(abs(b), abs(c))) > vec3<f32>(8192.)) {
        atomicMax(&bounds.ready, 2u);
        return;
    }
    let disc = sun_disc(d);
    for (var k = 0u; k < 3u; k++) {
        let slope = disc.rays[k].xz / disc.rays[k].y;
        let p = sun_project(a, slope);
        let q = sun_project(b, slope);
        let r = sun_project(c, slope);
        if any(max(p, max(q, r)) < vec2<f32>(-1.05)) ||
           any(min(p, min(q, r)) > vec2<f32>(f32(SUN_SIDE) + 1.05)) { continue; }
        let slot = atomicAdd(&bounds.count, 1u);
        bounds.indices[slot] = id.x;
        return;
    }
}

// The four corners of every touched cell must include that triangle,
// even at a silhouette. Order does not affect the per-corner maximum.
fn project_caster(index: u32, disc: SunDisc, lane: u32) {
    let batch = caster_batches[index / 64u];
    let first = 3u * (batch.span.x + index % 64u);
    let a = caster_vertex(first, batch.world);
    let b = caster_vertex(first + 1u, batch.world);
    let c = caster_vertex(first + 2u, batch.world);
    for (var k = 0u; k < 3u; k++) {
        let slope = disc.rays[k].xz / disc.rays[k].y;
        let p = sun_project(a, slope);
        let q = sun_project(b, slope);
        let r = sun_project(c, slope);
        let lo = vec2<u32>(clamp(min(p, min(q, r)) - 1.05, vec2<f32>(0.), vec2<f32>(f32(SUN_SIDE))));
        let hi = vec2<u32>(clamp(max(p, max(q, r)) + 2.05, vec2<f32>(0.), vec2<f32>(f32(SUN_SIDE))));
        if any(lo >= hi) { continue; }

        // Fit a plane, then raise its intercept to cover all three vertices.
        // Even a poor fit is conservative. Edge-on triangles use a flat bound.
        let pq = q - p;
        let pr = r - p;
        let det = pq.x * pr.y - pq.y * pr.x;
        var grad = vec2<f32>(0.);
        if abs(det) > 0.002 {
            let g = ((b.y - a.y) * pr.yx - (c.y - a.y) * pq.yx) * vec2<f32>(1., -1.) / det;
            if all(abs(g) < vec2<f32>(2.)) { grad = g; }
        }
        let base = max(a.y, max(b.y - dot(grad, pq), c.y - dot(grad, pr)));
        let bias = 0.012 + 0.05 * (abs(grad.x) + abs(grad.y));
        // Expand each projected edge by a cell plus rounding slack.
        let dx = vec3<f32>(pq.x, r.x - q.x, -pr.x) * sign(det);
        let dy = vec3<f32>(pq.y, r.y - q.y, -pr.y) * sign(det);
        let margin = 1.05 * (abs(dx) + abs(dy)) + 0.001;
        let size = hi - lo;
        for (var i = lane; i < size.x * size.y; i += 64u) {
            let xy = lo + vec2<u32>(i % size.x, i / size.x);
            let vertex = vec2<f32>(xy);
            let tx = vertex.x - vec3<f32>(p.x, q.x, r.x);
            let ty = vertex.y - vec3<f32>(p.y, q.y, r.y);
            if any(dx * ty - dy * tx < -margin) { continue; }
            let top = base + dot(grad, vertex - p) + bias;
            let index = (k * SUN_SIDE + xy.y) * SUN_SIDE + xy.x;
            atomicMax(&bounds.heights[index], bitcast<u32>(max(0., HEIGHT_OFFSET + top)));
        }
    }
}

@compute @workgroup_size(64)
fn sun_bounds(@builtin(workgroup_id) group: vec3<u32>, @builtin(num_workgroups) dims: vec3<u32>,
              @builtin(local_invocation_index) lane: u32) {
    if atomicLoad(&bounds.ready) != 1u { return; }
    let count = atomicLoad(&bounds.count);
    if group.x >= count { return; }
    let disc = sun_disc(-lighting.lamps[0].direction.xyz);
    for (var i = group.x; i < count; i += dims.x) {
        project_caster(bounds.indices[i], disc, lane);
    }
}
#else
struct SunBounds {
    ready: u32,
    count: u32,
    heights: array<f32>,
}
@group(1) @binding(9) var<storage, read> bounds: SunBounds;

fn clear_sun_ray(p: vec3<f32>, dir: vec3<f32>, layer: u32) -> bool {
    let q = sun_project(p, dir.xz / dir.y);
    if any(q < vec2<f32>(0.)) || any(q >= vec2<f32>(f32(SUN_SIDE - 1u))) { return false; }
    let cell = vec2<u32>(q);
    let i = (layer * SUN_SIDE + cell.y) * SUN_SIDE + cell.x;
    // Bilinear interpolation reproduces planes exactly. Interpolating the
    // corner maxima can only raise the bound above each individual plane.
    let f = fract(q);
    let a = mix(bounds.heights[i], bounds.heights[i + 1u], f.x);
    let b = mix(bounds.heights[i + SUN_SIDE], bounds.heights[i + SUN_SIDE + 1u], f.x);
    return p.y + HEIGHT_OFFSET > mix(a, b, f.y);
}

fn sun_visibility(origin: vec3<f32>, sun: LightSample) -> f32 {
    let d = sun.direction;
    let disc = sun_disc(d);
    let p = origin - sun_center();
    if bounds.ready == 1u && clear_sun_ray(p, disc.rays[0], 0u)
          && clear_sun_ray(p, disc.rays[1], 1u) && clear_sun_ray(p, disc.rays[2], 2u) {
        return 1.;
    }

    // Only mixed results near a silhouette need full disc integration.
    let test = trace_shadow(origin, disc.rays[0], sun.distance)
             + trace_shadow(origin, disc.rays[1], sun.distance)
             + trace_shadow(origin, disc.rays[2], sun.distance);
    if test == 0. || test == 3. { return test / 3.; }
    // Golden-angle spiral, one sample per equal-area ring.
    var visibility = 0.;
    for (var i = 0u; i < 12u; i++) {
        let phi = 2.39996323 * f32(i);
        let r = sqrt((f32(i) + 0.5) / 12.);
        let dir = normalize(d + r * (disc.u * cos(phi) + disc.v * sin(phi)));
        visibility += trace_shadow(origin, dir, sun.distance);
    }
    return visibility / 12.;
}
#endif
