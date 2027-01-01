fn decode_srgb(value: vec3<f32>) -> vec3<f32> {
    return select(pow((value + 0.055) / 1.055, vec3<f32>(2.4)), value / 12.92, value <= vec3<f32>(0.04045));
}

fn encode_srgb(value: vec3<f32>) -> vec3<f32> {
    let magnitude = abs(value);
    let encoded = select(1.055 * pow(magnitude, vec3<f32>(1.0 / 2.4)) - 0.055, magnitude * 12.92, magnitude <= vec3<f32>(0.0031308));
    return sign(value) * encoded;
}

fn display_p3_to_srgb(color: vec3<f32>) -> vec3<f32> {
    let linear = decode_srgb(color);
    let converted = vec3<f32>(
        1.2249402 * linear.r - 0.2249402 * linear.g,
        -0.0420570 * linear.r + 1.0420570 * linear.g,
        -0.0196376 * linear.r - 0.0786360 * linear.g + 1.0982736 * linear.b,
    );
    return encode_srgb(converted);
}
