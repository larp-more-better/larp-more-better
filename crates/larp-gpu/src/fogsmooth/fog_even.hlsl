// Evens out the pattern of the engine's fog and smoke (src/render/smooth/fog.rs). After PengVIn's external/fog.comp (GPL-3.0-or-later).
//
//   dxc -T cs_6_0 -E main -Fo fog_even.dxil fog_even.hlsl
//
// The engine traces one point in four of its fog in a frame and takes the others from the frames before. Where the light in it moves, new and old
// differ in a pattern that comes again every four points. Five points in a row with these shares have it no more. Run twice: along a row, then
// down a column. A point far before or behind counts for nothing, so the edges of what stands in the fog stay.
cbuffer Constants : register(b0) {
    int2 along;
};
Texture2D<uint> light : register(t0);
Texture2D<float4> clear : register(t1);
Texture2D<float> depths : register(t2);
RWTexture2D<uint> light_out : register(u0);
RWTexture2D<float4> clear_out : register(u1);

static const float SHARES[5] = { 0.125, 0.25, 0.25, 0.25, 0.125 };
// How far a point may be before or behind, as a part of how far away it is, and at least (metres).
static const float FURTHER = 0.1;
static const float LEAST = 0.05;
// So far away it is the sky, wherever it is.
static const float SKY = 1e4;

// R9G9B9E5, as the engine has it.
float3 unpacked(uint p) {
    return float3((uint3(p, p >> 9, p >> 18)) & 511u) * asfloat(((p >> 27) + 103u) << 23);
}

uint packed(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float peak = max(asfloat(0x37800000u), max(c.r, max(c.g, c.b)));
    uint bias = (asuint(peak) + 0x07804000u) & 0x7f800000u;
    precise float3 mantissa = c + asfloat(bias);
    uint3 m = asuint(mantissa) & 511u;
    return m.r | (m.g << 9) | (m.b << 18) | ((bias << 4) + 0x10000000u);
}

[numthreads(8, 8, 1)]
void main(uint2 id : SV_DispatchThreadID) {
    uint2 size;
    light.GetDimensions(size.x, size.y);
    if (any(id >= size)) return;
    int2 q = int2(id), last = int2(size) - 1;
    float depth = depths[q], reach = max(depth * FURTHER, LEAST);
    float4 own = clear[q];
    float3 lit = 0.0, through = 0.0;
    float total = 0.0;
    [unroll] for (int i = -2; i <= 2; ++i) {
        int2 p = clamp(q + along * i, int2(0, 0), last);
        float there = depths[p];
        // (One that is no number is near nothing.)
        if (i != 0 && !(abs(there - depth) < reach || min(there, depth) > SKY)) continue;
        lit += SHARES[i + 2] * unpacked(light[p]);
        through += SHARES[i + 2] * clear[p].rgb;
        total += SHARES[i + 2];
    }
    light_out[q] = packed(lit / total);
    // (The last number says how sure the engine is of a point, and is its own.)
    clear_out[q] = float4(through / total, own.a);
}
