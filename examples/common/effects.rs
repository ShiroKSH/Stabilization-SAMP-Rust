//! Small independent shader fixtures. The native D3D9 device is the reference.
use super::begin_native;
use std::ptr::{null, null_mut};
use windows::Win32::Graphics::{Direct3D::Fxc::*, Direct3D9::*};
use windows::core::{PCSTR, s};

pub fn compile(source: &str, profile: PCSTR) -> Vec<u32> {
    let (mut output, mut log) = (None, None);
    // SAFETY: fixed sources without include handlers, bytecode copied before release.
    unsafe {
        let result = D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            s!("main"),
            profile,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut output,
            Some(&mut log),
        );
        if let Err(e) = result {
            if let Some(log) = log {
                println!(
                    "{}",
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        log.GetBufferPointer().cast(),
                        log.GetBufferSize()
                    ))
                );
            }
            panic!("fixture compile {e:?}");
        }
        let blob = output.unwrap();
        assert_eq!(blob.GetBufferSize() % 4, 0);
        std::slice::from_raw_parts(
            blob.GetBufferPointer().cast::<u32>(),
            blob.GetBufferSize() / 4,
        )
        .to_vec()
    }
}

const VERTEX: &str = r"
float4 offset : register(c4);
struct Out {
    float4 position:POSITION;
    float4 color:COLOR0;
    float2 uv:TEXCOORD0;
};
Out main(float4 position:POSITION, float4 color:COLOR0, float2 uv:TEXCOORD0) {
    Out v;
    v.position=position+offset;
    v.color=color;
    v.uv=uv;
    return v;
}";
const TWO_COORDINATES: &str = r"
float4 offset : register(c4);
void main(float4 position:POSITION, float4 color:COLOR0, float2 uv:TEXCOORD0,
          out float4 clip:POSITION, out float4 ink:COLOR0,
          out float2 base:TEXCOORD0, out float2 detail:TEXCOORD1) {
    clip=position+offset;
    ink=color;
    base=uv;
    detail=uv.yx;
}";

const PIXEL: &str = r"
sampler2D image:register(s0);
sampler2D layer:register(s1);
float4 tint:register(c3);
float4 main(float4 color:COLOR0, float2 uv:TEXCOORD0):COLOR0 {
    float4 a=tex2D(image,uv);
    float4 b=tex2D(layer,uv.yx);
    float4 mixed=saturate(a*color + b.bgra * float4(0.25,0.5,0.75,0.0));
    return mixed*tint;
}";

const CONDITIONAL_VERTEX: &str = r"
float4 offset : register(c4);
bool flip : register(b3);
void main(float4 position:POSITION, float4 color:COLOR0, float2 uv:TEXCOORD0,
          out float4 clip:POSITION, out float4 ink:COLOR0, out float2 tex:TEXCOORD0) {
    clip=position+offset;
    ink=color;
    [branch] if(flip) tex=uv.yx;
    else tex=uv;
}";

const CONDITIONAL_PIXEL: &str = r"
sampler2D image:register(s0);
float4 tint:register(c3);
bool recolor:register(b2);
float4 main(float4 color:COLOR0, float2 uv:TEXCOORD0):COLOR0 {
    float4 value=tex2D(image, uv);
    [branch] if(recolor) {
        [branch] if(uv.x > uv.y) value=value.bgra;
        else value=value.grba;
    }
    return value * color * tint;
}";

fn texture(d: &IDirect3DDevice9, shift: u32) -> IDirect3DTexture9 {
    // SAFETY: all writes stay inside a locked 4x4 managed surface.
    unsafe {
        let mut out = None;
        d.CreateTexture(
            4,
            4,
            1,
            0,
            D3DFMT_A8R8G8B8,
            D3DPOOL_MANAGED,
            &mut out,
            null_mut(),
        )
        .unwrap();
        let image = out.unwrap();
        let mut lock = D3DLOCKED_RECT::default();
        image.LockRect(0, &mut lock, null(), 0).unwrap();
        assert!(lock.Pitch >= 16 && !lock.pBits.is_null());
        for i in 0..16usize {
            let rgba = 0xff000000 | (((1 + i as u32) * 12) << shift);
            lock.pBits
                .byte_add((i / 4) * lock.Pitch as usize + (i % 4) * 4)
                .cast::<u32>()
                .write_unaligned(rgba);
        }
        image.UnlockRect(0).unwrap();
        image
    }
}

