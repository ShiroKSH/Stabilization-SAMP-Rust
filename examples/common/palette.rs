//! One immutable strip with two transform indices and a per-vertex weight.
//! Eight instances have independent constants, changed again on the next pose.
use super::begin_native;
use windows::Win32::Graphics::Direct3D9::*;

const TRANSFORM: &str = r"
float4 tint:register(c4);
float4 rows[8]:register(c8);
float4 joint(float4 v, int n) {
    return float4(dot(v,rows[n]),dot(v,rows[n+1]),dot(v,rows[n+2]),dot(v,rows[n+3]));
}
void main(float4 v:POSITION, float weight:BLENDWEIGHT, float4 indices:BLENDINDICES, float4 ink:COLOR0,
          out float4 clip:POSITION, out float4 color:COLOR0) {
    clip=lerp(joint(v,indices.y),joint(v,indices.x),weight);
    color=ink*tint;
}";

pub fn draw(d: &IDirect3DDevice9, second: bool, mixed: bool) {
    let v = [[4f32, 1.], [4.125, 1.], [4., -1.], [4.125, -1.]].map(|[x, y]| {
        [
            x.to_bits(),
            y.to_bits(),
            0.5f32.to_bits(),
            0.25f32.to_bits(),
            u32::from_le_bytes([0, 4, 0, 0]),
            0xffffffff,
        ]
    });
    begin_native(d);
    // SAFETY: the four vertices are contiguous records. The shader ends at
    // END and each constant pointer covers the requested number of float4s.
    unsafe {
        let code = super::effects::compile(TRANSFORM, windows::core::s!("vs_2_0"));
        let vs = d.CreateVertexShader(code.as_ptr()).unwrap();
        d.SetVertexShader(&vs).unwrap();
        d.SetPixelShader(None).unwrap();
        d.SetFVF(D3DFVF_XYZB2 | D3DFVF_LASTBETA_UBYTE4 | D3DFVF_DIFFUSE)
            .unwrap();
        for tile in 0..8 {
            let tx = tile as f32 * 0.25 - 5. + if second { 0.0625 } else { 0. };
            if mixed && tile % 2 == 1 {
                d.SetVertexShader(None).unwrap();
                d.SetRenderState(D3DRS_VERTEXBLEND, D3DVBF_1WEIGHTS.0 as u32)
                    .unwrap();
                d.SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 1).unwrap();
                for (id, x) in [(0, tx + 0.09375), (4, tx - 0.03125)] {
                    let bone = windows_numerics::Matrix4x4 {
                        M11: 1.,
                        M22: 1.,
                        M33: 1.,
                        M44: 1.,
                        M41: x,
                        ..Default::default()
                    };
                    d.SetTransform(D3DTRANSFORMSTATETYPE(256 + id), &bone)
                        .unwrap();
                }
                d.DrawPrimitiveUP(D3DPT_TRIANGLESTRIP, 2, v.as_ptr().cast(), 24)
                    .unwrap();
                d.SetRenderState(D3DRS_INDEXEDVERTEXBLENDENABLE, 0).unwrap();
                d.SetRenderState(D3DRS_VERTEXBLEND, 0).unwrap();
                d.SetVertexShader(&vs).unwrap();
                continue;
            }
            let rows = [tx + 0.09375, tx - 0.03125].map(|x| {
                [
                    [1., 0., 0., x],
                    [0., 1., 0., 0.],
                    [0., 0., 1., 0.],
                    [0., 0., 0., 1.],
                ]
            });
            let color = [1., (tile & 1) as f32, f32::from(second), 1.];
            d.SetVertexShaderConstantF(4, color.as_ptr(), 1).unwrap();
            d.SetVertexShaderConstantF(8, rows.as_ptr().cast(), 8)
                .unwrap();
            d.DrawPrimitiveUP(D3DPT_TRIANGLESTRIP, 2, v.as_ptr().cast(), 24)
                .unwrap();
        }
        d.SetVertexShader(None).unwrap();
        d.EndScene().unwrap();
    }
}
