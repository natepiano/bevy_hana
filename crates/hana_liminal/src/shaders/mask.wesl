import bevy_pbr::render::{
    mesh_bindings::mesh,
    mesh_functions,
    skinning,
    morph,
    morph::{morph_position, morph_normal, morph_tangent},
    forward_io::{Vertex},
    mesh_view_bindings::view,
    view_transformations::{position_world_to_clip, position_world_to_view},
};

struct Instance {
    intensity: f32,
    width: f32,
    priority: f32,
    overlap: f32,
    color: vec4<f32>,
    owner_data: vec4<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) world_position: vec4<f32>,
    @location(1) @interpolate(flat) instance_index: u32,
};

struct FragmentOutput {
    @location(0) flood_data: vec4<f32>,
    @location(1) appearance_data: vec4<f32>,
    @location(2) owner_data: vec4<f32>,
}

@if(OUTLINE_INSTANCE_BATCH_SIZE) {
@group(3) @binding(0) var<uniform> outline_instances: array<Instance, u32(constants::OUTLINE_INSTANCE_BATCH_SIZE)>;
}
@if(!OUTLINE_INSTANCE_BATCH_SIZE) {
@group(3) @binding(0) var<storage> outline_instances: array<Instance>;
}


@if(MORPH_TARGETS) {
fn morph_vertex(vertex_in: Vertex, instance_index: u32) -> Vertex {
    var vertex = vertex_in;
    let first_vertex = mesh[instance_index].first_vertex_index;
    let vertex_index = vertex.index - first_vertex;
    let morph_descriptor_index = mesh[instance_index].morph_descriptor_index;

    let weight_count = morph::layer_count(morph_descriptor_index);
    for (var i: u32 = 0u; i < weight_count; i ++) {
        let weight = morph::weight_at(i, morph_descriptor_index);
        if weight == 0.0 {
            continue;
        }
        vertex.position += weight * morph_position(vertex_index, i, morph_descriptor_index);
@if(VERTEX_NORMALS) {
        vertex.normal += weight * morph_normal(vertex_index, i, morph_descriptor_index);
}
@if(VERTEX_TANGENTS) {
        vertex.tangent += vec4(weight * morph_tangent(vertex_index, i, morph_descriptor_index), 0.0);
}
    }
    return vertex;
}
}


@vertex
fn vertex(vertex_no_morph: Vertex) -> VertexOutput {
    var out: VertexOutput;

@if(MORPH_TARGETS) {
        var vertex = morph_vertex(vertex_no_morph, vertex_no_morph.instance_index);
}
@if(!MORPH_TARGETS) {
        var vertex = vertex_no_morph;
}

@if(SKINNED) {
        var world_from_local = skinning::skin_model(vertex.joint_indices, vertex.joint_weights,
            vertex.instance_index
        );
}
@if(!SKINNED) {
        let world_from_local = mesh_functions::get_world_from_local(vertex_no_morph.instance_index);
}

@if(VERTEX_POSITIONS) {
        out.world_position = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(vertex.position, 1.0));
        out.position = position_world_to_clip(out.world_position.xyz);
}

    out.instance_index = vertex_no_morph.instance_index;

    return out;
}

// Limit the scale to cos(80°) so a nearly edge-on face cannot hide a real foreground gap.
const MIN_NORMAL_SCALE: f32 = 0.173648;

@fragment
fn fragment(vertex: VertexOutput) -> FragmentOutput {
    let depth = vertex.position.z;
    let outline = outline_instances[vertex.instance_index];

    var output: FragmentOutput;
    // RT0 stores the seed pixel center in the full target, outline width and depth.
    output.flood_data = vec4<f32>(vertex.position.xy, outline.width, depth);
    // RT1: color.rgb, priority
    output.appearance_data = vec4<f32>(outline.color.rgb * outline.intensity, outline.priority);
    // RT2 stores the owner ID in x. The sign of y selects merged (negative)
    // or separate (positive) outlines. Its magnitude converts a view Z gap
    // to a gap along the face normal. Compose uses z for view distance and
    // w for orthographic depth per metre (zero in perspective).
    let surface = position_world_to_view(vertex.world_position.xyz);
    let view_distance = -surface.z;
    let orthographic = view.clip_from_view[3].w == 1.0;
    let orthographic_depth_per_meter = select(0.0, view.clip_from_view[2].z, orthographic);

    // Helper invocations extrapolate this triangle at silhouette pixels.
    // Both derivatives therefore stay in its plane even at the last pixel.
    let normal = cross(dpdx(surface), dpdy(surface));
    // A unit change in view Z follows a longer ray away from the optical axis.
    let ray = select(surface / max(view_distance, 0.000001), vec3<f32>(0.0, 0.0, -1.0), orthographic);
    let area = length(normal);
    var normal_scale = 1.0;
    if area > 0.0 {
        normal_scale = max(abs(dot(normal, ray)) / area, MIN_NORMAL_SCALE);
    }
    let signed_scale = select(-normal_scale, normal_scale, outline.overlap != 0.0);
    output.owner_data = vec4<f32>(
        outline.owner_data.x, signed_scale, view_distance, orthographic_depth_per_meter,
    );

    return output;
}