pub struct Effect {
    vertex: Option<IDirect3DVertexShader9>,
    matrix: bool,
    conditional: bool,
    generated_uv: bool,
    pub max_repeats: Option<u8>,
    pixel: Option<IDirect3DPixelShader9>,
    images: [IDirect3DTexture9; 2],
}
impl Effect {
    /// 0 uses fixed vertices and ps_2_0. 2 and 3 use matching shader pairs.
    /// 11 through 14 use the original fixed-length pixel instruction format.
    /// 101 and 102 leave texture operations on the fixed pixel path.
    /// 103 also computes TEXCOORD1 from the only UV pair in the mesh.
    pub fn new(device: &IDirect3DDevice9, version: u32) -> Self {
        if version == 34 {
            return Self::repeating(device);
        }
        if version == 103 {
            let words = compile(TWO_COORDINATES, s!("vs_2_0"));
            return Self {
                vertex: Some(unsafe { device.CreateVertexShader(words.as_ptr()).unwrap() }),
                matrix: false,
                conditional: false,
                generated_uv: true,
                max_repeats: None,
                pixel: None,
                images: [texture(device, 16), texture(device, 8)],
            };
        }
        if matches!(version, 101 | 102) {
            let mut effect = Self::new(device, version - 100);
            effect.pixel = None;
            return effect;
        }
        if version == 1 {
            // vs_1_1, dcl position/colour/UV, m4x4 oPos,v0,c4, pass colour and UV.
            let words = [
                0xfffe_0101,
                31,
                0x8000_0000,
                0x900f_0000,
                31,
                0x8000_000a,
                0x900f_0001,
                31,
                0x8000_0005,
                0x900f_0002,
                20,
                0xc00f_0000,
                0x90e4_0000,
                0xa0e4_0004,
                1,
                0xd00f_0000,
                0x90e4_0001,
                1,
                0xe003_0000,
                0x90e4_0002,
                0xffff,
            ];
            let mut effect = Self::new(device, 11);
            effect.vertex = Some(unsafe { device.CreateVertexShader(words.as_ptr()).unwrap() });
            effect.matrix = true;
            return effect;
        }
        if (11..=14).contains(&version) {
            // Sample stage zero, multiply by diffuse, then by c3. All arrays
            // contain one complete instruction stream ending in D3DSIO_END.
            let mut words = vec![0xffff_0100 + (version - 10), 0x42];
            if version == 14 {
                words.extend([
                    0x800f_0000,
                    0xb0e4_0000,
                    5,
                    0x800f_0000,
                    0x80e4_0000,
                    0x90e4_0000,
                ]);
            } else {
                words.extend([0xb00f_0000, 5, 0x800f_0000, 0xb0e4_0000, 0x90e4_0000]);
            }
            words.extend([5, 0x800f_0000, 0x80e4_0000, 0xa0e4_0003, 0xffff]);
            return Self {
                vertex: None,
                matrix: false,
                conditional: false,
                generated_uv: false,
                max_repeats: None,
                pixel: Some(unsafe { device.CreatePixelShader(words.as_ptr()).unwrap() }),
                images: [texture(device, 16), texture(device, 8)],
            };
        }
        let conditional = version == 33;
        let v = (version != 0).then(|| {
            compile(
                if conditional {
                    CONDITIONAL_VERTEX
                } else {
                    VERTEX
                },
                if version == 3 || conditional {
                    s!("vs_3_0")
                } else {
                    s!("vs_2_0")
                },
            )
        });
        let p = compile(
            if conditional {
                CONDITIONAL_PIXEL
            } else {
                PIXEL
            },
            if version == 3 || conditional {
                s!("ps_3_0")
            } else {
                s!("ps_2_0")
            },
        );
        // SAFETY: both arrays are full, END-terminated D3DCompile products.
        unsafe {
            Self {
                vertex: v.map(|v| device.CreateVertexShader(v.as_ptr()).unwrap()),
                matrix: false,
                conditional,
                generated_uv: false,
                max_repeats: None,
                pixel: Some(device.CreatePixelShader(p.as_ptr()).unwrap()),
                images: [texture(device, 16), texture(device, 8)],
            }
        }
    }

