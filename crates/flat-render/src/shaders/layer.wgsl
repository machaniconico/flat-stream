@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = array(vec2f(-1,-1), vec2f(3,-1), vec2f(-1,3));
    return vec4f(p[i], 0, 1);
}

@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var background: texture_2d<f32>;
struct LayerUniforms {
    rect: vec4<f32>,    // destination origin and visible content size
    region: vec4<f32>,  // local origin within the full, unclipped layer and full size
    crop: vec4<f32>,
    options: vec4<f32>, // radius, opacity, filter count, preparation pass
    keys: array<vec4<f32>, 8>,
    params: array<vec4<f32>, 8>,
}
@group(0) @binding(2) var<uniform> u: LayerUniforms;

// Capture lookup table: visible width, then X and Y source texel indices.
// A zero width selects an already rasterized layer.
@group(0) @binding(3) var<storage, read> axes: array<u32>;

fn luma(c: vec3f) -> f32 {
    return dot(c, vec3f(0.2126, 0.7152, 0.0722));
}
fn chroma(c: vec3f) -> vec2f {
    return (c.br - luma(c)) / vec2f(1.8556, 1.5748);
}
fn filtered(input: vec4f) -> vec4f {
    var c = input;
    for (var i = 0u; i < u32(u.options.z); i++) {
        let k = u.keys[i];
        let p = u.params[i];
        if k.w > 0.0 {
            let d = distance(chroma(c.rgb), chroma(k.rgb)) - p.x;
            if d <= 0.0 {
                c.a = 0.0;
            } else {
                if d < p.y { c.a *= smoothstep(0.0, p.y, d); }
                if d < p.z {
                    let y = luma(c.rgb);
                    c = vec4f(y + (c.rgb - y) * d / p.z, c.a);
                }
            }
        } else {
            let v = (pow(c.rgb, vec3f(1.0 / p.w)) - 0.5) * (1.0 + p.y) + 0.5 + p.x;
            c = vec4f(v + (v - luma(v)) * p.z, c.a);
        }
        c = floor(saturate(c) * 255.0 + 0.5) / 255.0;
    }
    return c;
}

@fragment
fn fs_main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    var dst = vec4f(0);
    if u.options.w == 0.0 { dst = textureLoad(background, vec2i(pos.xy), 0); }
    let local = pos.xy - u.rect.xy;
    let point = local + u.region.xy;
    if any(local < vec2f(0)) || any(local >= u.rect.zw) ||
       any(point < u.crop.xy) || any(point >= u.crop.zw) { return dst; }
    var texel = vec2i(local);
    if axes[0] != 0u {
        texel = vec2i(i32(axes[1u + u32(local.x)]),
                      i32(axes[1u + axes[0] + u32(local.y)]));
    }
    var src = filtered(textureLoad(image, texel, 0));
    let half_size = u.region.zw * 0.5;
    let radius = min(u.options.x, min(half_size.x, half_size.y));
    if radius > 0.0 {
        let outside = max(abs(point - half_size) - (half_size - radius), vec2f(0));
        if any(outside > vec2f(0)) {
            let coverage = saturate(0.5 - (length(outside) - radius));
            src.a = floor(src.a * coverage * 255.0 + 0.5) / 255.0;
        }
    }
    let a = src.a * u.options.y;
    if a <= 0.0 { return dst; }
    let b = dst.a * (1.0 - a);
    return vec4f((src.rgb * a + dst.rgb * b) / (a + b), a + b);
}
