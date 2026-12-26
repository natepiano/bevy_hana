import bevy_pbr::render::mesh_view_bindings::view;

// A rasterizer moves each projected corner to the nearest 1/256 pixel. The
// interpolated depth of a turned surface then differs from its true depth by up
// to half that distance times the depth change per pixel. Two surfaces in one
// plane get different errors, so an exact depth test cuts one into strips.
const CORNER_ROUNDING_PX: f32 = 0.001953125;
// Relative rounding of the plane and projection math: 2^-20, 8 to 16 f32 ulps.
const PLANE_ROUNDING: f32 = 0.00000095367431640625;
// Limit for a plane that the view sees almost edge-on: 2^-14 of the depth.
const COPLANAR_SLACK_MAX: f32 = 0.00006103515625;

// Depth that keeps content of `plane` in front of an opaque surface in the same
// plane. `rasterized_quads` counts the compared depths that a rasterizer
// interpolates. The result is a clip-space Z offset; pass `w` 1.0 for NDC depth.
fn coplanar_depth_slack(plane: vec4f, z: f32, w: f32, rasterized_quads: f32) -> f32 {
    let clip_plane = transpose(view.world_from_clip) * plane;
    if clip_plane.z == 0.0 {
        return z * PLANE_ROUNDING;
    }
    let depth_per_pixel = 2.0 * (abs(clip_plane.x) / view.viewport.z
        + abs(clip_plane.y) / view.viewport.w) / abs(clip_plane.z);
    let slack = z * PLANE_ROUNDING + rasterized_quads * CORNER_ROUNDING_PX * depth_per_pixel * w;
    return min(slack, z * COPLANAR_SLACK_MAX);
}
