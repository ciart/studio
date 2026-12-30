struct ShaderParams {
    pan: vec2<f32>,
    document_size: vec2<f32>,
    valid_min: vec2<f32>,
    valid_max: vec2<f32>,
    texture_size: vec2<f32>,
    scale: f32,
    texel_scale: f32,
    checker: f32,
    pad: f32,
    split: vec2<f32>,
}

fn document_pixel(local: vec2<f32>) -> vec2<f32> {
    return floor((local - params.pan) / params.scale);
}

fn fetch(texel: vec2<i32>) -> vec4<f32> {
    let position = vec2<f32>(texel);
    if (any(position < params.valid_min) || any(position >= params.valid_max)) {
        return vec4<f32>(0.0);
    }
    let size = vec2<i32>(params.texture_size);
    let wrapped = ((texel % size) + size) % size;
    return load(wrapped);
}

fn shade(input: ShadeInput) -> vec4<f32> {
    let document = document_pixel(input.local);
    if (any(document < vec2<f32>(0.0)) || any(document >= params.document_size)) {
        return vec4<f32>(0.0);
    }
    let position = (input.local - params.pan) / params.texel_scale;
    var texel = vec4<f32>(0.0);
    if (params.texel_scale >= 1.0) {
        texel = fetch(vec2<i32>(floor(position)));
    } else {
        let centred = position - vec2<f32>(0.5);
        let base = floor(centred);
        let weight = centred - base;
        let origin = vec2<i32>(base);
        let top = mix(fetch(origin), fetch(origin + vec2<i32>(1, 0)), weight.x);
        let bottom = mix(fetch(origin + vec2<i32>(0, 1)), fetch(origin + vec2<i32>(1, 1)), weight.x);
        texel = mix(top, bottom, weight.y);
    }
    let cell = vec2<i32>(floor(input.pixel / params.checker));
    let checker = select(0.8, 1.0, ((cell.x + cell.y) & 1) == 0);
    var color = texel.rgb + vec3<f32>(checker) * (1.0 - texel.a);
    if (params.scale >= 5.0) {
        let left = document_pixel(input.local - vec2<f32>(1.0, 0.0));
        let up = document_pixel(input.local - vec2<f32>(0.0, 1.0));
        if (left.x != document.x || up.y != document.y) {
            color = color * (217.0 / 255.0);
        }
    }
    return vec4<f32>(color, 1.0);
}
