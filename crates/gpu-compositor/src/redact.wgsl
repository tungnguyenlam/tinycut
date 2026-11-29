struct Params {
    width: u32,
    height: u32,
    style: u32,     // 0 = Gaussian Horizontal, 1 = Pixelate, 2 = SolidMask, 3 = Gaussian Vertical
    box_count: u32,
    radius: u32,    // Gaussian radius (styles 0/3) or mosaic block size (style 1)
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

struct RedactBox {
    x1: u32,
    y1: u32,
    x2: u32,
    y2: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> src_pixels: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst_pixels: array<u32>;
@group(0) @binding(3) var<storage, read> boxes: array<RedactBox>;

fn unpack_rgba(p: u32) -> vec4<f32> {
    return vec4<f32>(
        f32(p & 255u),
        f32((p >> 8u) & 255u),
        f32((p >> 16u) & 255u),
        f32((p >> 24u) & 255u),
    );
}

fn pack_rgba(c: vec4<f32>) -> u32 {
    let r = u32(clamp(round(c.x), 0.0, 255.0));
    let g = u32(clamp(round(c.y), 0.0, 255.0));
    let b = u32(clamp(round(c.z), 0.0, 255.0));
    let a = u32(clamp(round(c.w), 0.0, 255.0));
    return r | (g << 8u) | (b << 16u) | (a << 24u);
}

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = gid.x;
    let y = gid.y;
    if (x >= params.width || y >= params.height) {
        return;
    }

    let idx = y * params.width + x;
    let r_u = max(params.radius, 1u);
    var inside = false;
    for (var i = 0u; i < params.box_count; i = i + 1u) {
        let b = boxes[i];
        if (params.style == 0u) {
            // Pass 1 (Gaussian Horizontal): also blur the vertical halo [y1 - r, y2 + r) so Pass 2
            // (Gaussian Vertical) never mixes horizontally-blurred interior rows with sharp exterior rows.
            let y1_h = select(0u, b.y1 - r_u, b.y1 > r_u);
            let y2_h = min(params.height, b.y2 + r_u);
            if (x >= b.x1 && x < b.x2 && y >= y1_h && y < y2_h) {
                inside = true;
                break;
            }
        } else if (x >= b.x1 && x < b.x2 && y >= b.y1 && y < b.y2) {
            inside = true;
            break;
        }
    }

    if (!inside) {
        if (params.style != 3u) {
            dst_pixels[idx] = src_pixels[idx];
        }
        return;
    }

    if (params.style == 2u) {
        // SolidMask (opaque dark charcoal RGBA = 18, 18, 22, 255)
        dst_pixels[idx] = 0xFF161212u;
        return;
    }

    if (params.style == 1u) {
        // Resolution-adaptive mosaic pixelation
        let block = max(params.radius, 4u);
        let bx = min((x / block) * block + (block / 2u), params.width - 1u);
        let by = min((y / block) * block + (block / 2u), params.height - 1u);
        dst_pixels[idx] = src_pixels[by * params.width + bx];
        return;
    }

    // True separable Gaussian blur (style 0 = horizontal pass, style 3 = vertical pass)
    let r = i32(max(params.radius, 1u));
    let sigma = max(1.5, f32(r) * 0.45);
    let inv_two_sigma2 = 1.0 / (2.0 * sigma * sigma);
    var acc = vec4<f32>(0.0);
    var wsum = 0.0;

    if (params.style == 0u) {
        let max_x = i32(params.width) - 1;
        for (var dx = -r; dx <= r; dx = dx + 1) {
            let sx = u32(clamp(i32(x) + dx, 0, max_x));
            let w = exp(-f32(dx * dx) * inv_two_sigma2);
            acc = acc + unpack_rgba(src_pixels[y * params.width + sx]) * w;
            wsum = wsum + w;
        }
    } else {
        let max_y = i32(params.height) - 1;
        for (var dy = -r; dy <= r; dy = dy + 1) {
            let sy = u32(clamp(i32(y) + dy, 0, max_y));
            let w = exp(-f32(dy * dy) * inv_two_sigma2);
            acc = acc + unpack_rgba(src_pixels[sy * params.width + x]) * w;
            wsum = wsum + w;
        }
    }

    dst_pixels[idx] = pack_rgba(acc / max(wsum, 1e-6));
}
