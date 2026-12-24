// 07 · Conjunto de Julia en la pantalla del SoC
//
// Pinta 4 fotogramas en el framebuffer de 64×64 de rv32-studio, con aritmética de
// coma fija (12 bits de fracción). Enciende los LED según avanza y cuenta los
// fotogramas en el visualizador de 7 segmentos.

const PANTALLA: u32 = 0x4000_0000;
const FB_CLEAR: u32 = 0x4000_4008;
const FB_COMMIT: u32 = 0x4000_400C;
const LEDS: u32 = 0x4003_0000;
const SIETE_SEG: u32 = 0x4003_0008;

const UNO: i32 = 4096;
const MAX_ITER: i32 = 32;

struct Complejo {
    re: i32,
    im: i32,
}

fn mul(a: i32, b: i32) -> i32 {
    (a * b) >> 12
}

fn iteraciones(z: &mut Complejo, c: &Complejo) -> i32 {
    for n in 0..MAX_ITER {
        let re2 = mul(z.re, z.re);
        let im2 = mul(z.im, z.im);
        if re2 + im2 > 4 * UNO {
            return n;
        }
        z.im = 2 * mul(z.re, z.im) + c.im;
        z.re = re2 - im2 + c.re;
    }
    MAX_ITER
}

// Un color por número de iteraciones; se repiten cada 8.
const PALETA: [u32; 8] = [
    0x0B1D51, 0x1F4E9E, 0x2FA4C9, 0x7FE0C3, 0xF6E27A, 0xF59E4C, 0xE4572E, 0x9B2D6F,
];

fn color(n: i32) -> u32 {
    if n == MAX_ITER {
        0x0D1117
    } else {
        PALETA[n & 7]
    }
}

fn fotograma(c: &Complejo) {
    for y in 0..64 {
        for x in 0..64 {
            let mut z = Complejo { re: (x - 32) * 190, im: (y - 32) * 150 };
            let n = iteraciones(&mut z, c);
            mmio_write(PANTALLA + ((y * 64 + x) * 4) as u32, color(n));
        }
    }
}

fn main() -> i32 {
    mmio_write(FB_CLEAR, 0);
    let mut leds = 0u32;
    for f in 0..4 {
        let c = Complejo { re: -3577 + f * 100, im: 339 + f * 100 };
        fotograma(&c);
        mmio_write(FB_COMMIT, 1);
        leds = leds << 4 | 0xF;
        mmio_write(LEDS, leds);
        mmio_write(SIETE_SEG, (f + 1) as u32);
    }
    print_str("4 fotogramas");
    4
}
