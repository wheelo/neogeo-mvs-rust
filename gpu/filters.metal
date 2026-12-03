// The four filters of src/upscale.rs, as Metal fragment shaders.
//
// This is the path meant to hold 4K at 120 Hz: the Rust side hands over the arcade's native
// 320x224 frame (kof98_render_native), and the GPU does everything above it — nearest, bilinear,
// Lanczos-3 and the edge-aware directional filter — in linear light, exactly as the CPU reference
// does. `portable-kof98 compare` and `selftest` are the known-good results the shaders are judged
// against, so "it looks right" is a check rather than an opinion.
//
// The uniforms mirror `upscale::Scaling`: the letterboxed picture rectangle inside the drawable,
// the source size, and the filter selector.

#include <metal_stdlib>
using namespace metal;

struct Uniforms {
    float2 source_size;     // 320 x 224
    float2 picture_size;    // the letterboxed rectangle inside the drawable
    float2 drawable_size;   // e.g. 3840 x 2160
    uint   filter;          // 0 nearest, 1 bilinear, 2 lanczos3, 3 directional
    uint   linear_light;    // 1 = filter in linear light (what the CPU reference does)
};

struct VertexOut {
    float4 position [[position]];
    float2 uv;              // 0..1 across the drawable, y down
};

// A fullscreen triangle: no vertex buffer, no index buffer.
vertex VertexOut fullscreen_vertex(uint vertex_id [[vertex_id]]) {
    const float2 positions[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };
    VertexOut out;
    out.position = float4(positions[vertex_id], 0.0, 1.0);
    out.uv = (positions[vertex_id] * float2(0.5, -0.5)) + 0.5;
    return out;
}

// sRGB <-> linear. The CPU path uses 256/4096-entry tables; the analytic curve differs by less than
// one 8-bit step, which is what keeps a comparison screenshot of the two paths meaningful.
static inline float srgb_to_linear(float c) {
    return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4);
}

static inline float linear_to_srgb(float c) {
    c = clamp(c, 0.0, 1.0);
    return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

static inline float3 to_linear(float3 c, uint linear_light) {
    return linear_light != 0 ? float3(srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b)) : c;
}

// One texel, in the working space.
static inline float3 tap(texture2d<float> source, int2 pixel, uint linear_light) {
    constexpr sampler point_sampler(coord::normalized, filter::nearest, address::clamp_to_edge);
    int2 size = int2(source.get_width(), source.get_height());
    float2 uv = (float2(clamp(pixel, int2(0), size - 1)) + 0.5) / float2(size);
    return to_linear(source.sample(point_sampler, uv).rgb, linear_light);
}

// Lanczos-3, matching upscale::lanczos3_taps (including the 1e-9 guard at x = 0).
static inline float lanczos3(float x) {
    x = fabs(x);
    if (x < 1e-5) return 1.0;
    if (x >= 3.0) return 0.0;
    const float px = M_PI_F * x;
    return (sin(px) / px) * (sin(px / 3.0) / (px / 3.0));
}

static inline float luma_of(float3 c) {
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

fragment float4 kof98_fragment(VertexOut in [[stage_in]],
                               texture2d<float> source [[texture(0)]],
                               constant Uniforms &u [[buffer(0)]]) {
    // Letterbox: outside the picture rectangle the frame is black, as in Scaling::destination_rect.
    float2 origin = (u.drawable_size - u.picture_size) * 0.5;
    float2 local = in.uv * u.drawable_size - origin;
    if (local.x < 0.0 || local.y < 0.0 || local.x >= u.picture_size.x || local.y >= u.picture_size.y) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    // Output pixel -> source coordinate at pixel centres (the +0.5/-0.5 of the CPU path).
    float2 scale = u.source_size / u.picture_size;
    float2 uv = (local + 0.5) * scale - 0.5;
    float2 base = floor(uv);
    float2 frac = uv - base;
    int2 p = int2(base);
    float3 rgb;

    if (u.filter == 0) {
        // Nearest: the literal arcade pixels. Converted at the end like everything else, so the
        // tool can also show "byte-exact passthrough" by turning linear_light off.
        constexpr sampler point_sampler(coord::normalized, filter::nearest, address::clamp_to_edge);
        int2 size = int2(u.source_size);
        float2 suv = (float2(clamp(int2(floor(uv)), int2(0), size - 1)) + 0.5) / float2(size);
        float3 c = source.sample(point_sampler, suv).rgb;
        return float4(u.linear_light != 0 ? float3(linear_to_srgb(srgb_to_linear(c.r)),
                                                   linear_to_srgb(srgb_to_linear(c.g)),
                                                   linear_to_srgb(srgb_to_linear(c.b)))
                                          : c, 1.0);
    } else if (u.filter == 1) {
        float3 c00 = tap(source, p, u.linear_light);
        float3 c10 = tap(source, p + int2(1, 0), u.linear_light);
        float3 c01 = tap(source, p + int2(0, 1), u.linear_light);
        float3 c11 = tap(source, p + int2(1, 1), u.linear_light);
        rgb = mix(mix(c00, c10, frac.x), mix(c01, c11, frac.x), frac.y);
    } else if (u.filter == 2) {
        // Separable Lanczos-3, 6 x 6 taps.
        float3 acc = float3(0.0);
        float wsum = 0.0;
        for (int j = -2; j <= 3; ++j) {
            float wy = lanczos3(uv.y - float(p.y + j));
            for (int i = -2; i <= 3; ++i) {
                float w = lanczos3(uv.x - float(p.x + i)) * wy;
                acc += tap(source, p + int2(i, j), u.linear_light) * w;
                wsum += w;
            }
        }
        rgb = wsum != 0.0 ? acc / wsum : acc;
    } else {
        // Directional / edge-aware: four taps, weighted down across a luminance edge.
        float3 c00 = tap(source, p, u.linear_light);
        float3 c10 = tap(source, p + int2(1, 0), u.linear_light);
        float3 c01 = tap(source, p + int2(0, 1), u.linear_light);
        float3 c11 = tap(source, p + int2(1, 1), u.linear_light);
        float l0 = luma_of(c00);
        const float K = 64.0;
        float e1 = max(1.0 - fabs(luma_of(c10) - l0) * K, 0.0);
        float e2 = max(1.0 - fabs(luma_of(c01) - l0) * K, 0.0);
        float e3 = max(1.0 - fabs(luma_of(c11) - l0) * K, 0.0);
        float w0 = (1.0 - frac.x) * (1.0 - frac.y);
        float w1 = frac.x * (1.0 - frac.y) * e1;
        float w2 = (1.0 - frac.x) * frac.y * e2;
        float w3 = frac.x * frac.y * e3;
        float wsum = w0 + w1 + w2 + w3;
        if (wsum < 1e-6) {
            w0 = (1.0 - frac.x) * (1.0 - frac.y);
            w1 = frac.x * (1.0 - frac.y);
            w2 = (1.0 - frac.x) * frac.y;
            w3 = frac.x * frac.y;
            wsum = 1.0;
        }
        rgb = (c00 * w0 + c10 * w1 + c01 * w2 + c11 * w3) / wsum;
    }

    if (u.linear_light != 0) {
        rgb = float3(linear_to_srgb(rgb.r), linear_to_srgb(rgb.g), linear_to_srgb(rgb.b));
    }
    return float4(rgb, 1.0);
}
