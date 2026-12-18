Texture2D<float> depth4 : register(t0);
Texture2D<float> depth16 : register(t1);
Texture2D<float> depth64 : register(t2);
Texture2D<float> depth256 : register(t3);
Buffer<uint> records : register(t4);
Buffer<uint4> tiles : register(t5);
RWBuffer<uint> masks : register(u0);
RWBuffer<uint> survivors : register(u1);
RWBuffer<uint> arguments : register(u2);

float4 row(uint at) {
    return asfloat(uint4(records[at], records[at+1], records[at+2], records[at+3]));
}

bool hidden(uint index, float3 low, float3 high, uint2 size) {
    uint at = index * INSTANCE_WORDS;
    float4 a = row(at), b = row(at + 4), c = row(at + 8), offset = row(at + 12);
    float3 extent = max(abs(low), abs(high));
    // Include transform and perspective error, especially for large world
    // coordinates that almost cancel the camera's translation.
    float4 bound = extent.x * abs(a) + extent.y * abs(b) + extent.z * abs(c) + abs(offset);
    float4 error = (bound + 1) * 0.000004;
    float2 lower = 1, upper = -1;
    float nearest = 1;
    [unroll]
    for (uint corner = 0; corner < 8; ++corner) {
        float3 v = float3(corner & 1 ? high.x : low.x, corner & 2 ? high.y : low.y,
                          corner & 4 ? high.z : low.z);
        float4 clip = v.x * a + v.y * b + v.z * c + offset;
        if (clip.w <= error.w || clip.z <= error.z || !all(isfinite(clip))) return false;
        float3 ndc = clip.xyz / clip.w;
        float3 margin = (error.xyz + abs(ndc) * error.w) / (clip.w - error.w);
        if (!all(isfinite(ndc)) || !all(isfinite(margin))) return false;
        float2 p = ndc.xy * float2(1, -1);
        lower = min(lower, p - margin.xy);
        upper = max(upper, p + margin.xy);
        nearest = min(nearest, ndc.z - margin.z);
    }
    float2 first = clamp((lower * 0.5 + 0.5) * size - 1.5, 0, size - 1);
    float2 last = clamp((upper * 0.5 + 0.5) * size + 1.5, 0, size - 1);
    float diameter = max(last.x-first.x, last.y-first.y);
    if (diameter > 1536 || nearest <= 0) return false;
    uint shift = diameter <= 24 ? 2 : (diameter <= 96 ? 4 : (diameter <= 384 ? 6 : 8));
    uint2 begin = uint2(first) >> shift, end = uint2(last) >> shift;
    for (uint y = begin.y; y <= end.y; ++y) {
        for (uint x = begin.x; x <= end.x; ++x) {
            int3 pos = int3(x, y, 0);
            float z;
            if (shift == 2) z = depth4.Load(pos);
            else if (shift == 4) z = depth16.Load(pos);
            else if (shift == 6) z = depth64.Load(pos);
            else z = depth256.Load(pos);
            if (!(z + 0.000002 < nearest)) return false;
        }
    }
    return true;
}

groupshared uint keep[2];
[numthreads(64, 1, 1)]
void classify(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint tile = group.x * 3;
    uint4 lo = tiles[tile], hi = tiles[tile+1], info = tiles[tile+2];
    uint2 size = uint2(info.x & 65535, info.x >> 16);
    uint local = (group.x - info.z) * 64 + lane;
    if (lane < 2) keep[lane] = 0;
    GroupMemoryBarrierWithGroupSync();
    if (local < hi.w && !hidden(lo.w + local, asfloat(lo.xyz), asfloat(hi.xyz), size)) {
        InterlockedOr(keep[lane >> 5], 1u << (lane & 31));
    }
    GroupMemoryBarrierWithGroupSync();
    if (lane < 2) masks[2 * group.x + lane] = keep[lane];
}

// Count earlier bits, never rely on the scheduling order of thread groups.
// Equal-depth surfaces and alpha blending retain their submission order.
groupshared uint before;
[numthreads(64, 1, 1)]
void compact(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    uint tile = group.x * 3;
    uint base = tiles[tile].w;
    uint total = tiles[tile+1].w;
    uint4 info = tiles[tile+2];
    uint local = (group.x - info.z) * 64;
    uint word = group.x * 2;
    uint m0 = masks[word], m1 = masks[word + 1];
    if (lane == 0) before = 0;
    GroupMemoryBarrierWithGroupSync();
    uint n = 0;
    for (uint j = info.z * 2 + lane; j < word; j += 64) n += countbits(masks[j]);
    if (n != 0) InterlockedAdd(before, n);
    GroupMemoryBarrierWithGroupSync();
    if (lane == 0 && local + 64 >= total) {
        uint dst = info.y * 5;
        arguments[dst] = info.w;
        arguments[dst + 1] = before + countbits(m0) + countbits(m1);
        arguments[dst + 2] = 0;
        arguments[dst + 3] = 0;
        arguments[dst + 4] = base;
    }
    uint mask = lane < 32 ? m0 : m1;
    uint bit = 1u << (lane & 31);
    if ((mask & bit) == 0 || local + lane >= total) return;
    uint rank = before + (lane < 32 ? 0 : countbits(m0)) + countbits(mask & (bit-1));
    uint src = (base + local + lane) * INSTANCE_WORDS;
    uint outStart = (base + rank) * INSTANCE_WORDS;
    [unroll]
    for (uint k = 0; k < INSTANCE_WORDS; ++k) survivors[outStart + k] = records[src + k];
}
