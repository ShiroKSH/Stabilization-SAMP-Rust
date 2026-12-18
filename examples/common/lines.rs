use super::begin_native;
use windows::Win32::Graphics::Direct3D9::*;

pub fn draw(d: &IDirect3DDevice9, last: bool) {
    begin_native(d);
    let at = |x: f32, y: f32, color: u32| {
        [
            x.to_bits(),
            y.to_bits(),
            0.5f32.to_bits(),
            1f32.to_bits(),
            color,
        ]
    };
    let lines = [
        [3., 5.],
        [39., 5.],
        [42., 2.],
        [42., 20.],
        [80., 18.],
        [48., 3.],
        [110., 4.],
        [90., 20.],
    ]
    .map(|[x, y]| at(x, y, 0xffff0000));
    let strip = [
        [3., 26.],
        [33., 22.],
        [61., 37.],
        [84., 22.],
        [105., 34.],
        [111., 24.],
    ]
    .map(|[x, y]| at(x, y, 0xff00ff00));
    let marks = [
        [3., 43.],
        [24., 54.],
        [32., 56.],
        [85.25, 43.25],
        [109.75, 50.75],
        [119., 58.],
    ]
    .map(|[x, y]| at(x, y, 0xff0000ff));
    let order = [0u16, 1, 2, 3, 4, 5];
    // SAFETY: all records contain XYZRHW and a color. The six indices
    // describe five connected segments within the owned strip.
    unsafe {
        d.SetFVF(D3DFVF_XYZRHW | D3DFVF_DIFFUSE).unwrap();
        d.SetRenderState(D3DRS_CULLMODE, D3DCULL_CW.0 as u32)
            .unwrap();
        d.SetRenderState(D3DRS_LASTPIXEL, u32::from(last)).unwrap();
        d.SetRenderState(D3DRS_ANTIALIASEDLINEENABLE, 0).unwrap();
        d.SetRenderState(D3DRS_POINTSIZE, 1f32.to_bits()).unwrap();
        d.DrawPrimitiveUP(D3DPT_LINELIST, 4, lines.as_ptr().cast(), 20)
            .unwrap();
        d.DrawIndexedPrimitiveUP(
            D3DPT_LINESTRIP,
            0,
            6,
            5,
            order.as_ptr().cast(),
            D3DFMT_INDEX16,
            strip.as_ptr().cast(),
            20,
        )
        .unwrap();
        d.SetRenderState(D3DRS_CULLMODE, D3DCULL_NONE.0 as u32)
            .unwrap();
        d.DrawPrimitiveUP(D3DPT_POINTLIST, 6, marks.as_ptr().cast(), 20)
            .unwrap();
        super::stencil::rect(d, 126, 128, 0.5, 0xff203040, false);
        d.EndScene().unwrap();
    }
}
