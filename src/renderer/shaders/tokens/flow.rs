//! Structured branches. Keep track of which output
//! components are definitely assigned after either side of a condition.
use super::*;

const LIMIT: usize = 8;
type Coverage = (u8, [u8; 6]);

pub(super) struct Branch {
    before: Coverage,
    then: Option<Coverage>,
}

impl Writer {
    fn boolean(&mut self, word: u32) -> Option<String> {
        let (D3DSPR_CONSTBOOL, register) = register(word)? else {
            return None;
        };
        let invert = match D3DSHADER_PARAM_SRCMOD_TYPE((word & D3DSP_SRCMOD_MASK) as i32) {
            D3DSPSM_NONE => false,
            D3DSPSM_NOT => true,
            _ => return None,
        };
        if let Some(value) = *self.literals.get(register)? {
            return Some((value ^ invert).to_string());
        }
        let indices = &mut self.stage.booleans;
        let row = indices
            .iter()
            .position(|&n| n == register as u32)
            .unwrap_or_else(|| {
                indices.push(register as u32);
                indices.len() - 1
            });
        let (table, base) = if self.kind == Kind::Vertex {
            ("parameters", "v.material.x")
        } else {
            ("coefficients", "p.stage.y")
        };
        let test = if invert { "==" } else { "!=" };
        Some(format!("{table}[{base}+boolOffset+{row}u].x {test} 0.0"))
    }

    pub(super) fn scalar(&mut self, word: u32) -> Option<String> {
        let order = (word & D3DSP_SWIZZLE_MASK) >> D3DSP_SWIZZLE_SHIFT;
        if order != (order & 3) * 0x55 {
            return None;
        }
        Some(format!("({}).x", self.source(word)?))
    }

    pub(super) fn compare(&mut self, control: u32, left: u32, right: u32) -> Option<String> {
        let op = match D3DSHADER_COMPARISON(control as i32) {
            D3DSPC_GT => ">",
            D3DSPC_GE => ">=",
            D3DSPC_EQ => "==",
            D3DSPC_NE => "!=",
            D3DSPC_LT => "<",
            D3DSPC_LE => "<=",
            _ => return None,
        };
        Some(format!(
            "{} {op} {}",
            self.scalar(left)?,
            self.scalar(right)?
        ))
    }

    pub(super) fn flow(
        &mut self,
        op: D3DSHADER_INSTRUCTION_OPCODE_TYPE,
        control: u32,
        params: &[u32],
    ) -> Option<()> {
        if self.stage.version < 2
            || (matches!(op, D3DSIO_ELSE | D3DSIO_ENDIF)
                && self
                    .loops
                    .last()
                    .is_some_and(|block| block.branches == self.branches.len()))
        {
            return None;
        }
        let before = (self.written, self.stage.outputs);
        let condition = match (op, params) {
            (D3DSIO_DEFB, &[dst, value]) => {
                let (D3DSPR_CONSTBOOL, n) = register(dst)? else {
                    return None;
                };
                if self.started
                    || dst & 0x0fff_0000 != D3DSP_WRITEMASK_ALL
                    || value > 1
                    || self.literals.get_mut(n)?.replace(value == 1).is_some()
                {
                    return None;
                }
                return Some(());
            }
            (D3DSIO_IF, &[flag]) => self.boolean(flag)?,
            (D3DSIO_IFC, &[left, right]) => self.compare(control, left, right)?,
            (D3DSIO_ELSE, []) => {
                let branch = self.branches.last_mut()?;
                if branch.then.replace(before).is_some() {
                    return None;
                }
                (self.written, self.stage.outputs) = branch.before;
                self.stage.body.push_str("} else {\n");
                return Some(());
            }
            (D3DSIO_ENDIF, []) => {
                let branch = self.branches.pop()?;
                let (mask, outputs) = branch.then.unwrap_or(branch.before);
                self.written &= mask;
                for (field, other) in self.stage.outputs.iter_mut().zip(outputs) {
                    *field &= other;
                }
                self.stage.body.push_str("}\n");
                return Some(());
            }
            _ => return None,
        };
        if self.branches.len() >= LIMIT {
            return None;
        }
        self.started = true;
        self.branches.push(Branch { before, then: None });
        writeln!(self.stage.body, "if ({condition}) {{").ok()
    }
}
