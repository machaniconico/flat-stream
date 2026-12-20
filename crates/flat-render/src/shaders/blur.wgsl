@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = array(vec2f(-1,-1), vec2f(3,-1), vec2f(-1,3));
    return vec4f(p[i], 0, 1);
}

@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var background: texture_2d<f32>;
struct BlurUniforms {
    axis: vec4<f32>, // unit step, radius, pass (0 Gaussian, 1/2 box shadow)
    shadow: vec4<f32>,
}
@group(0) @binding(2) var<uniform> u: BlurUniforms;

@fragment
fn fs_main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let step = vec2i(u.axis.xy);
    let size = vec2i(textureDimensions(image));
    let pixel = vec2i(pos.xy);
    if u.axis.w > 0.0 {
        // Virtual transparent padding, so even large shadows fit the texture limits.
        let center = pixel - step * i32(u.shadow.w);
        let r = i32(u.axis.z);
        var sum = 0.0;
        for (var j = -r; j <= r; j++) {
            let p = center + step * j;
            if all(p >= vec2i(0)) && all(p < size) {
                var a = textureLoad(image, p, 0).a;
                if u.axis.w == 1.0 { a = floor(a * u.shadow.x * 255.0 + 0.5) / 255.0; }
                sum += a;
            }
        }
        let alpha = sum / f32(2*r + 1);
        if u.axis.w == 1.0 { return vec4f(0,0,0,alpha); }
        let dst = textureLoad(background, pixel, 0);
        if alpha <= 0.0 { return dst; }
        let b = dst.a * (1.0 - alpha);
        return vec4f((u.shadow.rgb * alpha + dst.rgb * b) / (alpha + b), alpha + b);
    }
    let sigma = max(0.5, u.axis.z * 0.5);
    let r = i32(ceil(3.0 * sigma));
    var sum = vec4f(0);
    var weight = 0.0;
    for (var j = -r; j <= r; j++) {
        let w = exp(-f32(j*j) / (2.0 * sigma * sigma));
        let p = clamp(pixel + step*j, vec2i(0), size - 1);
        let c = textureLoad(image, p, 0);
        sum += vec4f(c.rgb * c.a, c.a) * w;
        weight += w;
    }
    if sum.a <= 0.000001 { return vec4f(0); }
    return vec4f(sum.rgb / sum.a, sum.a / weight);
}
