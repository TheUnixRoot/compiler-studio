//! Batería de programas y generador aleatorio que comparten los tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt::Write;

/// Programas que caben en los tres destinos.
pub const BATTERY: &[(&str, &str)] = &[
    ("suma", "fn main() -> i32 { 2 + 3 }"),
    ("fib_cola", "fn fib(n: i32, a: i32, b: i32) -> i32 { if n == 0 { a } else { fib(n - 1, b, a + b) } } fn main() -> i32 { let r = fib(20, 0, 1); print_i32(r); r }"),
    ("bucles", "fn main() -> i32 { let mut s = 0; for i in 0..10 { if i == 7 { break; } if i & 1 == 0 { continue; } s += i; } let mut n = 0; while n < 5 { n += 2; } let x = loop { n += 1; if n > 9 { break n * 10; } }; print_i32(s); print_char(32); print_i32(n); x + s }"),
    ("inclusivo", "fn main() -> i32 { let mut n = 0; for i in 2147483645..=2147483647 { n += i & 7; } for i in 5..=4 { n += 100 + i; } n }"),
    ("sin_signo", "fn main() -> i32 { let a = 0xF0000000u32; let b = 3u32; let mut r = 0; if a > b { r += 1; } if b < a { r += 2; } if a >= a { r += 4; } if (a as i32) < (b as i32) { r += 8; } if b <= a - 1 { r += 16; } print_hex(a - b); r }"),
    ("mul_div", "fn f(a: i32, b: i32) { print_i32(a * b); print_char(32); if b != 0 { print_i32(a / b); print_char(32); print_i32(a % b); } print_char(10); } fn main() { f(7, 3); f(-7, 3); f(7, -3); f(-2147483648, -1); f(100, 0); }"),
    ("div_cte", "fn main() -> i32 { let mut s = 0; let mut i = -20; while i < 20 { s = s * 3 + i / 4 + i % 4 + i / 7 - i * 5; i += 9; } s }"),
    ("div_u", "fn main() -> i32 { let mut x = 4000000000u32; let mut n = 0; while x != 0 { n += (x % 10) as i32; x /= 10; } n }"),
    ("bits", "fn main() -> i32 { let mut x = 0x1234u32; let mut h = 0u32; for i in 0..4 { h = h ^ (x & 0xF); h = h << 3 | h >> 29; x = x >> 4; h += i; } print_hex(h); (!h as i32) >> 4 }"),
    ("desplaza", "fn f(a: i32, n: i32) -> i32 { (a << n) ^ (a >> n) ^ ((a as u32) >> n) as i32 } fn main() -> i32 { let mut s = 0; for n in 0..6 { s = s * 2 + f(-1000 + n, n * 6); } s }"),
    ("estructura", "struct P { x: i32, y: i32 } fn mueve(p: &mut P, d: i32) { p.x += d; p.y -= d; } fn nueva(x: i32) -> P { P { y: x * 2, x } } fn main() -> i32 { let mut p = nueva(5); mueve(&mut p, 3); let q = p; q.x * 100 + q.y }"),
    ("intercambio", "fn swap(a: &mut i32, b: &mut i32) { let t = *a; *a = *b; *b = t; } fn main() -> i32 { let mut a = 1; let mut b = 2; for _ in 0..3 { swap(&mut a, &mut b); } a * 10 + b }"),
    ("matriz", "fn main() -> i32 { let mut m = [[0; 3]; 3]; for i in 0..3 { for j in 0..3 { m[i][j] = i * 3 + j; } } let mut t = 0; for i in 0..3 { t += m[i][i] * m[i][2 - i]; } t }"),
    ("tabla", "const T: [i32; 5] = [3, 1, 4, 1, 5]; const N: i32 = 5; fn main() -> i32 { let mut s = 0; for i in 0..N { s = s * 10 + T[i]; } s }"),
    ("enums", "enum Op { Mas(i32), Menos(i32), Doble, Fin } fn aplica(a: i32, o: &Op) -> i32 { match o { Op::Mas(n) => a + *n, Op::Menos(n) => a - *n, Op::Doble => a + a, Op::Fin => a } } fn main() -> i32 { let p = [Op::Mas(5), Op::Doble, Op::Menos(3), Op::Fin]; let mut a = 1; for i in 0..4 { a = aplica(a, &p[i]); } a }"),
    ("patrones", "fn f(n: i32) -> i32 { match n { 0 => 5, 1 | 2 => 6, 3..=6 if n != 4 => 7, x if x < 0 => 0 - x, _ => 9 } } fn main() -> i32 { let mut s = 0; for i in -2..8 { s = s * 3 + f(i); } s }"),
    ("mutar_enum", "enum E { A(i32), B } fn sube(e: &mut E) { match e { E::A(v) => { *v += 10; } E::B => { *e = E::A(1); } } } fn main() -> i32 { let mut e = E::B; sube(&mut e); sube(&mut e); match e { E::A(v) => v, E::B => 0 } }"),
    ("logica", "fn t(x: i32) -> bool { print_i32(x); x > 2 } fn main() -> i32 { let a = t(1) && t(3) || t(4); let b = !a ^ (t(5) & true); a as i32 * 2 + b as i32 }"),
    ("copia", "#[derive(Clone, Copy)] struct V { a: i32, b: i32 } fn f(mut v: V) -> i32 { v.a += 1; v.a * v.b } fn main() -> i32 { let v = V { a: 2, b: 3 }; let w = v; f(v) + f(w) * 10 + v.a }"),
    ("arrays_valor", "fn f(mut a: [i32; 4]) -> [i32; 4] { a[0] = a[3]; a } fn main() -> i32 { let a = [1, 2, 3, 4]; let b = f(a); let mut c = f(b); c[1] = 7; c = [c[1], c[0], c[3], c[2]]; c[0] * 1000 + c[1] * 100 + c[2] * 10 + c[3] }"),
    ("relleno", "fn main() -> i32 { let mut a = [7; 12]; for i in 0..12 { a[i] += i; } let b = [[1, 2]; 6]; a[11] + b[5][1] }"),
    ("indice_malo", "fn main() -> i32 { let a = [1, 2, 3]; let mut i = 0; let mut s = 0; while i < 9 { s += a[i]; print_i32(s); i += 1; } s }"),
    ("indice_negativo", "fn g(i: i32) -> i32 { let a = [1, 2, 3]; a[i] } fn main() -> i32 { let mut k = 1; k -= 2; g(k) }"),
    ("cero", "fn d(a: i32, b: i32) -> i32 { a / b } fn main() -> i32 { let mut z = 3; print_i32(d(9, z)); z -= 3; d(1, z) }"),
    ("orden", "fn main() -> i32 { let mut a = 1; let b = a + { a = 5; a } * { a += 1; a }; let mut v = [0; 3]; let mut i = 0; v[{ i += 1; i }] = i; v[{ i += 1; i }] += i * 7; b * 100 + v[1] * 10 + v[2] }"),
    ("puntero_cambia", "fn main() -> i32 { let mut a = 1; let mut b = 2; { let mut p = &mut a; *p += 5; p = &mut b; *p += 7; } a * 10 + b }"),
    ("colatz", "fn pasos(mut n: i32) -> i32 { let mut c = 0; while n != 1 { if n % 2 == 0 { n /= 2; } else { n = 3 * n + 1; } c += 1; } c } fn main() -> i32 { pasos(27) }"),
    ("mcd", "fn mcd(a: i32, b: i32) -> i32 { if b == 0 { a } else { mcd(b, a % b) } } fn main() -> i32 { mcd(1071, 462) }"),
    ("puertos", "const SALIDA: u32 = 0xFC; fn main() { }"),
    ("sombra", "fn main() -> i32 { let x = 1; let x = x + 1; { let x = x * 10; print_i32(x); } x }"),
    ("retorno_pronto", "fn f(a: &[i32; 4], k: i32) -> i32 { for i in 0..a.len() { if a[i] == k { return i as i32; } } -1 } fn main() -> i32 { let a = [4, 8, 15, 16]; f(&a, 15) * 10 + f(&a, 3) }"),
];

