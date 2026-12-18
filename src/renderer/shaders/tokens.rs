//! Decode immutable D3D9 token streams. Only fixed templates, register indices
//! and numeric literals reach HLSL. Comment payloads never enter the source.
mod flow;
mod loops;
mod palette;
use std::fmt::Write;
use windows::Win32::Graphics::Direct3D9::*;
use windows::Win32::Graphics::Direct3D9::{
    D3DSIO_M3x2 as M3X2, D3DSIO_M3x3 as M3X3, D3DSIO_M3x4 as M3X4, D3DSIO_M4x3 as M4X3,
    D3DSIO_M4x4 as M4X4,
};

pub(super) const MAX_WORDS: usize = 4096;
const MAX_INSTRUCTIONS: usize = 128;
const DEPTH: u8 = 1 << 4;
const POSITION: usize = 0;
const NORMAL: usize = 1;
const COLOR: usize = 2;
const UV: usize = 4;
const WEIGHTS: usize = 6;
const INDICES: usize = 7;
const FIELDS: [&str; 6] = ["position", "normal", "c0", "c1", "uv0", "uv1"];

#[derive(Default)]
pub(super) struct Stage {
    pub body: String,
    pub constants: Vec<u32>,
    pub relative: bool,
    pub overrides: Vec<(usize, [f32; 4])>,
    pub booleans: Vec<u32>,
    pub integers: Vec<u32>,
    repeats: Vec<loops::Span>,
    instructions: usize,
    pub inputs: [u8; 8],
    pub outputs: [u8; 6],
    pub samplers: u8,
    pub writes_depth: bool,
    pub version: u8,
}