    pub fn draw(&self, d: &IDirect3DDevice9, reverse: bool) {
        begin_native(d);
        // SAFETY: triangle fans use packed fields matching each FVF.
        unsafe {
            for (i, image) in self.images.iter().enumerate() {
                d.SetTexture(i as u32, image).unwrap();
            }
            d.SetVertexShader(self.vertex.as_ref()).unwrap();
            d.SetPixelShader(self.pixel.as_ref()).unwrap();
            if self.pixel.is_none() {
                let ops = if self.generated_uv {
                    [
                        (D3DTOP_MODULATE, D3DTA_TFACTOR),
                        (D3DTOP_ADD, D3DTA_TEXTURE),
                    ]
                } else {
                    d.SetTexture(1, None).unwrap();
                    [
                        (D3DTOP_MODULATE, D3DTA_DIFFUSE),
                        (D3DTOP_MODULATE, D3DTA_TFACTOR),
                    ]
                };
                for (i, a) in [(0, D3DTA_TEXTURE), (1, D3DTA_CURRENT)] {
                    let (op, b) = ops[i as usize];
                    d.SetTextureStageState(i, D3DTSS_COLOROP, op.0 as u32)
                        .unwrap();
                    d.SetTextureStageState(i, D3DTSS_COLORARG1, a).unwrap();
                    d.SetTextureStageState(i, D3DTSS_COLORARG2, b).unwrap();
                }
                d.SetTextureStageState(1, D3DTSS_ALPHAOP, D3DTOP_SELECTARG1.0 as u32)
                    .unwrap();
                d.SetTextureStageState(1, D3DTSS_ALPHAARG1, D3DTA_CURRENT)
                    .unwrap();
            }
            let programmable = self.vertex.is_some();
            let pos = if programmable {
                D3DFVF_XYZ
            } else {
                D3DFVF_XYZRHW
            };
            d.SetFVF(pos | D3DFVF_DIFFUSE | D3DFVF_TEX1).unwrap();
            for tile in 0..8 {
                let x = tile as f32;
                if let Some(max) = self.max_repeats {
                    let green = if reverse { 7 - tile } else { tile };
                    let blue = if green == 0 {
                        i32::from(max)
                    } else {
                        7 - green
                    };
                    d.SetVertexShaderConstantI(3, [green, 0, 1, 0].as_ptr(), 1)
                        .unwrap();
                    d.SetPixelShaderConstantI(3, [blue, 0, 1, 0].as_ptr(), 1)
                        .unwrap();
                    d.SetPixelShaderConstantI(2, [1, 0, 1, 0].as_ptr(), 1)
                        .unwrap();
                }
                if self.conditional {
                    let flip = windows::core::BOOL::from((tile & 2 != 0) ^ reverse);
                    let recolor = windows::core::BOOL::from((tile & 1 != 0) ^ reverse);
                    d.SetVertexShaderConstantB(3, &flip, 1).unwrap();
                    d.SetPixelShaderConstantB(2, &recolor, 1).unwrap();
                }
                let offset = [x * 0.25 - 5., 0., 0., 0.];
                let tint = [
                    if reverse { 1. - x / 8. } else { (1. + x) / 8. },
                    1.,
                    1.,
                    1.,
                ];
                if self.matrix {
                    let rows = [
                        1., 0., 0., offset[0], 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
                    ];
                    d.SetVertexShaderConstantF(4, rows.as_ptr(), 4).unwrap();
                } else {
                    d.SetVertexShaderConstantF(4, offset.as_ptr(), 1).unwrap();
                }
                if self.pixel.is_none() {
                    d.SetRenderState(
                        D3DRS_TEXTUREFACTOR,
                        0xff00ffff | ((tint[0] * 255.) as u32) << 16,
                    )
                    .unwrap();
                } else {
                    d.SetPixelShaderConstantF(3, tint.as_ptr(), 1).unwrap();
                }
                let mut data = Vec::new();
                for [u, v] in [[0f32, 0f32], [1., 0.], [1., 1.], [0., 1.]] {
                    if programmable {
                        data.extend([
                            (4. + u * 0.25).to_bits(),
                            (1. - 2. * v).to_bits(),
                            0.5f32.to_bits(),
                        ]);
                    } else {
                        data.extend([
                            ((x + u) * 16. - 0.5).to_bits(),
                            (v * 64. - 0.5).to_bits(),
                            0.5f32.to_bits(),
                            1f32.to_bits(),
                        ]);
                    }
                    let color = if self.max_repeats.is_some() {
                        0xffffa500u32
                    } else {
                        0xffffa542
                    };
                    data.extend([color, u.to_bits(), v.to_bits()]);
                }
                d.DrawPrimitiveUP(
                    D3DPT_TRIANGLEFAN,
                    2,
                    data.as_ptr().cast(),
                    if programmable { 24 } else { 28 },
                )
                .unwrap();
            }
            d.SetPixelShader(None).unwrap();
            d.SetVertexShader(None).unwrap();
            d.SetTexture(0, None).unwrap();
            d.SetTexture(1, None).unwrap();
            if self.pixel.is_none() {
                d.SetTextureStageState(1, D3DTSS_COLOROP, D3DTOP_DISABLE.0 as u32)
                    .unwrap();
                d.SetTextureStageState(1, D3DTSS_ALPHAOP, D3DTOP_DISABLE.0 as u32)
                    .unwrap();
                d.SetTextureStageState(0, D3DTSS_COLOROP, D3DTOP_SELECTARG1.0 as u32)
                    .unwrap();
                d.SetTextureStageState(0, D3DTSS_COLORARG1, D3DTA_DIFFUSE)
                    .unwrap();
            }
            d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
            let marker = [[60f32, 24f32], [68., 24.], [68., 40.], [60., 40.]].map(|[x, y]| {
                [
                    (x - 0.5).to_bits(),
                    (y - 0.5).to_bits(),
                    0,
                    1f32.to_bits(),
                    0xff12bcfa,
                ]
            });
            d.DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, marker.as_ptr().cast(), 20)
                .unwrap();
            d.EndScene().unwrap();
        }
    }
}

