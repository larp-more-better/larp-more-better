// AMD FidelityFX Ray Regeneration pre/post compute passes (Reflections, Diffuse GI, Distant Shadows).

cbuffer Constants : register(b0) {
    float4 c0;        // reflections: (scale.x, scale.y, reset, 0); shadows/diffuse: (proj_x, proj_y, proj_z, proj_w)
    float4 previousZ;
};

Texture2D<float4> t_radiance    : register(t0);
Texture2D<float4> t_hit         : register(t1);
Texture2D<float4> t_depth       : register(t2);
Texture2D<float4> t_motion      : register(t3);
Texture2D<float4> t_normalGloss : register(t4);
Texture2D<float4> t_specular    : register(t5);
Texture2D<uint>   t_rays        : register(t6);

Texture2D<uint>   t_uint_in     : register(t0);

RWTexture2D<float>  u_linearDepth   : register(u0);
RWTexture2D<float4> u_motionVectors : register(u1);
RWTexture2D<float4> u_normals       : register(u2);
RWTexture2D<float4> u_albedo        : register(u3);
RWTexture2D<float4> u_noisy         : register(u4);

RWTexture2D<float>  u_noisy_r16     : register(u4);
RWTexture2D<float4> u_out_radiance  : register(u0);
RWTexture2D<uint>   u_out_uint      : register(u0);

static const uint UNTRACED = 1u << 29;

float2 octNormal(uint ray) {
    return float2((float)(ray & 4095u), (float)((ray >> 12) & 4095u)) / 4095.0;
}

float2 surfaceNormal(float4 material) {
    uint3 bytes = (uint3)round(material.gba * 255.0);
    uint bits = bytes.x | (bytes.y << 8) | (bytes.z << 16);
    return float2((float)(bits & 4095u), (float)(bits >> 12)) / 4095.0;
}

float3 unpackLight(uint packedLight) {
    uint3 mantissa = uint3(packedLight, packedLight >> 9, packedLight >> 18) & 511u;
    return (float3)mantissa * exp2((float)(packedLight >> 27) - 24.0);
}

uint packLight(float3 color) {
    float3 c = max(color, 0.0);
    float m = max(c.r, max(c.g, c.b));
    if (m <= 1e-7) return 0u;
    int expShared = clamp((int)floor(log2(m)) + 16, 0, 31);
    float denom = exp2((float)(expShared - 24));
    uint3 q = min((uint3)round(c / denom), 511u);
    return q.r | (q.g << 9) | (q.b << 18) | ((uint)expShared << 27);
}

