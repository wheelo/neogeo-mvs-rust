// The four filters of src/upscale.rs, as HLSL (Direct3D 11), for the Windows presenter.
//
// This is the same picture pipeline as gpu/filters.metal: Rust hands over the arcade's native
// 320x224 frame (kof98_render_native), the GPU does everything above it, and the CPU path in
// src/upscale.rs stays behind as the reference the shaders are checked against.
//
// Differences from the Metal version are syntax only: a fullscreen triangle from SV_VertexID, a
// cbuffer instead of a constant buffer argument, and SampleLevel on an explicit sampler state.
// `app/windows/presenter.c` embeds this text and compiles it at run time with D3DCompile, so the
// Windows build needs no shader toolchain at build time.

struct Uniforms {
    float2 source_size;     // 320 x 224
    float2 picture_size;    // letterboxed rectangle inside the drawable
    float2 drawable_size;   // e.g. 3840 x 2160
    uint   filter;          // 0 nearest, 1 bilinear, 2 lanczos3, 3 directional
    uint   linear_light;    // 1 = filter in linear light
};

cbuffer Frame : register(b0) { Uniforms u; };

Texture2D<float4> source : register(t0);
SamplerState pointSampler : register(s0);

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

// Fullscreen triangle, no vertex buffer.
VSOut vs_main(uint id : SV_VertexID) {
    const float2 positions[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };
    VSOut o;
    o.pos = float4(positions[id], 0.0, 1.0);
    o.uv = positions[id] * float2(0.5, -0.5) + 0.5;
    return o;
}

float srgb_to_linear(float c) {
    return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4);
}

float linear_to_srgb(float c) {
    c = saturate(c);
    return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

float3 to_linear(float3 c, uint linear_light) {
    return linear_light != 0 ? float3(srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b)) : c;
}

float3 tap(int2 pixel, uint linear_light) {
    int2 size = int2(u.source_size);
    int2 p = clamp(pixel, int2(0), size - 1);
    float2 uv = (float2(p) + 0.5) / float2(size);
    return to_linear(source.SampleLevel(pointSampler, uv, 0).rgb, linear_light);
}

float lanczos3(float x) {
    x = abs(x);
    if (x < 1e-5) return 1.0;
    if (x >= 3.0) return 0.0;
    const float px = 3.14159265 * x;
    return (sin(px) / px) * (sin(px / 3.0) / (px / 3.0));
}

float luma_of(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

float4 ps_main(VSOut i) : SV_Target {
    float2 origin = (u.drawable_size - u.picture_size) * 0.5;
    float2 local = i.uv * u.drawable_size - origin;
    if (local.x < 0.0 || local.y < 0.0 || local.x >= u.picture_size.x || local.y >= u.picture_size.y) {
        return float4(0.0, 0.0, 0.0, 1.0);   // letterbox bar
    }

    float2 scale = u.source_size / u.picture_size;
    float2 uv = (local + 0.5) * scale - 0.5;
    float2 base = floor(uv);
    float2 frac = uv - base;
    int2 p = int2(base);
    float3 rgb;

    if (u.filter == 0) {
        int2 size = int2(u.source_size);
        float2 suv = (float2(clamp(int2(floor(uv)), int2(0), size - 1)) + 0.5) / float2(size);
        float3 c = source.SampleLevel(pointSampler, suv, 0).rgb;
        return float4(u.linear_light != 0
            ? float3(linear_to_srgb(srgb_to_linear(c.r)), linear_to_srgb(srgb_to_linear(c.g)), linear_to_srgb(srgb_to_linear(c.b)))
            : c, 1.0);
    } else if (u.filter == 1) {
        float3 c00 = tap(p + int2(0, 0), u.linear_light);
        float3 c10 = tap(p + int2(1, 0), u.linear_light);
        float3 c01 = tap(p + int2(0, 1), u.linear_light);
        float3 c11 = tap(p + int2(1, 1), u.linear_light);
        rgb = lerp(lerp(c00, c10, frac.x), lerp(c01, c11, frac.x), frac.y);
    } else if (u.filter == 2) {
        float3 acc = 0.0;
        float wsum = 0.0;
        for (int j = -2; j <= 3; ++j) {
            float wy = lanczos3(uv.y - (base.y + j));
            for (int k = -2; k <= 3; ++k) {
                float w = lanczos3(uv.x - (base.x + k)) * wy;
                acc += tap(p + int2(k, j), u.linear_light) * w;
                wsum += w;
            }
        }
        rgb = wsum != 0.0 ? acc / wsum : acc;
    } else {
        float3 c00 = tap(p + int2(0, 0), u.linear_light);
        float3 c10 = tap(p + int2(1, 0), u.linear_light);
        float3 c01 = tap(p + int2(0, 1), u.linear_light);
        float3 c11 = tap(p + int2(1, 1), u.linear_light);
        float l0 = luma_of(c00);
        const float K = 64.0;
        float e1 = max(1.0 - abs(luma_of(c10) - l0) * K, 0.0);
        float e2 = max(1.0 - abs(luma_of(c01) - l0) * K, 0.0);
        float e3 = max(1.0 - abs(luma_of(c11) - l0) * K, 0.0);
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
