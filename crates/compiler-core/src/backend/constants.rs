//! Constantes que no caben en un inmediato, construidas con sumas y duplicaciones.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// `r = v`, con `v` representable como inmediato.
    Set(i32),
    /// `r = r + v`
    Add(i32),
    /// `r = r + r`
    Double,
}

/// ¿Basta un inmediato?
pub fn small(v: u32, mips: bool) -> bool {
    let range = if mips { -32768..=32767 } else { -255..=255 };
    range.contains(&(v as i32))
}

/// Secuencias ya buscadas. Las de un mismo programa comparten casi todos sus pasos; no se deben
/// mezclar las de MIPS y las de ARM.
#[derive(Default)]
pub struct Plans(HashMap<u32, Best>);

impl Plans {
    /// Secuencia más corta encontrada para dejar `v` en un registro.
    pub fn plan(&mut self, v: u32, mips: bool) -> Vec<Step> {
        search(v, mips, &mut self.0);
        let mut last = Vec::new();
        let mut left = v;
        while let Some(b) = self.0.get(&left) {
            last.push(b.last);
            left = b.rest;
        }
        let mut p = chain(left, mips);
        p.extend(last.into_iter().rev());
        p
    }
}

/// Mejor forma de terminar un valor: `last` sobre `rest`.
struct Best {
    len: usize,
    rest: u32,
    last: Step,
}

/// Un inmediato o, para valores algo mayores que 8 bits, 255 + 255 + ... + resto.
fn chain(v: u32, mips: bool) -> Vec<Step> {
    if small(v, mips) {
        return vec![Step::Set(v as i32)];
    }
    let mut left = v as i32;
    let mut p = Vec::new();
    while left != 0 {
        let k = left.clamp(-255, 255);
        p.push(if p.is_empty() {
            Step::Set(k)
        } else {
            Step::Add(k)
        });
        left -= k;
    }
    p
}

/// Longitud de la secuencia más corta; apunta en `seen` cómo termina, salvo si es la de `chain`.
/// Siempre acaba: tras cada suma quedan al menos 8 ceros finales, y duplicar los consume.
fn search(v: u32, mips: bool, seen: &mut HashMap<u32, Best>) -> usize {
    if small(v, mips) {
        return 1;
    }
    if let Some(b) = seen.get(&v) {
        return b.len;
    }
    let mut from: Vec<(u32, Step)> = Vec::new();
    if v & 1 == 0 {
        from.push((((v as i32) >> 1) as u32, Step::Double));
        from.push((v >> 1, Step::Double));
    } else {
        let unit = if mips { 1 << 16 } else { 1 << 8 };
        let low = v & (unit - 1);
        for k in [low as i32, low as i32 - unit as i32] {
            if small(k as u32, mips) && v != k as u32 {
                from.push((v.wrapping_sub(k as u32), Step::Add(k)));
            }
        }
    }
    from.dedup();
    let magnitude = (v as i32).unsigned_abs();
    let mut len = if mips || magnitude > 6 * 255 {
        usize::MAX
    } else {
        magnitude.div_ceil(255) as usize
    };
    for (rest, last) in from {
        let n = search(rest, mips, seen) + 1;
        if n < len {
            len = n;
            seen.insert(v, Best { len, rest, last });
        }
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(p: &[Step]) -> u32 {
        p.iter().fold(0u32, |r, s| match s {
            Step::Set(v) => *v as u32,
            Step::Add(v) => r.wrapping_add(*v as u32),
            Step::Double => r.wrapping_mul(2),
        })
    }

    #[test]
    fn planes_correctos_y_cortos() {
        let mut v = 0x1234_5678u32;
        let mut samples = vec![0, 1, 255, 256, 1000, 65535, 65536, i32::MAX as u32, 1 << 31];
        for i in 0..3000 {
            v = v.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            samples.push(v >> (i % 32));
            samples.push((v >> (i % 32)).wrapping_neg());
        }
        for mips in [false, true] {
            for v in &samples {
                let p = Plans::default().plan(*v, mips);
                assert_eq!(value(&p), *v, "{v:#x}");
                assert!(p.len() <= if mips { 18 } else { 30 }, "{v:#x}: {}", p.len());
            }
        }
        assert_eq!(Plans::default().plan(1079, false).len(), 5);
        assert_eq!(Plans::default().plan(1 << 16, true).len(), 3);
    }

    #[test]
    fn las_busquedas_se_comparten() {
        let mut plans = Plans::default();
        for i in 0..5000 {
            let v = 100_000 + 7 * i;
            assert_eq!(value(&plans.plan(v, false)), v);
        }
        assert!(plans.0.len() < 3 * 5000, "{}", plans.0.len());
    }
}
