// Client-side 3D LUT color calibration pass (Nightjar #356).
//
// Applied once to display-referred video RGB after YUV/plane reconstruction, Frame Warp (with
// vertex-color edge fade), upscaling, and tone mapping, and before final output encoding/dither.
//
// Vulkan / SDL_GPU fragment shader (translated to Metal via metal/generate.py):
//   glslangValidator -V -D -e fragment -S frag --auto-sampled-textures --target-env vulkan1.0 lut3d.hlsl -o lut3d.spv
// SDL_GPU binds the drawn SDL_Texture at fragment sampler slot 0 (t0/s0, space2) and custom
// SDL_GPURenderState sampler_bindings starting at slot 1 (t1/s1, space2), with fragment uniforms
// at b0, space3. Vertex inputs match SDL's tri_texture.vert.hlsl (COLOR0, TEXCOORD0, SV_Position).
//
// Direct3D 11 compiles `vertex` (vs_5_0) and `fragment` (ps_5_0) without VULKAN defined.

#ifdef VULKAN
Texture2D<float4> sourceTex : register(t0, space2);
SamplerState sourceSampler : register(s0, space2);
Texture3D<float4> lutTex : register(t1, space2);
SamplerState lutSampler : register(s1, space2);
cbuffer LutParams : register(b0, space3) {
#else
Texture2D<float4> sourceTex : register(t0);
SamplerState sourceSampler : register(s0);
Texture3D<float4> lutTex : register(t1);
SamplerState lutSampler : register(s1);
cbuffer LutParams : register(b0) {
#endif
    float3 domainMin;
    float lutSize;
    float3 domainInvSpan;
    float inputUnitNits;
    float outputUnitNits;
    uint srcMode;
    uint dstMode;
    uint flags;
    // xy = UV offset, zw = UV scale. SDL_GPU draws pass (0, 0, 1, 1) because tri_texture.vert
    // already carries exact source-cropped UVs; D3D11 fullscreen triangle uses uvRect for crop.
    float4 uvRect;
};

struct Fragment {
    float4 color : COLOR0;
    float2 uv : TEXCOORD0;
    float4 position : SV_Position;
};

#ifndef VULKAN
Fragment vertex(uint id : SV_VertexID) {
    Fragment o;
    float2 p = float2((id << 1) & 2, id & 2);
    o.position = float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = p;
    o.color = float4(1.0, 1.0, 1.0, 1.0);
    return o;
}
#endif

// Color space / transfer modes shared with stream/lut.rs (`ColorMode`).
static const uint MODE_ENC_SDR = 0u;
static const uint MODE_LIN_SRGB = 1u;
static const uint MODE_PQ_2020 = 2u;
static const uint MODE_LIN_709 = 3u;

// Rec.709 / sRGB <-> Rec.2020 linear primary matrices (ITU-R BT.2087, matching color_lut.rs).
static const float3x3 bt709To2020 = float3x3(
    0.627404, 0.329283, 0.043313,
    0.069097, 0.919540, 0.011362,
    0.016391, 0.088013, 0.895595);

static const float3x3 bt2020To709 = float3x3(
    1.660491, -0.587641, -0.072850,
    -0.124550, 1.132900, -0.008349,
    -0.018151, -0.100579, 1.118730);

float3 linearToSrgb(float3 v) {
    float3 x = saturate(v);
    float3 hi = 1.055 * pow(max(x, 0.0031308), 1.0 / 2.4) - 0.055;
    float3 lo = x * 12.92;
    return lerp(hi, lo, step(x, 0.0031308));
}

float3 srgbToLinear(float3 v) {
    float3 x = saturate(v);
    float3 hi = pow((x + 0.055) / 1.055, 2.4);
    float3 lo = x / 12.92;
    return lerp(hi, lo, step(x, 0.04045));
}

float3 linearToPq(float3 y) {
    const float m1 = 2610.0 / 16384.0;
    const float m2 = 2523.0 / 4096.0 * 128.0;
    const float c1 = 3424.0 / 4096.0;
    const float c2 = 2413.0 / 4096.0 * 32.0;
    const float c3 = 2392.0 / 4096.0 * 32.0;
    float3 x = saturate(y);
    float3 ym1 = pow(max(x, 1.0e-12), m1);
    float3 pq = pow(max((c1 + c2 * ym1) / (1.0 + c3 * ym1), 1.0e-12), m2);
    return lerp(float3(0.0, 0.0, 0.0), saturate(pq), step(1.0e-12, x));
}

float3 pqToLinear(float3 pq) {
    const float m1 = 2610.0 / 16384.0;
    const float m2 = 2523.0 / 4096.0 * 128.0;
    const float c1 = 3424.0 / 4096.0;
    const float c2 = 2413.0 / 4096.0 * 32.0;
    const float c3 = 2392.0 / 4096.0 * 32.0;
    float3 e = saturate(pq);
    float3 ep = pow(max(e, 1.0e-12), 1.0 / m2);
    float3 num = max(ep - c1, 0.0);
    float3 den = max(c2 - c3 * ep, 1.0e-7);
    float3 ratio = num / den;
    float3 lin = pow(max(ratio, 1.0e-12), 1.0 / m1);
    return lerp(float3(0.0, 0.0, 0.0), saturate(lin), step(1.0e-12, ratio));
}

float3 applyLut3D(float3 c) {
    float3 norm = saturate((c - domainMin) * domainInvSpan);
    float3 uvw = norm * ((lutSize - 1.0) / lutSize) + (0.5 / lutSize);
    return lutTex.SampleLevel(lutSampler, uvw, 0).rgb;
}

float4 fragment(Fragment input) : SV_Target {
    float2 uv = input.uv * uvRect.zw + uvRect.xy;
    float4 texel = sourceTex.Sample(sourceSampler, uv);
    // Apply Frame Warp mesh edge fade (vertex COLOR0) before LUT evaluation; preserve alpha.
    float3 c = texel.rgb * input.color.rgb;
    float alpha = texel.a * input.color.a;

    // 1. Convert display-referred input into the LUT's encoded evaluation space (sRGB or PQ BT.2020).
    // Never clamp negative linear BT.709 components before bt709To2020.
    float3 lutIn;
    if (srcMode == MODE_ENC_SDR) {
        lutIn = c;
    } else if (srcMode == MODE_LIN_SRGB) {
        lutIn = linearToSrgb(saturate(c));
    } else if (srcMode == MODE_PQ_2020) {
        lutIn = c;
    } else {
        // MODE_LIN_709
        float3 linear2020 = max(mul(bt709To2020, c), 0.0);
        lutIn = linearToPq(linear2020 * (inputUnitNits / 10000.0));
    }

    // 2. Evaluate 3D LUT (trilinear in RGBA16F) and clamp encoded output to [0, 1].
    float3 lutOut = saturate(applyLut3D(lutIn));

    // 3. Convert calibrated output into the target surface's expected encoding and luminance unit.
    // Never clamp negative linear BT.709 components after bt2020To709.
    float3 result;
    if (dstMode == MODE_ENC_SDR) {
        result = lutOut;
    } else if (dstMode == MODE_LIN_SRGB) {
        result = srgbToLinear(lutOut) * (inputUnitNits / outputUnitNits);
    } else if (dstMode == MODE_PQ_2020) {
        result = lutOut;
    } else {
        // MODE_LIN_709
        float3 nits2020 = pqToLinear(lutOut) * 10000.0;
        result = mul(bt2020To709, nits2020) / outputUnitNits;
    }

    return float4(result, alpha);
}
