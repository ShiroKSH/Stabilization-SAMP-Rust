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
    uint threshold : THRESHOLD;
    uint4 fogColor : HAZE0;
    uint depthType : HAZE1;
    float2 curve : HAZE2;
    float4 viewZ : HAZE3;
    uint3 material : MATERIAL;
    uint4 normalColor : NORMAL;
    float2 extraUV : TEXCOORD1;
    uint3 layer : MATERIAL1;
    float4 weights : BLENDWEIGHT;
    uint4 joints : BLENDINDICES;
};

struct Pixel {
    float4 position : SV_Position;
    float4 color : COLOR0;
    float4 uv : TEXCOORD0;
    float2 divisor : TEXCOORD1;
    nointerpolation uint threshold : THRESHOLD;
    nointerpolation uint4 fogColor : HAZE0;
    nointerpolation uint depthType : HAZE1;
    nointerpolation float2 curve : HAZE2;
    float fogTerm : HAZE3;
    float3 highlight : COLOR1;
    nointerpolation uint2 stage : MATERIAL;
    nointerpolation uint2 detail : MATERIAL1;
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

// A shared vertex table stores eye transforms, material and lights, and
// optional texture matrices. Each texture matrix occupies three rows.
Buffer<float4> parameters : register(t0);

float3 applyRows(uint base, float4 value) {
    return float3(dot(value, parameters[base]), dot(value, parameters[base + 1]),
                  dot(value, parameters[base + 2]));
}

float4 sourceColor(uint sources, uint channel, float4 primary, float4 secondary, float4 fixedColor) {
    if (sources & channel) return primary;
    if (sources & (channel << 4)) return secondary;
    return fixedColor;
}

float3 unitVector(float3 value) {
    return value * rsqrt(max(dot(value, value), 1e-30));
}

float4 illuminate(Input v, uint base, float4 secondary, out float3 shine) {
    float3 pos = applyRows(base, float4(v.position, 1));
    float3 n = applyRows(base + 3, float4(asfloat(v.normalColor.xyz), 0));
    float4 global = parameters[base + 6];
    float4 ambient = parameters[base + 8];
    float4 emission = parameters[base + 9];
    uint sources = (uint)ambient.a;
    float4 body = sourceColor(sources, 1, v.color, secondary, parameters[base + 7]);
    float3 environment = sourceColor(sources, 2, v.color, secondary, ambient).rgb;
    float3 sum = sourceColor(sources, 4, v.color, secondary, emission).rgb;
    float4 gloss = parameters[base + 10];
    float3 reflectance = sourceColor(sources, 8, v.color, secondary, gloss).rgb;
    float3 viewer = (sources & 512) ? unitVector(-pos) : float3(0, 0, -1);
    shine = 0;
    if (emission.a > 0) {
        n = unitVector(n);
    }
    sum += environment * global.rgb;
    [loop]
    for (uint i = 0; i < (uint)global.a; ++i) {
        uint at = base + 11 + i * 6;
        float4 location = parameters[at];
        float4 axis = parameters[at + 1];
        float4 direct = parameters[at + 2];
        float4 indirect = parameters[at + 3];
        float3 toLight = -axis.xyz;
        float strength = 1;
        if (location.w > 0) {
            float3 delta = location.xyz - pos;
            float d = length(delta);
            if (d > axis.w) continue;
            toLight = delta / max(d, 1e-15);
            float4 falloff = parameters[at + 4];
            strength = rcp(max(dot(falloff.xyz, float3(1, d, d * d)), 1e-15));
            if (location.w > 1) {
                float cosine = dot(-toLight, axis.xyz);
                if (cosine <= indirect.w) continue;
                if (cosine < direct.w) {
                    float fraction = (cosine - indirect.w) / (direct.w - indirect.w);
                    strength *= pow(fraction, falloff.w);
                }
            }
        }
        float lambert = max(0, dot(n, toLight));
        sum += strength * (environment * indirect.rgb + body.rgb * direct.rgb * lambert);
        if ((sources & 256) && lambert > 0) {
            float cosine = max(0, dot(n, unitVector(viewer + toLight)));
            float weight = gloss.w == 0 ? 1 : pow(cosine, gloss.w);
            shine += strength * parameters[at + 5].rgb * weight;
        }
    }
    shine = saturate(shine * reflectance);
    return saturate(float4(sum, body.a));
}

float4 unpackColor(uint rgba) {
    return float4((rgba >> uint4(0, 8, 16, 24)) & 255) / 255.0;
}

Pixel project(Input v) {
    Pixel p;
    p.position = (v.position.x * v.x + v.position.y * v.y + v.position.z * v.z + v.origin) / v.rhw;
    p.color = v.color;
    float4 secondary = unpackColor(v.normalColor.w);
    uint base = v.material.x & 0x3fffffff;
    p.stage = v.material.yz;
    p.highlight = (v.material.x & 0x40000000) ? secondary.rgb : 0;
    if (v.material.x & 0x80000000) p.color = illuminate(v, base, secondary, p.highlight);
    p.color *= v.tint;
    p.uv.xy = (v.layer.z & 1) ? v.extraUV : v.uv;
    p.uv.zw = (v.layer.z & 2) ? v.extraUV : v.uv;
    p.divisor = 1;
    uint row = v.layer.z >> 4;
    if (v.layer.z & 4) {
        float3 mapped = applyRows(row, float4(p.uv.xy, 1, 0));
        p.uv.xy = mapped.xy;
        p.divisor.x = mapped.z;
        row += 3;
    }
    if (v.layer.z & 8) {
        float3 mapped = applyRows(row, float4(p.uv.zw, 1, 0));
        p.uv.zw = mapped.xy;
        p.divisor.y = mapped.z;
    }
    p.detail = v.layer.xy;
    p.threshold = v.threshold;
    p.fogColor = v.fogColor;
    p.depthType = v.depthType;
    p.curve = v.curve;
    // Interpolate the input depth for table fog, or visibility for vertex fog.
    p.fogTerm = v.depthType == 1 ? v.position.z : (v.depthType == 2 ? p.position.w : p.position.z);
    if (v.depthType == 3) {
        p.fogTerm = visibility(v.fogColor.w, v.curve, abs(dot(float4(v.position, 1), v.viewZ)));
    } else if (v.depthType == 5) {
        p.depthType = 3;
        p.fogTerm = visibility(v.fogColor.w, v.curve, length(applyRows(base, float4(v.position, 1))));
    } else if (v.depthType == 6) {
        p.depthType = 3;
        p.fogTerm = secondary.a;
    }
    return p;
}

// The six static vertex positions select corners in the per-frame table.
// Project the original RHW, colour and both UV pairs with the normal stages.
Pixel screenQuad(Input v) {
    uint row = v.material.x + 3 * uint(v.position.x);
    float4 pointData = parameters[row];
    float4 coords = parameters[row + 1];
    v.position = pointData.xyz;
    v.rhw = pointData.w;
    v.uv = coords.xy;
    v.extraUV = coords.zw;
    v.color = parameters[row + 2];
    v.material.x = 0;
    return project(v);
}

// The unlit path can use the lighting offset for its own matrix table.
// The decoder clears the unused lanes and captures each referenced joint.
Pixel animate(Input v) {
    float3 position = 0;
    [unroll]
    for (uint lane = 0; lane < 4; ++lane) {
        uint at = v.material.x + 3 * v.joints[lane];
        position += v.weights[lane] * applyRows(at, float4(v.position, 1));
    }
    v.position = position;
    return project(v);
}

Texture2D<float4> diffuse : register(t0);
SamplerState linearWrap : register(s0);
#ifdef TWO_STAGES
Texture2D<float4> detailMap : register(t1);
SamplerState detailSampler : register(s1);
#endif

float4 operand(uint code, float4 texel, float4 current, float4 factor, float4 vertex) {
    uint source = code & 3;
    float4 value = source == 0 ? current : (source == 1 ? texel : (source == 2 ? factor : vertex));
    if (code & 4) value = 1 - value;
    return (code & 8) ? value.aaaa : value;
}

// Operation numbers correspond to D3DTEXTUREOP. Both selections are
// canonicalized to SELECTARG1 before the draw enters the render queue.
float4 combine(uint code, float4 texel, float4 current, float4 factor, float4 vertex) {
    if (code == 0) return texel * current;
    float4 a = operand(code, texel, current, factor, vertex);
    float4 b = operand(code >> 4, texel, current, factor, vertex);
    uint op = code >> 8;
    if (op == 2) return a;
    if (op == 4) return a * b;
    if (op == 5) return 2 * a * b;
    if (op == 6) return 4 * a * b;
    if (op == 7) return a + b;
    if (op == 8) return a + b - 0.5;
    if (op == 9) return 2 * (a + b - 0.5);
    if (op == 10) return a - b;
    if (op == 11) return a + b * (1 - a);
    float blend = op == 13 ? texel.a : (op == 14 ? factor.a : (op == 16 ? current.a : vertex.a));
    return lerp(b, a, blend);
}

float4 evaluate(uint2 stage, float4 texel, float4 current, float4 vertex) {
    float4 result = texel * current;
    [branch] if (stage.x != 0) {
        float4 factor = unpackColor(stage.y);
        uint rgb = stage.x & 65535, alpha = stage.x >> 16;
        result = combine(rgb, texel, current, factor, vertex);
        if (rgb != alpha) result.a = combine(alpha, texel, current, factor, vertex).a;
    }
    return saturate(result);
}

void testAlpha(uint threshold, float4 albedo) {
    if (threshold > 255) {
        uint reference = threshold & 255;
        uint allowed = (threshold >> 8) - 1;
        float a = saturate(albedo.a);
#ifdef NVIDIA_UNORM
        // The fixed-function test uses the same quantization as the colour
        // target. The low four bits repeat the observed rounding pattern.
        uint value = (uint)(a * 256 - floor(a * 16) / 16 + 7.0 / 16);
#else
        uint value = (uint)round(a * 255);
#endif
        uint result = value < reference ? 1 : (value == reference ? 2 : 4);
        if (!(allowed & result)) discard;
    } else {
        clip(albedo.a - float(threshold) / 255.0);
    }
}

float4 surface(Pixel p) : SV_Target {
    float4 albedo = evaluate(p.stage, diffuse.Sample(linearWrap, p.uv.xy / p.divisor.x), p.color, p.color);
#ifdef TWO_STAGES
    albedo = evaluate(p.detail, detailMap.Sample(detailSampler, p.uv.zw / p.divisor.y), albedo, p.color);
#endif
    albedo.rgb = saturate(albedo.rgb + p.highlight);
    testAlpha(p.threshold, albedo);
    if (p.depthType != 0) {
        float factor = p.fogTerm;
        if (p.depthType != 3) {
            factor = visibility(p.fogColor.w, p.curve, p.fogTerm);
        }
        albedo.rgb = lerp(float3(p.fogColor.rgb) / 255.0, albedo.rgb, saturate(factor));
    }
    return albedo;
}