/// Programas que necesitan pila, cadenas o el SoC: solo RV32IM.
pub const BATTERY_RV32: &[(&str, &str)] = &[
    ("fib", "fn fib(n: i32) -> i32 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } } fn main() { print_str(\"fib=\"); print_i32(fib(15)); print_str(\"\\ttab \\\"ñ\\\"\\n\"); }"),
    ("muchos_args", "fn f(a: i32, b: i32, c: i32, d: i32, e: i32, g: i32, h: i32, i: i32, j: i32, k: i32) -> i32 { if a == 0 { b - c * d + e - g * h + i - j * k } else { f(a - 1, c, b, e, d, h, g, j, k, i) + 1 } } fn main() -> i32 { f(5, 1, 2, 3, 4, 5, 6, 7, 8, 9) }"),
    ("mutua", "fn par(n: i32) -> bool { if n == 0 { true } else { impar(n - 1) } } fn impar(n: i32) -> bool { if n == 0 { false } else { par(n - 1) } } fn main() -> i32 { par(31) as i32 + impar(77) as i32 * 2 }"),
    ("ackermann", "fn a(m: i32, n: i32) -> i32 { if m == 0 { n + 1 } else if n == 0 { a(m - 1, 1) } else { a(m - 1, a(m, n - 1)) } } fn main() -> i32 { a(2, 5) }"),
    ("hanoi", "fn h(n: i32, a: i32, b: i32, c: i32, m: &mut i32) { if n > 0 { h(n - 1, a, c, b, m); *m = *m * 3 + a - b; h(n - 1, c, b, a, m); } } fn main() -> i32 { let mut m = 0; h(6, 1, 2, 3, &mut m); m }"),
    ("soc", "fn main() { mmio_write(0x40004008, 0x10203); for i in 0..64 { mmio_write(0x40000000 + (i * 65 * 4) as u32, 0xFF0000); } mmio_write(0x4000400C, 1); mmio_write(0x40000000, 5); mmio_write(0x40030000, mmio_read(0x40004000) + 0x10000); mmio_write(0x40030008, mmio_read(0x40040000)); print_hex(mmio_read(0x40040000)); }"),
    ("textos", "struct S { n: i32 } const T: [i32; 3] = [1, 2, 3]; fn di(s: &str, n: i32) { print_str(s); print_i32(n); } fn main() { let s = S { n: 4 }; di(\"a\", s.n); let b = if s.n > 3 { \"mayor\" } else { \"menor\" }; di(b, T[1]); }"),
    ("grande", "fn suma(v: &[i32; 600]) -> i32 { let mut s = 0; for i in 0..600 { s += v[i]; } s } fn main() -> i32 { let mut v = [1; 600]; v[599] = 5; let w = v; suma(&w) }"),
    ("arbol_registros", "fn f(a: i32) -> i32 { let b = a + 1; let c = b * a; let d = c - b; let e = d ^ a; let g = e | b; let h = g + c; let i = h * d; let j = i - e; let k = j + g; let l = k ^ h; let m = l + i; let n = m - j; let o = n * k; let p = o + l; let q = p - m; let r = q ^ n; let s = r + o; let t = s - p; id(q) + a + b + c + d + e + g + h + i + j + k + l + m + n + o + p + q + r + s + t } fn id(x: i32) -> i32 { print_i32(x); x } fn main() -> i32 { f(3) + f(-4) }"),
];

