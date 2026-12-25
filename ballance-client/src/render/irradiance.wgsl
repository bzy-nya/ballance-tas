@group(0) @binding(5) var probe_output: texture_storage_3d<rgba16float, write>;
@group(0) @binding(6) var<storage, read_write> tiles: array<atomic<u32>>;

const EMPTY: u32 = 0u;
const VISIBLE: u32 = 1u;
const RESIDENT: u32 = 2u;

fn tile_index(tile: vec3<u32>, side: u32) -> u32 {
    return (tile.z * side + tile.y) * side + tile.x;
}

// A low resolution primary ray pass locates receivers. Only the set of
// tiles is sampled at this resolution, never the light itself.
@compute @workgroup_size(8, 8)
fn mark_receivers(
    @builtin(global_invocation_id) id: vec3<u32>,
    @builtin(num_workgroups) dims: vec3<u32>,
) {
    // Intersect the two planes clip.xy = ndc * clip.w of the perspective view.
    let m = view.clip_from_world;
    let ndc = 2. * (vec2<f32>(id.xy) + 0.5) / vec2<f32>(dims.xy * 8u) - 1.;
    let x = vec3<f32>(m[0].x, m[1].x, m[2].x) - ndc.x * view_forward();
    let y = vec3<f32>(m[0].y, m[1].y, m[2].y) - ndc.y * view_forward();
    let dir = normalize(cross(y, x));
    let eye = view.world_position.xyz;
    var rq: ray_query;
    let ray = RayDesc(RAY_FLAG_FORCE_OPAQUE, SURFACE_MASK, RT_T_MIN, SHADOW_RANGE + 2. * PROBE_SPACING, eye, dir);
    rayQueryInitialize(&rq, scene_tlas, ray);
    rayQueryProceed(&rq);
    let hit = rayQueryGetCommittedIntersection(&rq);
    if hit.kind != RAY_QUERY_INTERSECTION_TRIANGLE { return; }

    // Mark one neighboring tile on each side for the trilinear footprint,
    // the receiver normal bias and surfaces between adjacent camera rays.
    let side = textureDimensions(probe_output).x / 2u;
    let cell = probe_cell(eye + dir * hit.t, f32(2u * side));
    let tile = floor((cell + 0.5) * 0.5);
    let lo = vec3<u32>(max(tile - 1., vec3<f32>(0.)));
    let hi = vec3<u32>(clamp(tile + 2., vec3<f32>(0.), vec3<f32>(f32(side))));
    for (var k = lo.z; k < hi.z; k++) {
        for (var j = lo.y; j < hi.y; j++) {
            for (var i = lo.x; i < hi.x; i++) {
                atomicStore(&tiles[tile_index(vec3<u32>(i, j, k), side)], VISIBLE);
            }
        }
    }
}

var<workgroup> state: u32;
var<workgroup> directions: array<vec3<f32>, 32>;
var<workgroup> radiance: array<vec4<f32>, 32>;

fn tile_offset(i: u32) -> vec3<u32> {
    return vec3<u32>(i & 1u, (i >> 1u) & 1u, i >> 2u);
}

// One group per 2x2x2 tile. Retire a tile as soon as it leaves the
// visible set, so a camera cut or replay seek cannot expose old lighting.
@compute @workgroup_size(32)
fn integrate(
    @builtin(workgroup_id) tile: vec3<u32>,
    @builtin(num_workgroups) dims: vec3<u32>,
    @builtin(local_invocation_index) lane: u32,
) {
    if lane == 0u {
        let index = tile_index(tile, dims.x);
        state = atomicLoad(&tiles[index]);
        if state != EMPTY {
            atomicStore(&tiles[index], select(EMPTY, RESIDENT, state == VISIBLE));
        }
    }
    let usage = workgroupUniformLoad(&state);
    if usage == EMPTY { return; }
    let side = dims.x * 2u;
    if usage == RESIDENT {
        for (var i = lane; i < 6u * 8u; i += 32u) {
            let at = 2u * tile + tile_offset(i % 8u);
            let dest = vec3<u32>(at.xy, at.z + (i / 8u) * side);
            textureStore(probe_output, dest, vec4<f32>(0.));
        }
        return;
    }

    // Fixed equal-area Fibonacci directions, identical for every tile.
    let start = grid_origin(f32(side));
    let y = (f32(lane) + 0.5) * (2. / 32.) - 1.;
    let phi = f32(lane) * 2.39996323;
    let r = sqrt(1. - y*y);
    let dir = vec3<f32>(r * cos(phi), y, r * sin(phi));
    directions[lane] = dir;
    for (var j = 0u; j < 8u; j++) {
        let cell = 2u * tile + tile_offset(j);
        let origin = (start + vec3<f32>(cell)) * PROBE_SPACING;
        let hit = trace_surface(origin, dir, 36.);
        let occlusion = 1. - smoothstep(24., 36., hit.distance);
        radiance[lane] = vec4<f32>(hit.radiance, 1.) * occlusion;
        workgroupBarrier();

        // Six cosine-weighted hemispheres. Back faces still block the sky,
        // including thin walls whose other side is lit.
        if lane < 6u {
            var axis = vec3<f32>(0.);
            axis[lane / 2u] = select(1., -1., (lane & 1u) != 0u);
            var total = vec4<f32>(0.);
            var weight = 0.;
            for (var i = 0u; i < 32u; i++) {
                let cosine = max(dot(axis, directions[i]), 0.);
                total += radiance[i] * cosine;
                weight += cosine;
            }
            let dest = vec3<u32>(cell.xy, cell.z + side * lane);
            textureStore(probe_output, dest, total / weight);
        }
        workgroupBarrier();
    }
}
