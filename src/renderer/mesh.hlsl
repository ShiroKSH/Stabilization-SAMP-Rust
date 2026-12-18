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
};

struct Pixel {
    float4 position : SV_Position;
    float4 color : COLOR0;
    float2 uv : TEXCOORD0;
    nointerpolation float threshold : THRESHOLD;
};

Pixel project(Input v) {
    Pixel p;
    p.position = (v.position.x * v.x + v.position.y * v.y + v.position.z * v.z + v.origin) / v.rhw;
    p.color = v.color * v.tint;
    p.uv = v.uv;
    p.threshold = v.threshold;
    return p;
}

Texture2D<float4> diffuse : register(t0);
SamplerState linearWrap : register(s0);

float4 surface(Pixel p) : SV_Target {
    float4 albedo = diffuse.Sample(linearWrap, p.uv) * p.color;
    clip(albedo.a - p.threshold);
    return albedo;
}
