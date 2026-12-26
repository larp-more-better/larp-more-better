// Depth/normal-only contact occlusion. Fixed taps add no per-frame sampling noise.
#define STANDALONE_OCCLUSION
#include "pt_common.hlsli"
Texture2D<float4> in_stock : register(t2);
RWTexture2D<float4> gi_out : register(u0);

float visibility(int2 p) {
    float d = DepthAt(p);
    if (IsSky(d) || LeftOfDivider(p)) return 1;
    float z = LinearZ(d);
    if (!(z > 0.0 && z < live_fade_end)) return 1;
    float3 P = Position(p, z);
    float blend = gi_strength * (1.0 - smoothstep(live_fade_begin, live_fade_end, length(P)));
    if (!(blend > 0.0)) return 1;
    float3 ns = DecodeTitleNormal(in_normal.Load(int3(p, 0)).yzw);
    float3 ng = GeometricNormal(p, z, P, ns);
    float3 n = normalize(ng + ns * 0.45);
    if (!all(isfinite(n))) return 1;
    float pixel = max(1e-5, 2 * z * length(ray_y) * inv_size.y);
    float radius = clamp(gi_radius, 0.15, 1.25);
    float footprint = clamp(radius / pixel, 4.0, 72.0);
    float bias = max(pixel * 0.35, 0.004);
    float sum = 0;
    [unroll] for (int i = 0; i < 8; i++) {
        float angle = (i + 0.25) * 0.7853981634;
        float2 dir = float2(cos(angle), sin(angle));
        float best = 0;
        [unroll] for (int j = 1; j <= 4; j++) {
            float u = j * 0.25;
            int2 q = p + int2(round(dir * (1.0 + (footprint - 1.0) * u * u)));
            if (any(q < 0) || any(q >= int2(size))) continue;
            float sampleD = DepthAt(q);
            if (IsSky(sampleD)) continue;
            float3 v = Position(q, LinearZ(sampleD)) - P;
            float r2 = dot(v, v);
            if (!(r2 > 1e-8 && r2 < radius * radius)) continue;
            float h = saturate((dot(n, v) - bias) * rsqrt(r2) - 0.06);
            best = max(best, h * (1 - r2 / (radius * radius)));
        }
        sum += best;
    }
    return saturate(1 - blend * (sum / 8.0));
}
[RootSignature(PT_ROOT)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    float4 stock = in_stock.Load(int3(id.xy, 0));
    stock.rgb *= visibility(int2(id.xy));
    gi_out[id.xy] = stock;
}
