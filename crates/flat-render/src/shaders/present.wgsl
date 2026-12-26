@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = array(vec2f(-1,-1), vec2f(3,-1), vec2f(-1,3));
    return vec4f(p[i], 0, 1);
}

@group(0) @binding(0) var image: texture_2d<f32>;
struct PresentUniforms {
    window: vec4<f32>, // zoomed full size, then viewport origin
}
@group(0) @binding(2) var<uniform> u: PresentUniforms;

@fragment
fn fs_main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let size = vec2f(textureDimensions(image));
    let ratio = u.window.xy / size;
    let visible = u.window.xy / max(ratio.x, ratio.y);
    let offset = (size - visible) * 0.5;
    let p = floor(offset + (pos.xy + u.window.zw) / u.window.xy * visible);
    return textureLoad(image, vec2i(clamp(p, vec2f(0), size - 1.0)), 0);
}

// Fragment positions include the viewport origin. Convert back to pane UVs.
@fragment
fn fs_blit(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let uv = (pos.xy - u.window.zw) / u.window.xy;
    let size = vec2f(textureDimensions(image));
    let c = textureLoad(image, vec2i(clamp(uv * size, vec2f(0), size - 1.0)), 0);
    return vec4f(c.rgb * c.a, 1.0);
}
