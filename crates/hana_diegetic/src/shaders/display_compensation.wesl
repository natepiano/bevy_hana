
// Shared world-display inverse. All unlit material paths bind the same LUT.
@group(constants::MATERIAL_BIND_GROUP) @binding(109) var display_table: texture_3d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(110) var display_sampler: sampler;

fn compensated_unlit_rgb(color: vec3<f32>) -> vec3<f32> {
    let size = vec3<f32>(textureDimensions(display_table));
    let linear = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0));
    let encoded = select(1.055 * pow(linear, vec3<f32>(1.0 / 2.4)) - 0.055,
        12.92 * linear, linear <= vec3<f32>(0.0031308));
    let uv = (encoded * (size - 1.0) + 0.5) / size;
    return textureSampleLevel(display_table, display_sampler, uv, 0.0).rgb;
}