int2 sourcePixel(int2 p, uint ray, float z, int2 raySize) {
    if ((ray & UNTRACED) == 0u || ray == 0xffffffffu) return p;
    static const int2 offsets[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
    int2 best = int2(-1, -1);
    float err = 0.02;
    [unroll]
    for (int i = 0; i < 4; ++i) {
        int2 q = clamp(p + offsets[i], int2(0, 0), raySize - int2(1, 1));
        uint cand = t_rays.Load(int3(q, 0));
        if ((cand & UNTRACED) != 0u) continue;
        float delta = abs(t_depth.Load(int3(q, 0)).x - z) / max(z, 0.01);
        float2 diff = octNormal(cand) - octNormal(ray);
        float score = delta + dot(diff, diff);
        if (score < err) {
            err = score;
            best = q;
        }
    }
    return best;
}

[numthreads(8, 8, 1)]
void prepare_reflections(uint3 tid : SV_DispatchThreadID) {
    uint nw, nh;
    u_noisy.GetDimensions(nw, nh);
    int2 p = (int2)tid.xy;
    if (p.x >= (int)nw || p.y >= (int)nh) return;

    uint mw, mh;
    t_motion.GetDimensions(mw, mh);
    float2 invSize = 1.0 / float2((float)mw, (float)mh);

    uint rw, rh;
    t_rays.GetDimensions(rw, rh);
    int2 raySize = int2((int)rw, (int)rh);

    uint ray = t_rays.Load(int3(p, 0));
    int2 q = p * 2 + int2((int)((ray >> 24) & 1u), (int)((ray >> 25) & 1u));
    float z = t_depth.Load(int3(p, 0)).x;
    float2 xy = ((float2(q) + 0.5) * invSize * 2.0 - 1.0) * float2(1.0, -1.0) * c0.xy;
    float dz = dot(previousZ, float4(xy * z, z, 1.0)) - z;
    float2 mv = t_motion.Load(int3(q, 0)).xy * invSize;
    float4 material = t_normalGloss.Load(int3(q, 0));
    float2 oct = surfaceNormal(material);
    float3 encoded = t_specular.Load(int3(q, 0)).rgb;
    float3 squared = encoded * encoded;

    int2 src = sourcePixel(p, ray, z, raySize);
    bool valid = (ray != 0xffffffffu) && (src.x >= 0) && (z > 0.01) && (z < 5000.0);
    if (!valid) src = p;
    float dist = t_hit.Load(int3(src, 0)).x;
    float3 color = t_radiance.Load(int3(src, 0)).rgb;
    if (!valid || any(isnan(color)) || any(isinf(color)) || !(abs(dz) < 65504.0) ||
        !(abs(mv.x) < 65504.0 && abs(mv.y) < 65504.0)) {
        z = 0.0;
        mv = float2(0.0, 0.0);
        dz = 0.0;
        color = float3(0.0, 0.0, 0.0);
        dist = 0.0;
    }

    float roughness = 1.0 - material.r;
    float3 guide = float3(oct, roughness);
    float4 sig = float4(color, (dist >= 0.0 && dist < 65504.0) ? dist : 65504.0);

    // Glossy / metallic surface temporal stabilization (matches PengVIn prepare.comp):
    // Keeps mirror-like reflections (car paint, chrome, glass) sharp while removing shimmer.
    bool traced = (ray & UNTRACED) == 0u;
    bool stable = (z > 0.0) && (roughness <= 0.18) && (abs(mv.x) < 0.25 * invSize.x) && (abs(mv.y) < 0.25 * invSize.y);
    float age = (stable && traced) ? 1.0 : 0.0;
    if (stable && c0.z == 0.0) {
        float prevAge = u_motionVectors[p].w;
        float prevDepth = u_linearDepth[p];
        float3 deltaN = u_normals[p].xyz - guide;
        if (prevAge > 0.0 && abs(prevDepth - (z + dz)) < 0.01 * z && dot(deltaN, deltaN) < 0.001) {
            float4 prior = u_noisy[p];
            if (!traced && prevAge == 1.0) {
                sig = prior;
                age = 2.0;
            } else if (traced && abs(sig.w - prior.w) <= 0.25 * max(max(sig.w, prior.w), 0.01)) {
                float3 change = abs(sig.rgb - prior.rgb);
                float3 peak = max(sig.rgb, prior.rgb);
                float err = max(change.r, max(change.g, change.b)) / (0.012 + max(peak.r, max(peak.g, peak.b)));
                sig.rgb = lerp(sig.rgb, prior.rgb, 0.68 * (1.0 - smoothstep(0.4, 1.0, err)));
            }
        }
    }

    u_linearDepth[p] = z;
    u_motionVectors[p] = float4(mv, dz, age);
    u_normals[p] = float4(guide, 0.0);
    u_albedo[p] = float4(squared * (2.0 - squared), 1.0);
    u_noisy[p] = sig;
}

[numthreads(8, 8, 1)]
void compose_reflections(uint3 tid : SV_DispatchThreadID) {
    uint sw, sh;
    u_out_radiance.GetDimensions(sw, sh);
    int2 size = int2((int)sw, (int)sh);
    int2 p = (int2)tid.xy;
    if (p.x >= size.x || p.y >= size.y) return;

    // t0=filtered, t1=noisy, t2=normals, t6=rays, t4=depth
    if ((t_rays.Load(int3(p, 0)) & UNTRACED) != 0u) return;
    float3 guide = t_depth.Load(int3(p, 0)).xyz; // t2 = normals (oct.xy, roughness)
    float z = t_normalGloss.Load(int3(p, 0)).x;  // t4 = depth
    if (z == 0.0) return;

    float3 source = t_hit.Load(int3(p, 0)).rgb;  // t1 = noisy (temporally stabilized for glossy)
    // Preserve sharp mirror/metallic car-paint reflections (roughness <= 0.18) without neural blur.
    if (guide.z <= 0.18) {
        u_out_radiance[p] = float4(max(source, 0.0), 1.0);
        return;
    }

    float3 clean = t_radiance.Load(int3(p, 0)).rgb; // t0 = filtered
    if (any(isnan(clean)) || any(isinf(clean))) return;

    // Neighborhood guard prevents darkening/bleeding while letting FidelityFX denoise rough surfaces cleanly.
    float3 lo = source;
    float3 hi = source;
    static const int2 offsets[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
    [unroll]
    for (int i = 0; i < 4; ++i) {
        int2 q = clamp(p + offsets[i], int2(0, 0), size - int2(1, 1));
        if (abs(t_normalGloss.Load(int3(q, 0)).x - z) > 0.02 * z) continue;
        float3 dn = t_depth.Load(int3(q, 0)).xyz - guide;
        if (dot(dn, dn) > 0.01) continue;
        float3 sc = t_hit.Load(int3(q, 0)).rgb;
        lo = min(lo, sc);
        hi = max(hi, sc);
    }
    float3 result = lerp(source, clamp(max(clean, 0.0), lo, hi), smoothstep(0.18, 0.52, guide.z));
    u_out_radiance[p] = float4(max(result, 0.0), 1.0);
}

[numthreads(8, 8, 1)]
void prepare_diffuse(uint3 tid : SV_DispatchThreadID) {
    uint nw, nh;
    u_noisy.GetDimensions(nw, nh);
    int2 p = (int2)tid.xy;
    if (p.x >= (int)nw || p.y >= (int)nh) return;

    int2 q = p * 4;
    uint dw, dh;
    t_depth.GetDimensions(dw, dh);
    q = min(q, int2((int)dw - 1, (int)dh - 1));
    float2 invSize = 1.0 / float2((float)dw, (float)dh);
    float d = t_depth.Load(int3(q, 0)).x;
    float z = (d > 0.0) ? (c0.w / (d - c0.z)) : 0.0;
    float2 xy = ((float2(q) + 0.5) * invSize * 2.0 - 1.0) * float2(1.0, -1.0) * c0.xy;
    float dz = dot(previousZ, float4(xy * z, z, 1.0)) - z;
    float2 mv = t_motion.Load(int3(q, 0)).xy * invSize;
    float4 material = t_normalGloss.Load(int3(q, 0));

    float3 color = unpackLight(t_uint_in.Load(int3(q, 0)));
    if (any(isnan(color)) || any(isinf(color)) || !(abs(dz) < 65504.0)) {
        z = 0.0;
        mv = float2(0.0, 0.0);
        dz = 0.0;
        color = float3(0.0, 0.0, 0.0);
    }

    u_linearDepth[p] = z;
    u_motionVectors[p] = float4(mv, dz, 0.0);
    u_normals[p] = float4(surfaceNormal(material), 1.0 - material.r, 0.0);
    u_albedo[p] = t_specular.Load(int3(q, 0)); // t5 = diffuse base albedo
    u_noisy[p] = float4(color, 65504.0);
}

[numthreads(8, 8, 1)]
void compose_diffuse(uint3 tid : SV_DispatchThreadID) {
    uint fw, fh;
    u_out_uint.GetDimensions(fw, fh);
    int2 q = (int2)tid.xy;
    if (q.x >= (int)fw || q.y >= (int)fh) return;

    uint dw, dh;
    t_radiance.GetDimensions(dw, dh);
    int2 p = clamp(q / 4, int2(0, 0), int2((int)dw - 1, (int)dh - 1));
    float z = t_normalGloss.Load(int3(p, 0)).x; // t4 = depth
    if (z <= 0.01) return;

    float3 clean = t_radiance.Load(int3(p, 0)).rgb; // t0 = filtered
    if (any(isnan(clean)) || any(isinf(clean))) return;
    u_out_uint[q] = packLight(clean);
}

[numthreads(8, 8, 1)]
void prepare_shadows(uint3 tid : SV_DispatchThreadID) {
    uint nw, nh;
    u_noisy_r16.GetDimensions(nw, nh);
    int2 p = (int2)tid.xy;
    if (p.x >= (int)nw || p.y >= (int)nh) return;

    int2 q = p * 2;
    uint dw, dh;
    t_depth.GetDimensions(dw, dh);
    float2 invSize = 1.0 / float2((float)dw, (float)dh);
    float d = t_depth.Load(int3(q, 0)).x;
    float z = (d > 0.0) ? (c0.w / (d - c0.z)) : 0.0;
    float2 xy = ((float2(q) + 0.5) * invSize * 2.0 - 1.0) * float2(1.0, -1.0) * c0.xy;
    float dz = dot(previousZ, float4(xy * z, z, 1.0)) - z;
    float2 mv = t_motion.Load(int3(q, 0)).xy * invSize;
    float4 material = t_normalGloss.Load(int3(q, 0));

    u_linearDepth[p] = z;
    u_motionVectors[p] = float4(mv, dz, 0.0);
    u_normals[p] = float4(surfaceNormal(material), 1.0 - material.r, 0.0);

    uint mask = t_uint_in.Load(int3(p, 0));
    float vis = (float)(mask & 255u) / 255.0;
    u_noisy_r16[p] = vis * vis;
}

[numthreads(8, 8, 1)]
void compose_shadows(uint3 tid : SV_DispatchThreadID) {
    uint sw, sh;
    u_out_uint.GetDimensions(sw, sh);
    int2 p = (int2)tid.xy;
    if (p.x >= (int)sw || p.y >= (int)sh) return;

    uint mask = u_out_uint[p];
    if ((mask & 0xf00u) == 0u) return;
    float source = t_hit.Load(int3(p, 0)).r;     // t1 = noisy
    float clean = t_radiance.Load(int3(p, 0)).r; // t0 = filtered
    if (isnan(clean) || isinf(clean)) return;
    float light = clamp(clean, max(0.0, source - 0.2), min(1.0, source + 0.2));
    uint encoded = (uint)round(sqrt(light) * 255.0);
    u_out_uint[p] = (mask & 0xff00u) | encoded;
}
