//! Exhaustividad y alcanzabilidad de `match`.

use crate::tast::{EnumDef, TPat, Ty, Types};

/// Conjunto de enteros como intervalos disjuntos y ordenados.
#[derive(Clone, Debug, Default)]
struct IntSet(Vec<(i64, i64)>);

impl IntSet {
    fn add(&mut self, lo: i64, hi: i64) {
        let mut merged = (lo, hi);
        self.0.retain(|&(a, b)| {
            let apart = b + 1 < merged.0 || merged.1 + 1 < a;
            if !apart {
                merged = (merged.0.min(a), merged.1.max(b));
            }
            apart
        });
        let at = self.0.partition_point(|r| r.0 < merged.0);
        self.0.insert(at, merged);
    }
    fn contains(&self, lo: i64, hi: i64) -> bool {
        self.0.iter().any(|&(a, b)| a <= lo && hi <= b)
    }
    /// Primer intervalo de `lo..=hi` sin cubrir.
    fn gap(&self, lo: i64, hi: i64) -> Option<(i64, i64)> {
        let mut from = lo;
        for &(a, b) in &self.0 {
            if from < a {
                return Some((from, (a - 1).min(hi)));
            }
            from = from.max(b + 1);
        }
        (from <= hi).then_some((from, hi))
    }
}

/// Lo ya cubierto de un valor escalar.
#[derive(Clone, Debug, Default)]
struct Scalar {
    ints: IntSet,
}

/// Lo ya cubierto por los brazos anteriores de un `match`.
pub struct Coverage<'a> {
    types: &'a Types,
    ty: &'a Ty,
    all: bool,
    scalar: Scalar,
    variants: Vec<(bool, Scalar)>,
}

fn domain(ty: &Ty) -> (i64, i64) {
    match ty {
        Ty::Bool => (0, 1),
        Ty::U32 => (0, u32::MAX as i64),
        _ => (i32::MIN as i64, i32::MAX as i64),
    }
}

fn show_gap(ty: &Ty, (lo, hi): (i64, i64)) -> String {
    match ty {
        Ty::Bool => if lo == 0 { "false" } else { "true" }.to_owned(),
        _ if lo == hi => lo.to_string(),
        _ => format!("{lo}..={hi}"),
    }
}

impl<'a> Coverage<'a> {
    pub fn new(types: &'a Types, ty: &'a Ty) -> Self {
        let n = Self::def(types, ty).map_or(0, |e| e.variants.len());
        Coverage {
            types,
            ty,
            all: false,
            scalar: Scalar::default(),
            variants: vec![(false, Scalar::default()); n],
        }
    }
    fn def(types: &'a Types, ty: &Ty) -> Option<&'a EnumDef> {
        match ty {
            Ty::Enum(id) => types.enums.get(*id),
            _ => None,
        }
    }
    fn payload(&self, v: usize) -> Option<&'a Ty> {
        Self::def(self.types, self.ty)?.variants.get(v)?.1.as_ref()
    }

    /// Añade un patrón sin guarda. Devuelve `false` si no aporta nada (es inalcanzable).
    pub fn add(&mut self, p: &TPat) -> bool {
        let useful = self.useful(p);
        match p {
            TPat::Wild | TPat::Bind(_) | TPat::BindRef(..) => self.all = true,
            TPat::Range(lo, hi) => self.scalar.ints.add(*lo, *hi),
            TPat::Variant(v, inner) => {
                if let Some(slot) = self.variants.get_mut(*v) {
                    match inner.as_deref() {
                        Some(TPat::Range(lo, hi)) => slot.1.ints.add(*lo, *hi),
                        _ => slot.0 = true,
                    }
                }
            }
        }
        useful
    }

    /// ¿Puede llegar algún valor a este patrón?
    pub fn useful(&self, p: &TPat) -> bool {
        if self.all {
            return false;
        }
        match p {
            TPat::Wild | TPat::Bind(_) | TPat::BindRef(..) => !self.missing().is_empty(),
            TPat::Range(lo, hi) => !self.scalar.ints.contains(*lo, *hi),
            TPat::Variant(v, inner) => {
                let Some((full, seen)) = self.variants.get(*v) else {
                    return true;
                };
                match (inner.as_deref(), self.payload(*v)) {
                    _ if *full => false,
                    (Some(TPat::Range(lo, hi)), _) => !seen.ints.contains(*lo, *hi),
                    (_, Some(ty)) => {
                        let (lo, hi) = domain(ty);
                        seen.ints.gap(lo, hi).is_some()
                    }
                    _ => true,
                }
            }
        }
    }

    /// Ejemplos de patrones que faltan; vacío si es exhaustivo.
    pub fn missing(&self) -> Vec<String> {
        if self.all {
            return Vec::new();
        }
        let Some(def) = Self::def(self.types, self.ty) else {
            let (lo, hi) = domain(self.ty);
            let gap = self.scalar.ints.gap(lo, hi);
            return gap.iter().map(|g| show_gap(self.ty, *g)).collect();
        };
        let mut out = Vec::new();
        for ((name, payload), (full, seen)) in def.variants.iter().zip(&self.variants) {
            if *full {
                continue;
            }
            match payload {
                None => out.push(format!("{}::{name}", def.name)),
                Some(_) if seen.ints.0.is_empty() => {
                    out.push(format!("{}::{name}(_)", def.name));
                }
                Some(ty) => {
                    let (lo, hi) = domain(ty);
                    if let Some(g) = seen.ints.gap(lo, hi) {
                        out.push(format!("{}::{name}({})", def.name, show_gap(ty, g)));
                    }
                }
            }
        }
        out
    }
}
