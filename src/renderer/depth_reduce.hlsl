// Conventional LESS_EQUAL depth. A cell can hide geometry only when even
// its most distant covered sample is closer. A hole contributes depth 1.
#ifdef MULTISAMPLED
Texture2DMS<float> sourceDepth : register(t0);
#else
Texture2D<float> sourceDepth : register(t0);
#endif
RWTexture2D<float> result : register(u0);

[numthreads(8, 8, 1)]
void reduce(uint3 id : SV_DispatchThreadID) {
    uint w, h;
#ifdef MULTISAMPLED
    uint samples;
    sourceDepth.GetDimensions(w, h, samples);
#else
    sourceDepth.GetDimensions(w, h);
#endif
    uint2 start = id.xy * 4;
    uint2 end = min(start + 4, uint2(w, h));
    if (start.x >= w || start.y >= h) return;
    float farthest = 0;
    for (uint y = start.y; y < end.y && farthest < 1; ++y) {
        for (uint x = start.x; x < end.x && farthest < 1; ++x) {
#ifdef MULTISAMPLED
            for (uint s = 0; s < samples; ++s) {
                farthest = max(farthest, sourceDepth.Load(int2(x, y), s));
            }
#else
            farthest = max(farthest, sourceDepth.Load(int3(x, y, 0)));
#endif
        }
    }
    result[id.xy] = farthest;
}
