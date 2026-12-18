struct Input {
    float3 position : POSITION;
    float4 color : COLOR0;
    float2 uv : TEXCOORD0;
    float rhw : RHW;
    float4 x : TRANSFORM0;
    float4 y : TRANSFORM1;
    float4 z : TRANSFORM2;
    float4 origin : TRANSFORM3;
    float4 tint : COLOR1;
    float threshold : THRESHOLD;
    uint4 fogColor : HAZE0;
    uint depthType : HAZE1;
    float2 curve : HAZE2;
    float4 viewZ : HAZE3;
};

struct Pixel {
    float4 position : SV_Position;
    float4 color : COLOR0;
    float2 uv : TEXCOORD0;
    nointerpolation float threshold : THRESHOLD;
    nointerpolation uint4 fogColor : HAZE0;
    nointerpolation uint depthType : HAZE1;
    nointerpolation float2 curve : HAZE2;
    float fogTerm : HAZE3;
};

float visibility(uint mode, float2 curve, float depth) {
    if (mode == 1) {
        // The linear ramp can cross either boundary within a triangle.
        // Clamp after interpolation to keep both transition distances.
        return (curve.y - depth) / (curve.y - curve.x);
    }
    float t = abs(depth) * curve.x;
    return exp(mode == 2 ? -t : -t * t);
}

Pixel project(Input v) {
    Pixel p;
    p.position = (v.position.x * v.x + v.position.y * v.y + v.position.z * v.z + v.origin) / v.rhw;
    p.color = v.color * v.tint;
    p.uv = v.uv;
    p.threshold = v.threshold;
    p.fogColor = v.fogColor;
    p.depthType = v.depthType;
    p.curve = v.curve;
    // Interpolate the input depth for table fog, or visibility for vertex fog.
    p.fogTerm = v.depthType == 1 ? v.position.z : (v.depthType == 2 ? p.position.w : p.position.z);
    if (v.depthType == 3) {
        p.fogTerm = visibility(v.fogColor.w, v.curve, abs(dot(float4(v.position, 1), v.viewZ)));
    }
    return p;
}

Texture2D<float4> diffuse : register(t0);
SamplerState linearWrap : register(s0);

float4 surface(Pixel p) : SV_Target {
    float4 albedo = diffuse.Sample(linearWrap, p.uv) * p.color;
    clip(albedo.a - p.threshold);
    if (p.depthType != 0) {
        float factor = p.fogTerm;
        if (p.depthType != 3) {
            factor = visibility(p.fogColor.w, p.curve, p.fogTerm);
        }
        albedo.rgb = lerp(float3(p.fogColor.rgb) / 255.0, albedo.rgb, saturate(factor));
    }
    return albedo;
}