impl Effect {
    fn repeating(d: &IDirect3DDevice9) -> Self {
        // VS 3.0 adjusts green by i3.x steps and shifts each tile by c4.
        let vs = [
            0xfffe0300,
            0x0200001f,
            0x80000000,
            0x900f0000,
            0x0200001f,
            0x8000000a,
            0x900f0001,
            0x0200001f,
            0x80000000,
            0xe00f0000,
            0x0200001f,
            0x8000000a,
            0xe00f0001,
            0x05000051,
            0xa00f0001,
            0,
            (-0.0625f32).to_bits(),
            0,
            0,
            0x02000001,
            0x800f0000,
            0x90e40001,
            0x01000026,
            0xf0e40003,
            0x03000002,
            0x800f0000,
            0x80e40000,
            0xa0e40001,
            39,
            0x02000001,
            0xe00f0001,
            0x80e40000,
            0x03000002,
            0xe00f0000,
            0x90e40000,
            0xa0e40004,
            0xffff,
        ];
        // PS 3.0 gives i3 its own value. Break at blue >= 0.5. Local
        // DEFI i2 sets four additions per step, overriding the API value.
        let ps = [
            0xffff0300,
            0x0200001f,
            0x8000000a,
            0x900f0000,
            0x05000051,
            0xa00f0000,
            0,
            0,
            0.03125f32.to_bits(),
            0,
            0x05000051,
            0xa00f0001,
            0.5f32.to_bits(),
            0,
            0,
            0,
            0x05000030,
            0xf00f0002,
            4,
            0,
            1,
            0,
            0x02000001,
            0x800f0000,
            0x90e40000,
            0x0200001b,
            0xf0e40800,
            0xf0e40003,
            0x0203002d,
            0x80aa0000,
            0xa0000001,
            0x01000026,
            0xf0e40002,
            0x03000002,
            0x800f0000,
            0x80e40000,
            0xa0e40000,
            39,
            29,
            0x03000005,
            0x800f0800,
            0x80e40000,
            0xa0e40003,
            0xffff,
        ];
        // SAFETY: complete END-terminated programs using the same mesh declaration.
        unsafe {
            Self {
                vertex: Some(d.CreateVertexShader(vs.as_ptr()).unwrap()),
                matrix: false,
                conditional: false,
                generated_uv: false,
                max_repeats: Some(7),
                pixel: Some(d.CreatePixelShader(ps.as_ptr()).unwrap()),
                images: [texture(d, 16), texture(d, 8)],
            }
        }
    }
}

