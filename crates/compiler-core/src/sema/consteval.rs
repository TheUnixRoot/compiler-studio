//! Evaluación de expresiones constantes sobre el AST tipado.

use super::Sema;
use crate::ast::BinOp;
use crate::diag::Diagnostic;
use crate::tast::*;

/// Aplica un operador binario con la semántica de Mini-Rust: aritmética módulo 2^32 y
/// desplazamientos con los 5 bits bajos. `None` si se divide por cero.
pub fn fold_binary(op: BinOp, signed: bool, a: u32, b: u32) -> Option<u32> {
    let (x, y) = (a as i32, b as i32);
    let less = if signed { x < y } else { a < b };
    Some(match op {
        BinOp::Add => a.wrapping_add(b),
        BinOp::Sub => a.wrapping_sub(b),
        BinOp::Mul => a.wrapping_mul(b),
        BinOp::Div | BinOp::Rem if b == 0 => return None,
        BinOp::Div if signed => x.wrapping_div(y) as u32,
        BinOp::Div => a / b,
        BinOp::Rem if signed => x.wrapping_rem(y) as u32,
        BinOp::Rem => a % b,
        BinOp::And => a & b,
        BinOp::Or => a | b,
        BinOp::Xor => a ^ b,
        BinOp::Shl => a.wrapping_shl(b),
        BinOp::Shr if signed => x.wrapping_shr(b) as u32,
        BinOp::Shr => a.wrapping_shr(b),
        BinOp::Eq => (a == b) as u32,
        BinOp::Ne => (a != b) as u32,
        BinOp::Lt => less as u32,
        BinOp::Ge => !less as u32,
        BinOp::Gt => (!less && a != b) as u32,
        BinOp::Le => (less || a == b) as u32,
    })
}

pub fn fold_unary(op: TUnOp, a: u32) -> u32 {
    match op {
        TUnOp::Neg => a.wrapping_neg(),
        TUnOp::BitNot => !a,
        TUnOp::BoolNot => a ^ 1,
    }
}

/// ¿El resultado exacto de `a op b` no cabe en el tipo?
pub(super) fn overflows(op: BinOp, signed: bool, a: u32, b: u32) -> bool {
    let wide = |v: u32| if signed { v as i32 as i64 } else { v as i64 };
    let (x, y) = (wide(a), wide(b));
    let exact = match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => match x.checked_mul(y) {
            Some(v) => v,
            None => return true,
        },
        BinOp::Div if y != 0 => x / y,
        // El resto exacto es 0, pero Rust lo da por desbordado, igual que la división.
        BinOp::Rem => return signed && a == i32::MIN as u32 && y == -1,
        BinOp::Shl | BinOp::Shr => return b >= 32,
        _ => return false,
    };
    if signed {
        i32::try_from(exact).is_err()
    } else {
        u32::try_from(exact).is_err()
    }
}

type R = Result<ConstVal, ()>;

