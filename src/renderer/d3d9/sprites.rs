//! Screen primitives use a common pair of triangles. Their six corners
//! are addressed independently so indexed seams and gradients are preserved.
use super::super::scene::Bounds;
use super::{Assets, Channels, Indices, Mesh, Position, Skinning, Stream, Vertex, invalid};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D9::*;
use windows::core::Result;

pub(in super::super) struct Quad {
    pub bounds: Bounds,
    pub rows: [[f32; 4]; 18],
    pub uv1: bool,
}

impl Quad {
    pub(in super::super) fn template(assets: &Assets) -> Result<Mesh> {
        let vertices = [0., 1., 2., 3., 4., 5.].map(|id| Vertex {
            position: [id, 0., 0.],
            ..Default::default()
        });
        assets.mesh(&vertices, &[0, 1, 2, 3, 4, 5])
    }
}

impl Stream<'_> {
    pub(in super::super) fn quad(&self, fields: Channels, template: &Mesh) -> Result<Mesh> {
        let layout = self.layout(Some(fields), Skinning::Cpu)?;
        if !matches!(layout.position, Position::Screen(_)) || fields.specular.is_some() {
            return Err(invalid("invalid screen quad"));
        }
        let order = match self.primitive {
            D3DPT_TRIANGLELIST => [0, 1, 2, 3, 4, 5],
            D3DPT_TRIANGLESTRIP => [0, 1, 2, 2, 1, 3],
            D3DPT_TRIANGLEFAN => [0, 1, 2, 0, 2, 3],
            _ => return Err(invalid("unknown screen topology")),
        };
        let mut vertices = [Vertex::default(); 6];
        let mut rows = [[0.; 4]; 18];
        for (i, index) in order.into_iter().enumerate() {
            let at = match self.indices {
                Indices::Sequential => Some(index),
                Indices::Short(v) => v.get(index).map(|&n| n as usize),
                Indices::Long(v) => v.get(index).map(|&n| n as usize),
            }
            .filter(|&n| n < self.vertices.len() / self.stride)
            .ok_or_else(|| invalid("missing screen vertex"))?;
            let start = at * self.stride;
            let (v, aux, _) = layout
                .unpack(&self.vertices[start..start + self.stride], &[], &[])
                .ok_or_else(|| invalid("bad screen vertex"))?;
            if !aux.uv1.iter().all(|n| n.is_finite()) {
                return Err(invalid("invalid secondary screen coordinates"));
            }
            vertices[i] = v;
            rows[i * 3] = [v.position[0], v.position[1], v.position[2], v.rhw];
            rows[i * 3 + 1] = [v.uv[0], v.uv[1], aux.uv1[0], aux.uv1[1]];
            rows[i * 3 + 2] = v.rgba.map(|c| f32::from(c) * (1. / 255.));
        }
        let bounds =
            Bounds::from_vertices(&vertices).ok_or_else(|| invalid("invalid screen corner"))?;
        Ok(Mesh(
            template.0.clone(),
            Some(Arc::new(Quad {
                bounds,
                rows,
                uv1: fields.uv1.is_some(),
            })),
        ))
    }
}

#[test]
fn screen_instances_cull_by_original_bounds_and_validate_corners() {
    use crate::{
        executor::Executor,
        renderer::{Draw, Driver, Frame, Renderer},
    };
    let mut gpu = Renderer::new(Driver::Warp, 16, 8).unwrap();
    let pool = Executor::new(0).unwrap();
    let template = Quad::template(&gpu.assets()).unwrap();
    let decode = |start: f32, color: u32, order: &[u16], rhw: f32| {
        let data: Vec<_> = [[0., 0.], [8., 0.], [8., 8.], [0., 8.]]
            .into_iter()
            .flat_map(|[x, y]: [f32; 2]| {
                [
                    (start + x - 0.5).to_bits(),
                    (y - 0.5).to_bits(),
                    0.25f32.to_bits(),
                    rhw.to_bits(),
                    color,
                ]
            })
            .flat_map(u32::to_le_bytes)
            .collect();
        let stream = Stream {
            vertices: &data,
            fvf: D3DFVF_XYZRHW | D3DFVF_DIFFUSE,
            stride: 20,
            primitive: D3DPT_TRIANGLEFAN,
            extent: [16, 8],
            indices: Indices::Short(order),
            palette: &[],
        };
        let fields = stream.layout(None, Skinning::Cpu)?.fields;
        stream.quad(fields, &template)
    };
    let ids = [0, 1, 2, 3];
    assert!(decode(0., 0, &ids[..3], 1.).is_err());
    assert!(decode(0., 0, &[0, 1, 2, 4], 1.).is_err());
    assert!(decode(0., 0, &ids, 0.).is_err());
    assert!(decode(f32::NAN, 0, &ids, 1.).is_err());
    let mut frame = Frame::default();
    for (x, color) in [(0., 0xff781234), (18., 0xffffffff), (8., 0xff213459)] {
        frame
            .draws
            .push(Draw::new(decode(x, color, &ids, 1.).unwrap()));
    }
    let stats = gpu.draw(&frame, &pool).unwrap();
    assert_eq!((stats.culled, stats.instances, stats.draws), (1, 2, 1));
    for row in gpu.pixels().unwrap().chunks_exact(16) {
        assert_eq!(row[..8], [[120, 18, 52, 255]; 8]);
        assert_eq!(row[8..], [[33, 52, 89, 255]; 8]);
    }
}
