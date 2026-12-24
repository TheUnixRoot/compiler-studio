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

fn small(v: u32, mips: bool) -> bool {
    let range = if mips { -32768..=32767 } else { -255..=255 };
    range.contains(&(v as i32))
}

/// Secuencia más corta encontrada para dejar `v` en un registro.
pub fn plan(v: u32, mips: bool) -> Vec<Step> {
    search(v, mips, &mut HashMap::new())
}

/// Valores algo mayores que un inmediato de 8 bits: 255 + 255 + ... + resto.
fn chain(v: u32) -> Vec<Step> {
    let mut left = v as i32;
    if left.unsigned_abs() > 6 * 255 {
        return Vec::new();
    }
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

/// Siempre termina: tras cada suma quedan al menos 8 ceros finales, y duplicar los consume.
fn search(v: u32, mips: bool, seen: &mut HashMap<u32, Vec<Step>>) -> Vec<Step> {
    if small(v, mips) {
        return vec![Step::Set(v as i32)];
    }
    if let Some(p) = seen.get(&v) {
        return p.clone();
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
    let mut best = if mips { Vec::new() } else { chain(v) };
    for (rest, last) in from {
        let mut p = search(rest, mips, seen);
        p.push(last);
        if best.is_empty() || p.len() < best.len() {
            best = p;
        }
    }
    seen.insert(v, best.clone());
    best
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
                let p = plan(*v, mips);
                assert_eq!(value(&p), *v, "{v:#x}");
                assert!(p.len() <= if mips { 18 } else { 30 }, "{v:#x}: {}", p.len());
            }
        }
        assert_eq!(plan(1079, false).len(), 5);
        assert_eq!(plan(1 << 16, true).len(), 3);
    }
}
