//! Relative constant operands. VS 1.1 uses implicit a0.x. VS 2 and 3
//! carry a separate address token for each indexed source.
use super::*;

const RELATIVE: u32 = D3DSHADER_ADDRMODE_RELATIVE.0 as u32;

impl Writer {
    pub(super) fn operands(&self, src: &[u32]) -> Option<Vec<(u32, Option<u8>)>> {
        let mut words = src.iter().copied();
        let mut operands = Vec::with_capacity(src.len().min(3));
        while let Some(word) = words.next() {
            if operands.len() == 3 {
                return None;
            }
            if word & RELATIVE == 0 {
                operands.push((word, None));
                continue;
            }
            if self.kind != Kind::Vertex || register(word & !RELATIVE)?.0 != D3DSPR_CONST {
                return None;
            }
            let axis = if self.stage.version == 1 {
                0
            } else {
                let address = words.next()?;
                let order = (address & D3DSP_SWIZZLE_MASK) >> D3DSP_SWIZZLE_SHIFT;
                if register(address)? != (D3DSPR_ADDR, 0)
                    || address & D3DSP_SRCMOD_MASK != 0
                    || order != (order & 3) * 0x55
                {
                    return None;
                }
                (order & 3) as u8
            };
            if self.written & (16 << axis) == 0 {
                return None;
            }
            operands.push((word & !RELATIVE, Some(axis)));
        }
        Some(operands)
    }

    pub(super) fn address(
        &mut self,
        op: D3DSHADER_INSTRUCTION_OPCODE_TYPE,
        dst: u32,
        src: &[u32],
    ) -> Option<()> {
        let legacy = self.stage.version == 1;
        if register(dst)? != (D3DSPR_ADDR, 0)
            || mask(dst) == 0
            || dst & 0x0ff0_0000 != 0
            || (legacy && (op != D3DSIO_MOV || mask(dst) != 1))
            || (!legacy && op != D3DSIO_MOVA)
        {
            return None;
        }
        let operands = self.operands(src)?;
        let &[(word, axis)] = operands.as_slice() else {
            return None;
        };
        let source = self.source_at(word, axis)?;
        let fields = components(mask(dst));
        // Limit the conversion before adding an unsigned register index.
        // Values outside the register file still return zero through read9.
        writeln!(
            self.stage.body,
            "addr9.{fields}=(int4(round(clamp({source},-65536.0,65536.0)))).{fields};"
        )
        .ok()?;
        self.written |= mask(dst) << 4;
        Some(())
    }
}
