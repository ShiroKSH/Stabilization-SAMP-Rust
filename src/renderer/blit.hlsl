// Each operation writes a new image. A partial write samples the previous
// version outside the patch, so later readers cannot modify earlier results.
cbuffer Region : register(b0) {
    uint2 origin;
    uint2 extent;
    uint2 outputSize;
    uint bilinear;
    uint opaque;
    uint2 offset;
    uint2 patchSize;
    uint2 whole;
    uint2 fraction;
};
Texture2D<float4> colour : register(t0);
Texture2D<float4> previous : register(t1);
RWTexture2D<unorm float4> result : register(u0);

[numthreads(8, 8, 1)]
void transfer(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= outputSize)) return;
    uint2 local = id.xy - offset;
    if (any(local >= patchSize)) {
        result[id.xy] = previous[id.xy];
        return;
    }
    // At most 4096 destinations per axis. The low part of the 20-bit
    // step fits a uint even after adding the half-pixel offset.
    uint2 base = (2 * local + 1) * whole * 128;
    uint2 subpixel = (local * fraction + (fraction >> 1)) >> 12;
    float2 centre = float2(base + subpixel) / 256.0;
    float4 value;
    if (bilinear) {
        float2 at = clamp(centre - 0.5, 0.0, float2(extent - 1));
        uint2 lo = origin + uint2(at);
        uint2 hi = min(lo + 1, origin + extent - 1);
        float2 w = frac(at);
        float4 upper = lerp(colour[lo], colour[uint2(hi.x, lo.y)], w.x);
        float4 lower = lerp(colour[uint2(lo.x, hi.y)], colour[hi], w.x);
        value = lerp(upper, lower, w.y);
    } else {
        value = colour[origin + min(uint2(centre), extent - 1)];
    }
    if (opaque) value.a = 1.0;
    result[id.xy] = value;
}
