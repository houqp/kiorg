// Mesh uniforms: rotation columns packed with zoom/aspect in .w
struct MeshUniforms {
    rot0: vec4<f32>,
    rot1: vec4<f32>,
    rot2: vec4<f32>,
    // xy is the screen-space pan in NDC. Applied after zoom so the model
    // tracks the cursor.
    pan: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> mesh_uniforms: MeshUniforms;

struct MeshIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
};

struct MeshOut {
    @builtin(position) position: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) color: vec3<f32>,
};

fn apply_rotation(v: vec3<f32>) -> vec3<f32> {
    return mesh_uniforms.rot0.xyz * v.x
        + mesh_uniforms.rot1.xyz * v.y
        + mesh_uniforms.rot2.xyz * v.z;
}

@vertex
fn vs_mesh(in: MeshIn) -> MeshOut {
    var out: MeshOut;
    let zoom = mesh_uniforms.rot0.w;
    let aspect = max(mesh_uniforms.rot1.w, 0.0001);

    let rotated = apply_rotation(in.position);
    let n = apply_rotation(in.normal);

    // Vertices lie in a sphere of radius < 1. Zoom scales x/y only. A narrow
    // canvas (aspect < 1) would stretch x past the clip edge, so both axes
    // shrink together. Depth stays independent of zoom.
    let fit = zoom * min(aspect, 1.0);
    let pan = mesh_uniforms.pan.xy;
    out.position = vec4<f32>(
        rotated.x * fit / aspect + pan.x,
        rotated.y * fit + pan.y,
        0.5 - rotated.z * 0.25,
        1.0,
    );
    out.world_normal = n;
    out.color = in.color.rgb;
    return out;
}

// Pre-normalized normalize(vec3<f32>(0.35, 0.8, 0.55)).
const LIGHT_DIR: vec3<f32> = vec3<f32>(0.338071, 0.772734, 0.531255);

@fragment
fn fs_mesh(in: MeshOut) -> @location(0) vec4<f32> {
    let n = normalize(in.world_normal);
    let ambient = 0.22;
    // Both sides. STL winding often disagrees with the stored normal, and a
    // mirrored 3MF transform flips the geometric normal. Culling is off.
    let diff = abs(dot(n, LIGHT_DIR));
    let color = in.color * (ambient + 0.78 * diff);
    return vec4<f32>(color, 1.0);
}

// --- Blit the offscreen mesh target into the egui pass ---

struct BlitOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0)
var blit_tex: texture_2d<f32>;
@group(0) @binding(1)
var blit_sampler: sampler;

@vertex
fn vs_blit(@builtin(vertex_index) idx: u32) -> BlitOut {
    var out: BlitOut;
    // Full-screen triangle in clip space. UVs are Y-flipped because the
    // offscreen target is top-left origin while clip space is Y-up.
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var uv = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(2.0, 1.0),
        vec2<f32>(0.0, -1.0),
    );
    out.position = vec4<f32>(pos[idx], 0.0, 1.0);
    out.uv = uv[idx];
    return out;
}

@fragment
fn fs_blit(in: BlitOut) -> @location(0) vec4<f32> {
    return textureSample(blit_tex, blit_sampler, in.uv);
}