/// Generador de números pseudoaleatorios: los tests son reproducibles.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n
    }
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum T {
    I,
    U,
    B,
}

/// Generador de programas válidos que siempre terminan.
pub struct Gen {
    rng: Rng,
    /// (nombre, tipo, mutable)
    vars: Vec<(String, T, bool)>,
    /// (nombre, longitud): arrays de `i32` mutables.
    arrays: Vec<(String, usize)>,
    /// (nombre, parámetros, retorno)
    fns: Vec<(String, Vec<T>, T)>,
    names: usize,
    out: String,
    indent: usize,
    loops: usize,
    /// Operaciones caras en los soft-cores.
    heavy: bool,
}

impl Gen {
    pub fn program(seed: u64, heavy: bool) -> String {
        let mut g = Gen {
            rng: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            vars: Vec::new(),
            arrays: Vec::new(),
            fns: Vec::new(),
            names: 0,
            out: "struct Par { a: i32, b: u32 }\nenum E { Uno(i32), Dos, Tres }\n".into(),
            indent: 1,
            loops: 0,
            heavy,
        };
        for i in 0..g.rng.below(3) {
            let params: Vec<T> = (0..1 + g.rng.below(3)).map(|_| g.ty()).collect();
            let ret = g.ty();
            g.vars.clear();
            g.arrays.clear();
            let mut head = format!("fn f{i}(");
            for t in &params {
                let n = g.name();
                let _ = write!(head, "mut {n}: {}, ", show(*t));
                g.vars.push((n, *t, true));
            }
            g.arrays.push(("arr".into(), 4));
            let _ = writeln!(g.out, "{head}arr: &mut [i32; 4]) -> {} {{", show(ret));
            let n = 1 + g.rng.below(4);
            g.stmts(n, 2);
            let e = g.expr(ret, 2);
            let _ = writeln!(g.out, "    {e}\n}}");
            g.fns.push((format!("f{i}"), params, ret));
        }
        g.vars.clear();
        g.arrays.clear();
        g.out.push_str("fn main() -> i32 {\n");
        g.line("let mut a0 = [3, -1, 7, 0];".into());
        g.line("let mut p = Par { a: 5, b: 9 };".into());
        g.arrays.push(("a0".into(), 4));
        g.vars.push(("p.a".into(), T::I, true));
        g.vars.push(("p.b".into(), T::U, true));
        let n = 3 + g.rng.below(7);
        g.stmts(n, 3);
        g.line("print_i32(a0[0] ^ a0[1] ^ a0[2] ^ a0[3]);".into());
        let e = g.expr(T::I, 2);
        let _ = writeln!(g.out, "    p.a ^ {e}\n}}");
        g.out
    }