impl Sema<'_> {
    pub(super) fn const_eval(&mut self, e: &TExpr) -> R {
        match &e.kind {
            TExprKind::Int(v) => Ok(ConstVal::Int(*v)),
            TExprKind::Str(s) => Ok(ConstVal::Str(s.clone())),
            TExprKind::Unit => Ok(ConstVal::Unit),
            TExprKind::Read(p) => self.const_place(p),
            TExprKind::Len(p, n) => {
                self.const_path(p)?;
                Ok(ConstVal::Int(*n))
            }
            TExprKind::Unary(op, a) => {
                let v = self.const_int(a)?;
                // El literal de `-2147483648` se guarda sin signo: ese sí cabe.
                let literal = matches!(a.kind, TExprKind::Int(_));
                if *op == TUnOp::Neg && v == i32::MIN as u32 && !literal {
                    return self.not_computable(e, "la operación se desborda");
                }
                Ok(ConstVal::Int(fold_unary(*op, v)))
            }
            TExprKind::Binary(op, a, b) => {
                let signed = a.ty != Ty::U32;
                let (x, y) = (self.const_int(a)?, self.const_int(b)?);
                let r = fold_binary(*op, signed, x, y);
                if r.is_none() || overflows(*op, signed, x, y) {
                    let what = match op {
                        _ if r.is_none() => "división por cero",
                        BinOp::Shl | BinOp::Shr => {
                            "un entero de 32 bits se desplaza de 0 a 31 posiciones"
                        }
                        _ => "la operación se desborda",
                    };
                    return self.not_computable(e, what);
                }
                r.map(ConstVal::Int).ok_or(())
            }
            TExprKind::And(a, b) => match self.const_int(a)? {
                0 => Ok(ConstVal::Int(0)),
                _ => self.const_eval(b),
            },
            TExprKind::Or(a, b) => match self.const_int(a)? {
                0 => self.const_eval(b),
                v => Ok(ConstVal::Int(v)),
            },
            TExprKind::Cast(a) => match self.const_eval(a)? {
                ConstVal::Enum(tag, _) => Ok(ConstVal::Int(tag)),
                v => Ok(v),
            },
            TExprKind::Array(v) => {
                let all: Result<Vec<_>, ()> = v.iter().map(|e| self.const_eval(e)).collect();
                all.map(ConstVal::Agg)
            }
            TExprKind::Repeat(a, n) => {
                let v = self.const_eval(a)?;
                Ok(ConstVal::Agg(vec![v; *n as usize]))
            }
            TExprKind::Struct(_, fields) => {
                let mut out = vec![ConstVal::Unit; fields.len()];
                for (i, e) in fields {
                    let v = self.const_eval(e)?;
                    if let Some(slot) = out.get_mut(*i) {
                        *slot = v;
                    }
                }
                Ok(ConstVal::Agg(out))
            }
            TExprKind::Enum(_, tag, payload) => {
                let p = match payload {
                    Some(p) => self.const_int(p)?,
                    None => 0,
                };
                Ok(ConstVal::Enum(*tag as u32, p))
            }
            _ => {
                self.diags.push(
                    Diagnostic::error("E0015", e.span, "esta expresión no es constante")
                        .label("solo se puede calcular en ejecución")
                        .hint("una `const` admite literales, operadores y otras constantes"),
                );
                Err(())
            }
        }
    }

    fn not_computable(&mut self, e: &TExpr, why: &str) -> R {
        self.diags.push(
            Diagnostic::error("E0080", e.span, "no se puede evaluar la constante").label(why),
        );
        Err(())
    }

    fn const_int(&mut self, e: &TExpr) -> Result<u32, ()> {
        match self.const_eval(e)? {
            ConstVal::Int(v) => Ok(v),
            _ => Err(()),
        }
    }

    fn const_place(&mut self, p: &Place) -> R {
        let Root::Const(id) = p.root else {
            self.diags.push(
                Diagnostic::error("E0435", p.span, "una constante no puede usar variables")
                    .label("valor no constante"),
            );
            return Err(());
        };
        let path = self.const_path(p)?;
        let mut v = self.const_value(id, p.span).ok_or(())?;
        for i in path {
            let ConstVal::Agg(items) = v else {
                return Err(());
            };
            v = items.get(i).ok_or(())?;
        }
        Ok(v.clone())
    }

    /// Campos e índices de `p`, con los índices calculados y dentro de rango.
    fn const_path(&mut self, p: &Place) -> Result<Vec<usize>, ()> {
        let mut path = Vec::new();
        for proj in &p.proj {
            let i = match &proj.kind {
                ProjKind::Field(i) => *i,
                ProjKind::Index(e, len) => {
                    let i = self.const_int(e)?;
                    if i >= *len {
                        self.diags.push(
                            Diagnostic::error("E0080", e.span, "índice fuera de rango")
                                .label(format!("el array tiene {len} elementos")),
                        );
                        return Err(());
                    }
                    i as usize
                }
                ProjKind::Deref(_) => return Err(()),
            };
            path.push(i);
        }
        Ok(path)
    }
}