/// Eight independently compiled vertex colours crossed with eight pixel
/// colours. No material is repeated and all draws use the same positions.
pub fn combinations(device: &IDirect3DDevice9, reverse: bool) {
    use windows::Win32::Foundation::RECT;
    let mut vertex = Vec::new();
    let mut pixel = Vec::new();
    for index in 0..8 {
        let v = (index * 4 + 1) as f32 / 32.;
        let vs = compile(
            &format!(
                "void main(float4 p:POSITION, out float4 clip:POSITION, out float4 red:COLOR0) {{
                clip=p; red=float4({v},0,0,1);
            }}"
            ),
            s!("vs_2_0"),
        );
        let ps = compile(
            &format!(
                "float4 main(float4 red:COLOR0):COLOR0 {{ return float4(red.x,{v},0.25,1); }}"
            ),
            s!("ps_2_0"),
        );
        // SAFETY: the compiler returned complete D3D9 programs.
        unsafe {
            vertex.push(device.CreateVertexShader(vs.as_ptr()).unwrap());
            pixel.push(device.CreatePixelShader(ps.as_ptr()).unwrap());
        }
    }
    let corners = [[-1f32, 1f32], [1., 1.], [1., -1.], [-1., -1.]]
        .map(|[x, y]| [x.to_bits(), y.to_bits(), 0.5f32.to_bits(), u32::MAX, 0, 0]);
    begin_native(device);
    // SAFETY: the packed FVF contains three floats, a colour and two floats.
    unsafe {
        device
            .SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE | D3DFVF_TEX1)
            .unwrap();
        device.SetRenderState(D3DRS_SCISSORTESTENABLE, 1).unwrap();
        for row in 0..8 {
            device
                .SetVertexShader(&vertex[if reverse { 7 - row } else { row }])
                .unwrap();
            for col in 0..8 {
                device
                    .SetPixelShader(&pixel[if reverse { 7 - col } else { col }])
                    .unwrap();
                let left = col as i32 * 16;
                let top = row as i32 * 8;
                device
                    .SetScissorRect(&RECT {
                        left,
                        top,
                        right: left + 16,
                        bottom: top + 8,
                    })
                    .unwrap();
                device
                    .DrawPrimitiveUP(D3DPT_TRIANGLEFAN, 2, corners.as_ptr().cast(), 24)
                    .unwrap();
            }
        }
        device.SetRenderState(D3DRS_SCISSORTESTENABLE, 0).unwrap();
        device.SetVertexShader(None).unwrap();
        device.SetPixelShader(None).unwrap();
        device.EndScene().unwrap();
    }
}
