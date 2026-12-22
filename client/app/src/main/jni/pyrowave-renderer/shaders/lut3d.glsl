// Shared 3D LUT sampling block for PyroWave Vulkan fragment shaders (nightjar#356).
#ifdef LUT3D_SET2
#define LUT_SET 2
#else
#define LUT_SET 1
#endif
layout(set = LUT_SET, binding = 0) uniform sampler3D u_lut3d;
layout(set = LUT_SET, binding = 1) uniform LutParams {
    vec4 domainMinSize; // xyz = domainMin, w = lutSize
    vec4 domainInvSpan; // xyz = 1.0 / (domainMax - domainMin), w = reserved
} lutParams;

vec3 applyLut3D(vec3 c) {
    vec3 norm = clamp((c - lutParams.domainMinSize.xyz) * lutParams.domainInvSpan.xyz, 0.0, 1.0);
    float n = lutParams.domainMinSize.w;
    vec3 uvw = norm * ((n - 1.0) / n) + (0.5 / n);
    return clamp(texture(u_lut3d, uvw).rgb, 0.0, 1.0);
}
