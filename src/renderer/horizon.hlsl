cbuffer Lens : register(b0) {
    // At a given pixel, view.xy = (pixel * scale + origin) * view.z.
    float2 scale;
    float2 origin;
    float2 depthAB;
    float2 size;
    float radius;
    float strength;
    float focal;
    float padding;
};

#ifdef MULTISAMPLED
Texture2DMS<float> scene : register(t0);
#else
Texture2D<float> scene : register(t0);
#endif

float4 screen(uint id : SV_VertexID) : SV_Position {
    float2 p = float2((id << 1) & 2, id & 2);
    return float4(p * 2 - 1, 0, 1);
}

float sampleDepth(int2 p) {
#ifdef MULTISAMPLED
    return scene.Load(p, 0);
#else
    return scene.Load(int3(p, 0));
#endif
}

float3 positionAt(int2 p, float z) {
    float distanceZ = depthAB.y / min(z - depthAB.x, -1e-7);
    return float3((float2(p) + 0.5) * scale + origin, 1) * distanceZ;
}

float3 nearby(int2 p) {
    int2 q = clamp(p, 0, int2(size) - 1);
    return positionAt(q, sampleDepth(q));
}

// Always use the shorter of the two one-sided differences. A silhouette
// should not contribute a normal pointing towards a different surface.
float3 tangentAt(int2 p, float3 centre, int2 axis) {
    float3 a = centre - nearby(p - axis);
    float3 b = nearby(p + axis) - centre;
    return dot(a, a) <= dot(b, b) ? a : b;
}

static const float2 rays[8] = {
    float2(1,0), float2(0,1), float2(-1,0), float2(0,-1),
    float2(.707107,.707107), float2(-.707107,.707107),
    float2(-.707107,-.707107), float2(.707107,-.707107)
};

float4 shade(float4 pixel : SV_Position) : SV_Target {
    int2 p = int2(pixel.xy);
    float z = sampleDepth(p);
    if (z >= 1) return 1;
    float3 centre = positionAt(p, z);
    float reach = min(48., radius * focal / centre.z);
    if (reach < 1.5) return 1;
#ifdef MULTISAMPLED
    // Do not darken an entire pixel at a mixed-coverage edge.
    uint width, height, samples;
    scene.GetDimensions(width, height, samples);
    for (uint s = 1; s < samples; ++s) {
        float other = scene.Load(p, s);
        if (other >= 1 || abs(positionAt(p, other).z - centre.z) > centre.z * .01) return 1;
    }
#endif
    float3 right = tangentAt(p, centre, int2(1,0));
    float3 down = tangentAt(p, centre, int2(0,1));
    float3 normal = cross(right, down);
    float magnitude = dot(normal, normal);
    if (!(magnitude > 1e-22)) return 1;
    normal *= rsqrt(magnitude);
    if (dot(normal, centre) > 0) normal = -normal;
    float total = 0;
    [loop]
    for (uint i = 0; i < 8; ++i) {
        float horizon = 0;
        [unroll]
        for (int step = 0; step < 5; ++step) {
            float distancePx = 1 + (reach - 1) * (step * step / 16.);
            int2 q = p + int2(round(rays[i] * distancePx));
            if (any(q < 0) || any(q >= int2(size))) continue;
            float sampleZ = sampleDepth(q);
            if (sampleZ >= 1) continue;
            float3 offset = positionAt(q, sampleZ) - centre;
            float squared = max(1e-12, dot(offset, offset));
            float elevation = dot(normal, offset) * rsqrt(squared);
            // Integrate the highest visible elevation on this ray once.
            float fade = saturate(1 - squared / (radius * radius));
            horizon = max(horizon, (elevation - .055) * fade);
        }
        total += horizon;
    }
    float visibility = 1 - saturate(total * (strength / 8.));
    // Both render-target views use UNORM. Only the later resolve uses sRGB.
    return float4(visibility.xxx, 1);
}