    fn name(&mut self) -> String {
        self.names += 1;
        format!("v{}", self.names)
    }
    fn ty(&mut self) -> T {
        *self.rng.pick(&[T::I, T::I, T::U, T::B])
    }
    fn line(&mut self, s: String) {
        for _ in 0..self.indent {
            self.out.push_str("    ");
        }
        self.out.push_str(&s);
        self.out.push('\n');
    }

    fn block(&mut self, n: usize, depth: usize) {
        let (v, a) = (self.vars.len(), self.arrays.len());
        self.indent += 1;
        self.stmts(n, depth);
        self.indent -= 1;
        self.vars.truncate(v);
        self.arrays.truncate(a);
    }

    fn stmts(&mut self, n: usize, depth: usize) {
        for _ in 0..n {
            self.stmt(depth);
        }
    }

    fn stmt(&mut self, depth: usize) {
        let k = self.rng.below(if depth == 0 { 7 } else { 13 });
        match k {
            0 | 1 => {
                let t = self.ty();
                let e = self.expr(t, 3);
                let n = self.name();
                self.line(format!("let mut {n}: {} = {e};", show(t)));
                self.vars.push((n, t, true));
            }
            2 | 3 => {
                let targets: Vec<(String, T)> = self
                    .vars
                    .iter()
                    .filter(|v| v.2)
                    .map(|v| (v.0.clone(), v.1))
                    .collect();
                if targets.is_empty() {
                    return;
                }
                let (n, t) = self.rng.pick(&targets).clone();
                let e = self.expr(t, 3);
                if t == T::B || self.rng.chance(50) {
                    self.line(format!("{n} = {e};"));
                } else {
                    let op = *self.rng.pick(&["+", "-", "^", "|", "&"]);
                    self.line(format!("{n} {op}= {e};"));
                }
            }
            4 => {
                let i = self.index();
                let e = self.expr(T::I, 2);
                if self.rng.chance(50) {
                    self.line(format!("{i} = {e};"));
                } else {
                    self.line(format!("{i} += {e};"));
                }
            }
            5 => {
                let e = self.expr(T::I, 2);
                self.line(format!("print_i32({e});"));
            }
            6 => {
                let e = self.expr(T::U, 2);
                self.line(format!("print_hex({e});"));
            }
            7 | 8 => {
                let c = self.expr(T::B, 2);
                self.line(format!("if {c} {{"));
                let n = 1 + self.rng.below(3);
                self.block(n, depth - 1);
                if self.rng.chance(60) {
                    self.line("} else {".into());
                    let n = 1 + self.rng.below(2);
                    self.block(n, depth - 1);
                }
                self.line("}".into());
            }
            9 | 10 if self.loops < 2 => {
                let v = self.name();
                let (lo, n) = (self.rng.below(5) as i32 - 2, self.rng.below(5) as i32);
                let dots = *self.rng.pick(&["..", "..="]);
                self.line(format!("for {v} in {lo}{dots}{} {{", lo + n));
                self.loops += 1;
                self.vars.push((v, T::I, false));
                let n = 1 + self.rng.below(3);
                self.block(n, depth - 1);
                if self.rng.chance(30) {
                    let c = self.expr(T::B, 1);
                    let w = *self.rng.pick(&["break", "continue"]);
                    self.line(format!("if {c} {{ {w}; }}"));
                }
                self.vars.pop();
                self.loops -= 1;
                self.line("}".into());
            }
            11 => {
                let (a, b, c) = (self.expr(T::I, 1), self.expr(T::I, 1), self.expr(T::B, 1));
                let n = self.name();
                self.line(format!(
                    "let {n} = if {c} {{ E::Uno({a}) }} else if {b} > 0 {{ E::Dos }} else {{ E::Tres }};"
                ));
                let x = self.name();
                self.vars.push((x.clone(), T::I, false));
                let e = self.expr(T::I, 2);
                self.vars.pop();
                let r = self.name();
                let d = self.expr(T::I, 1);
                self.line(format!(
                    "let mut {r}: i32 = match {n} {{ E::Uno({x}) => {e}, E::Dos => {d}, _ => {} }};",
                    self.names
                ));
                self.vars.push((r, T::I, true));
            }
            _ => {
                let n = self.name();
                let c = 1 + self.rng.below(4);
                self.line(format!("let mut {n} = {c};"));
                self.line(format!("while {n} > 0 {{"));
                self.line(format!("    {n} -= 1;"));
                self.vars.push((n, T::I, false));
                self.loops += 1;
                let k = 1 + self.rng.below(2);
                self.block(k, depth.saturating_sub(1));
                self.loops -= 1;
                self.vars.pop();
                self.line("}".into());
            }
        }
    }

