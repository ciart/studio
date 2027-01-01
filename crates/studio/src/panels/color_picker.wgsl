struct ShaderParams {
    mode: f32,
    hue: f32,
    centre: f32,
    outer: f32,
    inner: f32,
    square_origin: f32,
    square_size: f32,
    pad: f32,
    color: vec4<f32>,
}

fn hsv(h: f32, s: f32, v: f32) -> vec3<f32> {
    let k = (vec3<f32>(5.0, 3.0, 1.0) + h / 60.0) % 6.0;
    return v - v * s * clamp(min(k, 4.0 - k), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn picker(local: vec2<f32>) -> vec4<f32> {
    let square = (local - vec2<f32>(params.square_origin)) / params.square_size;
    if (all(square >= vec2<f32>(0.0)) && all(square <= vec2<f32>(1.0))) {
        return vec4<f32>(hsv(params.hue, square.x, 1.0 - square.y), 1.0);
    }
    let offset = local - vec2<f32>(params.centre);
    let distance = length(offset);
    let coverage = clamp(params.outer - distance + 0.5, 0.0, 1.0) * clamp(distance - params.inner + 0.5, 0.0, 1.0);
    let hue = (degrees(atan2(offset.y, offset.x)) + 360.0) % 360.0;
    return vec4<f32>(hsv(hue, 1.0, 1.0), coverage);
}

fn shade(input: ShadeInput) -> vec4<f32> {
    var color = params.color;
    if (params.mode < 0.5) {
        color = picker(input.local);
    } else if (params.mode < 1.5) {
        let radius = min(input.size.x, input.size.y) / 2.0;
        color.a = clamp(radius - length(input.local - input.size / 2.0) + 0.5, 0.0, 1.0);
    }
    return vec4<f32>(display_p3_to_srgb(color.rgb), color.a);
}
