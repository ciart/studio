struct ShaderParams {
    pan: vec2<f32>,
    document_size: vec2<f32>,
    valid_min: vec2<f32>,
    valid_max: vec2<f32>,
    texture_size: vec2<f32>,
    scale: f32,
    texel_scale: f32,
    checker: f32,
    display_p3: f32,
    split: vec2<f32>,
    centre: vec2<f32>,
    rotation: vec2<f32>,
    proof: vec2<f32>,
}

fn proof_entry(r: i32, g: i32, b: i32) -> vec3<f32> {
    let size = i32(params.proof.x);
    return proof_load(vec2<i32>(r + g * size, b)).rgb;
}

fn proofed(color: vec3<f32>) -> vec3<f32> {
    let scaled = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)) * params.proof.y;
    let base = min(floor(scaled), vec3<f32>(params.proof.y - 1.0));
    let weight = scaled - base;
    let index = vec2<i32>(base.xy);
    let b = i32(base.z);
    let near = mix(
        mix(proof_entry(index.x, index.y, b), proof_entry(index.x + 1, index.y, b), weight.x),
        mix(proof_entry(index.x, index.y + 1, b), proof_entry(index.x + 1, index.y + 1, b), weight.x),
        weight.y,
    );
    let far = mix(
        mix(proof_entry(index.x, index.y, b + 1), proof_entry(index.x + 1, index.y, b + 1), weight.x),
        mix(proof_entry(index.x, index.y + 1, b + 1), proof_entry(index.x + 1, index.y + 1, b + 1), weight.x),
        weight.y,
    );
    return mix(near, far, weight.z);
}

fn unrotate(local: vec2<f32>) -> vec2<f32> {
    let offset = local - params.centre;
    let c = params.rotation.x;
    let s = params.rotation.y;
    return vec2<f32>(c * offset.x + s * offset.y, c * offset.y - s * offset.x) + params.centre;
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
    let local = unrotate(input.local);
    let document = document_pixel(local);
    if (any(document < vec2<f32>(0.0)) || any(document >= params.document_size)) {
        return vec4<f32>(0.0);
    }
    let position = (local - params.pan) / params.texel_scale;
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
        let left = document_pixel(unrotate(input.local - vec2<f32>(1.0, 0.0)));
        let up = document_pixel(unrotate(input.local - vec2<f32>(0.0, 1.0)));
        if (any(left != document) || any(up != document)) {
            color = color * (217.0 / 255.0);
        }
    }
    if (params.proof.x > 0.5) {
        color = proofed(color);
    }
    if (params.display_p3 > 0.5) {
        color = display_p3_to_srgb(color);
    }
    return vec4<f32>(color, 1.0);
}