impl Stage {
    pub fn float_rows(&self) -> usize {
        if self.relative {
            256
        } else {
            self.constants.len()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Vertex,
    Pixel,
    FixedPixel,
}

struct Writer {
    kind: Kind,
    stage: Stage,
    declarations: [Option<usize>; 16],
    targets: [Option<usize>; 12],
    defined: [bool; 256],
    literals: [Option<bool>; 16],
    counts: [Option<u8>; 16],
    loops: Vec<loops::Block>,
    branches: Vec<flow::Branch>,
    declared_samplers: u8,
    written: u8,
    started: bool,
}

fn register(word: u32) -> Option<(D3DSHADER_PARAM_REGISTER_TYPE, usize)> {
    if word & 0x8000_e000 != 0x8000_0000 {
        return None;
    }
    let kind = ((word & D3DSP_REGTYPE_MASK) >> D3DSP_REGTYPE_SHIFT)
        | ((word & D3DSP_REGTYPE_MASK2) >> D3DSP_REGTYPE_SHIFT2);
    Some((
        D3DSHADER_PARAM_REGISTER_TYPE(kind as i32),
        (word & D3DSP_REGNUM_MASK) as usize,
    ))
}

fn semantic(token: u32) -> Option<usize> {
    if token & !(D3DSP_DCL_USAGE_MASK | D3DSP_DCL_USAGEINDEX_MASK) != 0x8000_0000 {
        return None;
    }
    let usage = D3DDECLUSAGE((token & D3DSP_DCL_USAGE_MASK) as i32);
    let index = ((token & D3DSP_DCL_USAGEINDEX_MASK) >> D3DSP_DCL_USAGEINDEX_SHIFT) as usize;
    match (usage, index) {
        (D3DDECLUSAGE_POSITION, 0) => Some(POSITION),
        (D3DDECLUSAGE_NORMAL, 0) => Some(NORMAL),
        (D3DDECLUSAGE_COLOR, 0..=1) => Some(COLOR + index),
        (D3DDECLUSAGE_TEXCOORD, 0..=1) => Some(UV + index),
        (D3DDECLUSAGE_BLENDWEIGHT, 0) => Some(WEIGHTS),
        (D3DDECLUSAGE_BLENDINDICES, 0) => Some(INDICES),
        _ => None,
    }
}

fn mask(word: u32) -> u8 {
    ((word & D3DSP_WRITEMASK_ALL) >> 16) as u8
}

fn swizzle(word: u32) -> String {
    let order = (word & D3DSP_SWIZZLE_MASK) >> D3DSP_SWIZZLE_SHIFT;
    (0..4)
        .map(|i| b"xyzw"[((order >> (2 * i)) & 3) as usize] as char)
        .collect()
}

fn components(bits: u8) -> String {
    "xyzw"
        .chars()
        .enumerate()
        .filter_map(|(i, c)| (bits & (1 << i) != 0).then_some(c))
        .collect()
}

impl Writer {
    fn declare(&mut self, usage: u32, dst: u32) -> Option<()> {
        if self.started || mask(dst) == 0 || dst & 0x0fd0_0000 != 0 {
            return None;
        }
        let (kind, n) = register(dst)?;
        if kind == D3DSPR_SAMPLER {
            if self.kind == Kind::Vertex || n > 1 || usage != (0x8000_0000 | D3DSTT_2D.0 as u32) {
                return None;
            }
            self.declared_samplers |= 1 << n;
            return Some(());
        }
        let sm2 = self.stage.version == 2;
        if self.kind == Kind::Vertex && kind == D3DSPR_OUTPUT && self.stage.version == 3 {
            let field = semantic(usage)?;
            if field == NORMAL
                || field >= FIELDS.len()
                || self.targets.get_mut(n)?.replace(field).is_some()
            {
                return None;
            }
            return Some(());
        }
        let (slot, field) = if self.kind != Kind::Vertex && sm2 {
            match (kind, n) {
                (D3DSPR_INPUT, 0..=1) => (n, COLOR + n),
                (D3DSPR_TEXTURE, 0..=1) => (n + 2, UV + n),
                _ => return None,
            }
        } else if kind == D3DSPR_INPUT {
            (n, semantic(usage)?)
        } else {
            return None;
        };
        if self.kind != Kind::Vertex && !(COLOR..FIELDS.len()).contains(&field) {
            return None;
        }
        if self.kind == Kind::FixedPixel && field == COLOR + 1 {
            return None;
        }
        if self.declarations.get_mut(slot)?.replace(field).is_some() {
            return None;
        }
        self.stage.inputs[field] |= mask(dst);
        Some(())
    }

    fn constant_limit(&self) -> usize {
        if self.kind == Kind::Vertex {
            256
        } else if self.stage.version == 1 {
            8
        } else if self.stage.version == 2 {
            32
        } else {
            224
        }
    }

    fn define(&mut self, dst: u32, data: &[u32]) -> Option<()> {
        let (kind, n) = register(dst)?;
        if self.started
            || kind != D3DSPR_CONST
            || n >= self.constant_limit()
            || dst & 0x0fff_0000 != D3DSP_WRITEMASK_ALL
            || self.defined[n]
        {
            return None;
        }
        let [a, b, c, d] = data else { return None };
        if !data.iter().all(|v| f32::from_bits(*v).is_finite()) {
            return None;
        }
        self.defined[n] = true;
        if self.kind == Kind::Vertex {
            self.stage
                .overrides
                .push((n, [*a, *b, *c, *d].map(f32::from_bits)));
        }
        writeln!(
            self.stage.body,
            "float4 k{n}=asfloat(uint4({a}u,{b}u,{c}u,{d}u));"
        )
        .ok()
    }

    fn input(&self, n: usize) -> Option<String> {
        let field = (*self.declarations.get(n)?)?;
        let source = match self.kind {
            Kind::Vertex => match field {
                POSITION => "float4(v.position,1)",
                NORMAL => "float4(asfloat(v.normalColor.xyz),1)",
                COLOR => "v.color",
                3 => "unpackColor(v.normalColor.w)",
                UV => "float4(v.uv,0,1)",
                5 => "float4(v.extraUV,0,1)",
                WEIGHTS => "v.weights",
                INDICES => "float4(v.joints)",
                _ => return None,
            },
            Kind::FixedPixel => match field {
                COLOR => "p.color",
                UV => "float4(p.uv.xy,0,1)",
                5 => "float4(p.uv.zw,0,1)",
                _ => return None,
            },
            Kind::Pixel => return Some(format!("p.{}", FIELDS[field])),
        };
        Some(source.into())
    }

    fn source(&mut self, word: u32) -> Option<String> {
        self.source_at(word, None)
    }

    fn source_at(&mut self, word: u32, address: Option<u8>) -> Option<String> {
        let (kind, n) = register(word)?;
        let value = match kind {
            D3DSPR_INPUT if self.kind != Kind::Vertex && self.stage.version == 1 && n == 0 => {
                self.stage.inputs[COLOR] = 15;
                if self.kind == Kind::FixedPixel {
                    "p.color".into()
                } else {
                    "p.c0".into()
                }
            }
            D3DSPR_TEXTURE
                if self.stage.version == 1 && n < 2 && self.stage.samplers & (1 << n) != 0 =>
            {
                format!("t{n}")
            }
            D3DSPR_TEMP if n < 32 => format!("r{n}"),
            D3DSPR_INPUT if self.stage.version == 3 || self.kind == Kind::Vertex || n < 2 => {
                self.input(n)?
            }
            D3DSPR_TEXTURE if self.kind != Kind::Vertex && self.stage.version == 2 && n < 2 => {
                self.input(n + 2)?
            }
            D3DSPR_CONST if n < self.constant_limit() => {
                if let Some(axis) = address {
                    self.stage.relative = true;
                    let channel = b"xyzw"[usize::from(axis)] as char;
                    format!("read9(v.material.x,addr9.{channel}+{n})")
                } else if self.defined[n] {
                    format!("k{n}")
                } else {
                    let constants = &mut self.stage.constants;
                    let k = constants
                        .iter()
                        .position(|&id| id == n as u32)
                        .unwrap_or_else(|| {
                            constants.push(n as u32);
                            constants.len() - 1
                        });
                    if self.kind == Kind::Vertex {
                        format!("vc{n}")
                    } else {
                        format!("coefficients[p.stage.y+{k}u]")
                    }
                }
            }
            _ => return None,
        };
        let v = format!("({value}).{}", swizzle(word));
        Some(
            match D3DSHADER_PARAM_SRCMOD_TYPE((word & D3DSP_SRCMOD_MASK) as i32) {
                D3DSPSM_NONE => v,
                D3DSPSM_NEG => format!("(-{v})"),
                D3DSPSM_ABS => format!("abs({v})"),
                D3DSPSM_ABSNEG => format!("(-abs({v}))"),
                D3DSPSM_COMP if self.stage.version == 1 => format!("(1.0-{v})"),
                D3DSPSM_BIAS if self.stage.version == 1 => format!("({v}-0.5)"),
                D3DSPSM_BIASNEG if self.stage.version == 1 => format!("(0.5-{v})"),
                D3DSPSM_SIGN if self.stage.version == 1 => format!("(2.0*{v}-1.0)"),
                D3DSPSM_SIGNNEG if self.stage.version == 1 => format!("(1.0-2.0*{v})"),
                D3DSPSM_X2 if self.stage.version == 1 => format!("(2.0*{v})"),
                D3DSPSM_X2NEG if self.stage.version == 1 => format!("(-2.0*{v})"),
                _ => return None,
            },
        )
    }

    fn output(&mut self, dst: u32) -> Option<String> {
        let (kind, n) = register(dst)?;
        if kind == D3DSPR_TEMP && n < 32 {
            if self.kind != Kind::Vertex && self.stage.version == 1 && n == 0 {
                self.written |= mask(dst);
            }
            return Some(format!("r{n}"));
        }
        if self.kind != Kind::Vertex {
            if kind != D3DSPR_COLOROUT || n != 0 {
                return None;
            }
            self.written |= mask(dst);
            return Some("result".into());
        }
        let field = if self.stage.version == 3 && kind == D3DSPR_OUTPUT {
            (*self.targets.get(n)?)?
        } else if self.stage.version <= 2 {
            match (kind, n) {
                (D3DSPR_RASTOUT, 0) => POSITION,
                (D3DSPR_ATTROUT, 0..=1) => COLOR + n,
                (D3DSPR_TEXCRDOUT, 0..=1) => UV + n,
                _ => return None,
            }
        } else {
            return None;
        };
        self.stage.outputs[field] |= mask(dst);
        if field == POSITION {
            self.written |= mask(dst);
        }
        Some(format!("result.{}", FIELDS[field]))
    }

    fn sample(&mut self, coordinate: u32, sampler: u32, control: u32, lod: bool) -> Option<String> {
        if self.kind == Kind::Vertex || sampler & D3DSP_SRCMOD_MASK != 0 {
            return None;
        }
        let (D3DSPR_SAMPLER, n) = register(sampler)? else {
            return None;
        };
        if n > 1 || self.declared_samplers & (1 << n) == 0 {
            return None;
        }
        self.stage.samplers |= 1 << n;
        let (tex, filter) = if n == 0 {
            ("diffuse", "linearWrap")
        } else {
            ("detailMap", "detailSampler")
        };
        let uv = self.source(coordinate)?;
        let fetch = match (control, lod) {
            (0, false) => format!("{tex}.Sample({filter},{uv}.xy)"),
            (1, false) => format!("{tex}.Sample({filter},{uv}.xy/{uv}.w)"),
            (2, false) => format!("{tex}.SampleBias({filter},{uv}.xy,{uv}.w)"),
            (0, true) => format!("{tex}.SampleLevel({filter},{uv}.xy,{uv}.w)"),
            _ => return None,
        };
        Some(format!("{fetch}.{}", swizzle(sampler)))
    }

    fn arithmetic(&mut self, op: D3DSHADER_INSTRUCTION_OPCODE_TYPE, src: &[u32]) -> Option<String> {
        let operands = self.operands(src)?;
        if let (M4X4 | M4X3 | M3X4 | M3X3 | M3X2, &[(vector, vaddr), (base, baddr)]) =
            (op, operands.as_slice())
        {
            let (D3DSPR_CONST, n) = register(base)? else {
                return None;
            };
            let width = if matches!(op, M4X4 | M4X3) {
                "xyzw"
            } else {
                "xyz"
            };
            let rows = match op {
                M3X2 => 2,
                M4X3 | M3X3 => 3,
                _ => 4,
            };
            if n + rows > self.constant_limit()
                || swizzle(base) != "xyzw"
                || base & D3DSP_SRCMOD_MASK != 0
            {
                return None;
            }
            let input = self.source_at(vector, vaddr)?;
            let mut fields = Vec::with_capacity(4);
            for i in 0..rows {
                let c = self.source_at(base + i as u32, baddr)?;
                fields.push(format!("dot({input}.{width},{c}.{width})"));
            }
            fields.resize(4, "0.0".into());
            return Some(format!("float4({})", fields.join(",")));
        }
        let args: Vec<_> = operands
            .into_iter()
            .map(|(s, a)| self.source_at(s, a))
            .collect::<Option<_>>()?;
        Some(match (op, args.as_slice()) {
            (D3DSIO_MOV, [a]) => a.clone(),
            (D3DSIO_ABS, [a]) => format!("abs({a})"),
            (D3DSIO_FRC, [a]) => format!("frac({a})"),
            (D3DSIO_RCP, [a]) => format!("(1.0/{a}.x).xxxx"),
            (D3DSIO_RSQ, [a]) => format!("rsqrt(abs({a}.x)).xxxx"),
            (D3DSIO_EXP, [a]) => format!("exp2({a}.x).xxxx"),
            (D3DSIO_LOG, [a]) => format!("log2(abs({a}.x)).xxxx"),
            (D3DSIO_NRM, [a]) => format!("({a}*rsqrt(dot({a}.xyz,{a}.xyz)))"),
            (D3DSIO_DSX, [a]) if self.kind != Kind::Vertex => format!("ddx({a})"),
            (D3DSIO_DSY, [a]) if self.kind != Kind::Vertex => format!("ddy({a})"),
            (D3DSIO_ADD, [a, b]) => format!("({a}+{b})"),
            (D3DSIO_SUB, [a, b]) => format!("({a}-{b})"),
            (D3DSIO_MUL, [a, b]) => format!("({a}*{b})"),
            (D3DSIO_MIN, [a, b]) => format!("min({a},{b})"),
            (D3DSIO_MAX, [a, b]) => format!("max({a},{b})"),
            (D3DSIO_SLT, [a, b]) => format!("(({a}<{b})?1.0:0.0)"),
            (D3DSIO_SGE, [a, b]) => format!("(({a}>={b})?1.0:0.0)"),
            (D3DSIO_POW, [a, b]) => format!("pow(abs({a}.x),{b}.x).xxxx"),
            (D3DSIO_DP3, [a, b]) => format!("dot({a}.xyz,{b}.xyz).xxxx"),
            (D3DSIO_DP4, [a, b]) => format!("dot({a},{b}).xxxx"),
            (D3DSIO_CRS, [a, b]) => format!("float4(cross({a}.xyz,{b}.xyz),0.0)"),
            (D3DSIO_MAD, [a, b, c]) => format!("({a}*{b}+{c})"),
            (D3DSIO_LRP, [a, b, c]) => format!("lerp({c},{b},{a})"),
            (D3DSIO_CMP, [a, b, c]) => format!("(({a}>=0.0)?{b}:{c})"),
            (D3DSIO_DP2ADD, [a, b, c]) => format!("(dot({a}.xy,{b}.xy)+{c}.x).xxxx"),
            _ => return None,
        })
    }

    fn legacy(
        &mut self,
        minor: u32,
        op: D3DSHADER_INSTRUCTION_OPCODE_TYPE,
        tail: &[u32],
    ) -> Option<usize> {
        // Pixel Shader 1 instructions have implicit lengths. In 1.1 to 1.3
        // the texture number is both the coordinate set and destination.
        // In 1.4 the destination temporary selects the sampler instead.
        let count = match op {
            D3DSIO_NOP => 0,
            D3DSIO_DCL | D3DSIO_RCP | D3DSIO_RSQ | D3DSIO_FRC if self.kind == Kind::Vertex => 2,
            M4X4 | M4X3 | M3X4 | M3X3 | M3X2 | D3DSIO_SGE | D3DSIO_SLT | D3DSIO_MIN
            | D3DSIO_MAX
                if self.kind == Kind::Vertex =>
            {
                3
            }
            D3DSIO_TEX if self.kind != Kind::Vertex => {
                let dst = *tail.first()?;
                let (kind, n) = register(dst)?;
                if n > 1 || dst & 0x0fff_0000 != D3DSP_WRITEMASK_ALL {
                    return None;
                }
                let (coord, target, length) = if minor == 4 {
                    if kind != D3DSPR_TEMP {
                        return None;
                    }
                    let src = *tail.get(1)?;
                    let (D3DSPR_TEXTURE, t) = register(src)? else {
                        return None;
                    };
                    if t > 1 || swizzle(src) != "xyzw" || src & D3DSP_SRCMOD_MASK != 0 {
                        return None;
                    }
                    (t, format!("r{n}"), 2)
                } else {
                    if kind != D3DSPR_TEXTURE || self.stage.samplers & (1 << n) != 0 {
                        return None;
                    }
                    (n, format!("float4 t{n}"), 1)
                };
                let (tex, sampler) = if n == 0 {
                    ("diffuse", "linearWrap")
                } else {
                    ("detailMap", "detailSampler")
                };
                let uv = match (self.kind, coord) {
                    (Kind::FixedPixel, 0) => "p.uv.xy",
                    (Kind::FixedPixel, _) => "p.uv.zw",
                    (_, 0) => "p.uv0.xy",
                    _ => "p.uv1.xy",
                };
                self.stage.inputs[UV + coord] = 3;
                self.stage.samplers |= 1 << n;
                self.started = true;
                if minor == 4 && n == 0 {
                    self.written = 15;
                }
                writeln!(self.stage.body, "{target}={tex}.Sample({sampler},{uv});").ok()?;
                return Some(length);
            }
            D3DSIO_MOV => 2,
            D3DSIO_ADD | D3DSIO_SUB | D3DSIO_MUL | D3DSIO_DP3 | D3DSIO_DP4 => 3,
            D3DSIO_MAD | D3DSIO_LRP | D3DSIO_CMP => 4,
            D3DSIO_DEF => 5,
            _ => return None,
        };
        let args = tail.get(..count)?;
        if self.kind != Kind::Vertex && !matches!(op, D3DSIO_DEF | D3DSIO_NOP) {
            let (D3DSPR_TEMP, n) = register(args[0])? else {
                return None;
            };
            if n >= if minor == 4 { 6 } else { 2 } {
                return None;
            }
            for &arg in &args[1..] {
                let (reg, i) = register(arg)?;
                if (minor == 4 && reg == D3DSPR_TEXTURE)
                    || (reg == D3DSPR_TEMP && i >= if minor == 4 { 6 } else { 2 })
                {
                    return None;
                }
            }
        }
        self.instruction(op.0 as u32, args)?;
        Some(count)
    }

    fn instruction(&mut self, token: u32, params: &[u32]) -> Option<()> {
        if token & 0xf000_0000 != 0 {
            return None;
        }
        let op = D3DSHADER_INSTRUCTION_OPCODE_TYPE((token & D3DSI_OPCODE_MASK) as i32);
        let control = (token >> 16) & 255;
        if control != 0 && !matches!(op, D3DSIO_TEX | D3DSIO_IFC | D3DSIO_BREAKC) {
            return None;
        }
        match (op, params) {
            (
                D3DSIO_DEFI | D3DSIO_REP | D3DSIO_ENDREP | D3DSIO_LOOP | D3DSIO_ENDLOOP
                | D3DSIO_BREAK | D3DSIO_BREAKC,
                _,
            ) => return self.repeat(op, control, params),
            (D3DSIO_DEFB | D3DSIO_IF | D3DSIO_IFC | D3DSIO_ELSE | D3DSIO_ENDIF, _) => {
                return self.flow(op, control, params);
            }
            (D3DSIO_DCL, [usage, dst]) => return self.declare(*usage, *dst),
            (D3DSIO_DEF, [dst, data @ ..]) => return self.define(*dst, data),
            (D3DSIO_NOP, []) => return Some(()),
            (D3DSIO_TEXKILL, [dst]) if self.kind != Kind::Vertex => {
                self.started = true;
                let v = self.source((dst & !0x0fff_0000) | 0x00e4_0000)?;
                return writeln!(self.stage.body, "clip({v}.xyz);").ok();
            }
            _ => {}
        }
        self.started = true;
        let (&dst, src) = params.split_first()?;
        if self.kind == Kind::Vertex && register(dst)?.0 == D3DSPR_ADDR {
            return self.address(op, dst, src);
        }
        if let (D3DSPR_DEPTHOUT, index) = register(dst)? {
            if self.kind == Kind::Vertex
                || self.stage.version < 2
                || index != 0
                || dst & 0x0fff_0000 != D3DSP_WRITEMASK_ALL
                || op != D3DSIO_MOV
            {
                return None;
            }
            let &[value] = src else { return None };
            if self.stage.version == 2
                && (self.stage.writes_depth
                    || !self.branches.is_empty()
                    || !self.loops.is_empty()
                    || value & D3DSP_SRCMOD_MASK != 0)
            {
                return None;
            }
            let z = self.scalar(value)?;
            // Track writes through both sides of IF just like color channels.
            self.written |= DEPTH;
            self.stage.writes_depth = true;
            return writeln!(self.stage.body, "depth9=saturate({z});").ok();
        }
        if mask(dst) == 0 || dst & 0x0fc0_0000 != 0 {
            return None;
        }
        let value = match (op, src) {
            (D3DSIO_TEX | D3DSIO_TEXLDL, [coord, sampler]) => {
                self.sample(*coord, *sampler, control, op == D3DSIO_TEXLDL)?
            }
            _ => self.arithmetic(op, src)?,
        };
        let value = if dst & 0x0010_0000 != 0 {
            format!("saturate({value})")
        } else {
            value
        };
        let output = self.output(dst)?;
        let channels = components(mask(dst));
        writeln!(self.stage.body, "{output}.{channels}=({value}).{channels};").ok()
    }
}

fn parse(words: &[u32], kind: Kind) -> Option<Stage> {
    if words.len() > MAX_WORDS {
        return None;
    }
    let (&header, mut stream) = words.split_first()?;
    let tag = if kind == Kind::Vertex {
        0xfffe_0000
    } else {
        0xffff_0000
    };
    let version = match header ^ tag {
        0x0101 => 1,
        0x0102..=0x0104 if kind != Kind::Vertex => 1,
        0x0200 => 2,
        0x0300 if kind != Kind::FixedPixel => 3,
        _ => return None,
    };
    let mut writer = Writer {
        kind,
        stage: Stage {
            version,
            ..Default::default()
        },
        declarations: [None; 16],
        targets: [None; 12],
        defined: [false; 256],
        literals: [None; 16],
        counts: [None; 16],
        loops: Vec::new(),
        branches: Vec::new(),
        declared_samplers: 0,
        written: 0,
        started: false,
    };
    while let Some((&word, tail)) = stream.split_first() {
        if word == D3DSIO_END.0 as u32 {
            if version == 1 && kind != Kind::Vertex {
                writer.stage.body.push_str("result=r0;\n");
            }
            // Vertex stages use the high nibble for a0 initialization.
            let required = if writer.stage.writes_depth {
                15 | DEPTH
            } else {
                15
            };
            return (tail.is_empty()
                && writer.written & required == required
                && writer.branches.is_empty()
                && writer.loops.is_empty()
                && writer.stage.within_budget(&[0; 16]))
            .then_some(writer.stage);
        }
        if word & 0x8000_ffff == D3DSIO_COMMENT.0 as u32 {
            stream = tail.get((word >> 16) as usize..)?;
            continue;
        }
        writer.stage.instructions += 1;
        if writer.stage.instructions > MAX_INSTRUCTIONS {
            return None;
        }
        if version == 1 {
            if word & !D3DSI_OPCODE_MASK != 0 {
                return None;
            }
            let consumed = writer.legacy(
                header & 255,
                D3DSHADER_INSTRUCTION_OPCODE_TYPE(word as i32),
                tail,
            )?;
            stream = tail.get(consumed..)?;
            continue;
        }
        let n = ((word & D3DSI_INSTLENGTH_MASK) >> D3DSI_INSTLENGTH_SHIFT) as usize;
        let (data, rest) = tail.split_at_checked(n)?;
        writer.instruction(word, data)?;
        stream = rest;
    }
    None
}

pub(super) fn translate(
    vs: Option<&[u32]>,
    ps: Option<&[u32]>,
) -> Option<(Option<Stage>, Option<Stage>)> {
    let Some(words) = vs else {
        return Some((None, Some(parse(ps?, Kind::FixedPixel)?)));
    };
    let vertex = parse(words, Kind::Vertex)?;
    let Some(words) = ps else {
        return (vertex.version < 3 && vertex.outputs[COLOR] == 15).then_some((Some(vertex), None));
    };
    let pixel = parse(words, Kind::Pixel)?;
    if vertex.version != pixel.version
        || pixel
            .inputs
            .iter()
            .zip(vertex.outputs)
            .any(|(&used, written)| used != 0 && written == 0)
    {
        return None;
    }
    Some((Some(vertex), Some(pixel)))
}