    fn index(&mut self) -> String {
        let (n, len) = self.rng.pick(&self.arrays).clone();
        let i = match self.rng.below(10) {
            0..=4 => self.rng.below(len).to_string(),
            5..=8 => format!("({} & {})", self.expr(T::I, 1), len - 1),
            // Casi siempre fuera de rango.
            _ if self.rng.chance(15) => self.expr(T::I, 1),
            _ => "2".into(),
        };
        format!("{n}[{i}]")
    }

    fn literal(&mut self, t: T) -> String {
        let v = *self.rng.pick(&[
            0, 1, 2, 3, 5, 7, 8, 10, 16, 31, 100, 255, 256, 1000, 2047, 2048, 32767, 32768, 65535,
            65536, 1_000_000, 2147483647,
        ]);
        match t {
            T::I if self.rng.chance(30) => format!("(-{v})"),
            T::I => v.to_string(),
            T::U if self.rng.chance(20) => "4294967295u32".into(),
            T::U => format!("{v}u32"),
            T::B => self.rng.chance(50).to_string(),
        }
    }

    fn atom(&mut self, t: T) -> String {
        let names: Vec<&String> = self
            .vars
            .iter()
            .filter(|v| v.1 == t)
            .map(|v| &v.0)
            .collect();
        if !names.is_empty() && self.rng.chance(75) {
            return (*self.rng.pick(&names)).clone();
        }
        if t == T::I && !self.arrays.is_empty() && self.rng.chance(40) {
            let (n, len) = self.rng.pick(&self.arrays).clone();
            return format!("{n}[{}]", self.rng.below(len));
        }
        self.literal(t)
    }

