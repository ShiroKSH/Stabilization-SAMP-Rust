//! Structured repeats. The decoder accepts bounded counts only. No jump
//! targets or expressions from the token stream are emitted verbatim.
use super::*;

const LEVELS: usize = 4;
const MAX_STEPS: usize = 2048;

#[derive(Clone, Copy)]
enum Count {
    Fixed(u8),
    Uniform(usize),
}

pub(super) struct Block {
    pub(super) branches: usize,
    end: D3DSHADER_INSTRUCTION_OPCODE_TYPE,
    count: Count,
    start: usize,
    before: (u8, [u8; 6]),
    early_exit: bool,
}

pub(super) struct Span {
    depth: usize,
    cost: usize,
    count: Count,
}

impl Stage {
    // Closing a loop records its span after all nested spans. Count the
    // extra iterations from the inside out. Charge at least one iteration,
    // even for zero counts, and both sides of any conditional.
    pub(in super::super) fn within_budget(&self, counts: &[u8; 16]) -> bool {
        let mut extra = [0; LEVELS + 1];
        for span in &self.repeats {
            let count = match span.count {
                Count::Fixed(n) => n,
                Count::Uniform(i) => counts[i],
            };
            let nested = std::mem::take(&mut extra[span.depth + 1]);
            extra[span.depth] +=
                nested + (span.cost + nested) * usize::from(count.saturating_sub(1));
            if extra[span.depth] + self.instructions > MAX_STEPS {
                return false;
            }
        }
        true
    }
}

impl Writer {
    fn open_loop(&mut self, operand: u32, end: D3DSHADER_INSTRUCTION_OPCODE_TYPE) -> Option<()> {
        let (D3DSPR_CONSTINT, index) = register(operand)? else {
            return None;
        };
        let depth = self.loops.len();
        if depth >= LEVELS
            || operand & D3DSP_SRCMOD_MASK != 0
            || !matches!(swizzle(operand).as_str(), "xyzw" | "xxxx")
        {
            return None;
        }
        let (count, limit) = if let Some(n) = *self.counts.get(index)? {
            (Count::Fixed(n), format!("{n}u"))
        } else {
            let ids = &mut self.stage.integers;
            let row = ids
                .iter()
                .position(|&n| n == index as u32)
                .unwrap_or_else(|| {
                    ids.push(index as u32);
                    ids.len() - 1
                });
            let (table, base) = if self.kind == Kind::Vertex {
                ("parameters", "v.material.x")
            } else {
                ("coefficients", "p.stage.y")
            };
            let limit = format!("min((uint){table}[{base}+intOffset+{row}u].x,255u)");
            (Count::Uniform(row), limit)
        };
        self.started = true;
        self.loops.push(Block {
            branches: self.branches.len(),
            end,
            count,
            start: self.stage.instructions,
            before: (self.written, self.stage.outputs),
            early_exit: false,
        });
        writeln!(
            self.stage.body,
            "[loop] for (uint j{depth}=0u;j{depth}<{limit};++j{depth}) {{"
        )
        .ok()
    }

    pub(super) fn repeat(
        &mut self,
        op: D3DSHADER_INSTRUCTION_OPCODE_TYPE,
        control: u32,
        args: &[u32],
    ) -> Option<()> {
        if self.stage.version < 2 {
            return None;
        }
        match (op, args) {
            (D3DSIO_DEFI, &[dst, x, _, _, _]) => {
                let (D3DSPR_CONSTINT, i) = register(dst)? else {
                    return None;
                };
                if self.started
                    || dst & 0x0fff_0000 != D3DSP_WRITEMASK_ALL
                    || self
                        .counts
                        .get_mut(i)?
                        .replace(u8::try_from(x).ok()?)
                        .is_some()
                {
                    return None;
                }
                Some(())
            }
            (D3DSIO_REP, &[count]) => self.open_loop(count, D3DSIO_ENDREP),
            (D3DSIO_LOOP, &[counter, count]) => {
                // Register-relative reads of aL are rejected by the source
                // decoder. Without them only the trip count affects the result.
                if (self.kind != Kind::Vertex && self.stage.version < 3)
                    || register(counter)? != (D3DSPR_LOOP, 0)
                    || counter & D3DSP_SRCMOD_MASK != 0
                {
                    return None;
                }
                self.open_loop(count, D3DSIO_ENDLOOP)
            }
            (D3DSIO_BREAK, []) => {
                self.loops.last_mut()?.early_exit = true;
                self.stage.body.push_str("break;\n");
                Some(())
            }
            (D3DSIO_BREAKC, &[a, b]) => {
                self.loops.last_mut()?.early_exit = true;
                let test = self.compare(control, a, b)?;
                writeln!(self.stage.body, "if ({test}) break;").ok()
            }
            (D3DSIO_ENDLOOP | D3DSIO_ENDREP, []) => {
                let block = self.loops.pop()?;
                if block.end != op || block.branches != self.branches.len() {
                    return None;
                }
                if block.early_exit || !matches!(block.count, Count::Fixed(1..)) {
                    (self.written, self.stage.outputs) = block.before;
                }
                self.stage.repeats.push(Span {
                    depth: self.loops.len(),
                    cost: self.stage.instructions - block.start,
                    count: block.count,
                });
                self.stage.body.push_str("}\n");
                Some(())
            }
            _ => None,
        }
    }
}
