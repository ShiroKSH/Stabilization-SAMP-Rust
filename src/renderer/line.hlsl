// Expand in homogeneous clip space to preserve perspective interpolation
// and produce a single-pixel strip on multisampled render targets.
cbuffer LineView : register(b0) { float4 viewport; };

struct LinePixel {
    Pixel pixel;
    nointerpolation float4 plane : LINEPLANE;
};

[maxvertexcount(4)]
void lineStrip(line Pixel edge[2], inout TriangleStream<LinePixel> stream) {
    float4 a = edge[0].position;
    float4 b = edge[1].position;
    float2 delta = (b.xy*a.w - a.xy*b.w)*viewport.xy;
    float length2 = dot(delta, delta);
    if (length2 <= 0 || max(a.w,b.w) <= 0) return;
    float2 normal = float2(-delta.y,delta.x)*rsqrt(length2);
    // Pad the side edges past the rasterizer's subpixel rounding. Evaluate
    // the exact half-pixel distance at each covered sample in lineSurface.
    float2 halfWidth = normal * (1.0 + 1.0/64.0) / viewport.xy;
    float4 anchor = a.w >= b.w ? a : b;
    float2 screen = float2(1,-1);
    float2 start = viewport.zw + (anchor.xy/anchor.w * screen + 1) * (0.5*viewport.xy);
    LinePixel p;
    p.plane = float4(normal * screen,start);
    [unroll]
    for (uint i = 0; i < 2; ++i) {
        p.pixel = edge[i];
        float2 offset = halfWidth * p.pixel.position.w;
        p.pixel.position.xy = edge[i].position.xy - offset;
        stream.Append(p);
        p.pixel.position.xy = edge[i].position.xy + offset;
        stream.Append(p);
    }
}

float4 lineSurface(LinePixel p, uint covered : SV_Coverage,
                   out uint mask : SV_Coverage) : SV_Target {
    float2 center = p.pixel.position.xy - p.plane.zw;
    mask = 0;
    [loop]
    for (uint i = 0; i < GetRenderTargetSampleCount(); ++i) {
        float2 location = center + GetRenderTargetSamplePosition(i);
        if (abs(dot(location,p.plane.xy)) <= 0.5) mask |= 1u << i;
    }
    mask &= covered;
    return surface(p.pixel);
}