    fn expr(&mut self, t: T, depth: usize) -> String {
        if depth == 0 || self.rng.chance(20) {
            return self.atom(t);
        }
        let d = depth - 1;
        let k = self.rng.below(14);
        if k == 0 && !self.fns.is_empty() {
            let f: Vec<_> = self.fns.iter().filter(|f| f.2 == t).cloned().collect();
            if !f.is_empty() {
                let (name, params, _) = self.rng.pick(&f).clone();
                let args: Vec<String> = params.iter().map(|p| self.expr(*p, d.min(1))).collect();
                let (arr, _) = self.arrays[0].clone();
                let by = if arr == "arr" {
                    arr
                } else {
                    format!("&mut {arr}")
                };
                return format!("{name}({}, {by})", args.join(", "));
            }
        }
        if k == 1 {
            let (c, a, b) = (self.expr(T::B, d), self.expr(t, d), self.expr(t, d));
            return format!("(if {c} {{ {a} }} else {{ {b} }})");
        }
        match t {
            T::B => match k {
                2..=4 => {
                    let op = *self.rng.pick(&["&&", "||", "^", "&", "|", "==", "!="]);
                    format!("({} {op} {})", self.expr(T::B, d), self.expr(T::B, d))
                }
                5 => format!("(!{})", self.expr(T::B, d)),
                _ => {
                    let u = *self.rng.pick(&[T::I, T::I, T::U]);
                    let op = *self.rng.pick(&["<", "<=", ">", ">=", "==", "!="]);
                    format!("({} {op} {})", self.expr(u, d), self.expr(u, d))
                }
            },
            _ => match k {
                2 => format!("(!{})", self.expr(t, d)),
                3 if t == T::I => format!("(-{})", self.expr(t, d)),
                3 | 4 => {
                    let u = if t == T::I { T::U } else { T::I };
                    // En `-5 as u32` el literal sería `u32` y no tendría signo.
                    format!("({} as {} as {})", self.expr(u, d), show(u), show(t))
                }
                5 if t == T::I => format!("({} as i32)", self.expr(T::B, d)),
                6 if self.heavy => {
                    let op = *self.rng.pick(&["/", "%"]);
                    let b = match self.rng.below(4) {
                        0 => format!("({} | 1)", self.expr(t, d)),
                        _ => self
                            .rng
                            .pick(&["1", "2", "3", "7", "8", "10", "16", "1000"])
                            .to_string(),
                    };
                    format!("({} {op} {b})", self.expr(t, d))
                }
                7 if self.heavy => {
                    let op = *self.rng.pick(&["<<", ">>"]);
                    let n = match self.rng.below(4) {
                        0 => format!("({} & 31)", self.expr(T::I, d)),
                        _ => self.rng.below(32).to_string(),
                    };
                    format!("({} {op} {n})", self.expr(t, d))
                }
                8 => {
                    let c = *self.rng.pick(&["2", "3", "4", "5", "10", "12"]);
                    format!("({} * {c})", self.expr(t, d))
                }
                9 if self.heavy => format!("({} * {})", self.expr(t, d), self.expr(t, d)),
                _ => {
                    let op = *self.rng.pick(&["+", "-", "+", "-", "&", "|", "^"]);
                    format!("({} {op} {})", self.expr(t, d), self.expr(t, d))
                }
            },
        }
    }
}

fn show(t: T) -> &'static str {
    match t {
        T::I => "i32",
        T::U => "u32",
        T::B => "bool",
    }
}
