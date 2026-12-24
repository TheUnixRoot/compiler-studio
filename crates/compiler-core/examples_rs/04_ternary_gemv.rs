// 04 · Producto matriz-vector con pesos ternarios
//
// Cada peso vale -1, 0 o +1, como en una red neuronal ternaria: multiplicar es
// sumar, restar o no hacer nada. No hace falta ningún multiplicador.

#[derive(Clone, Copy)]
enum Weight {
    Neg,
    Zero,
    Pos,
}

const W: [[Weight; 4]; 4] = [
    [Weight::Pos, Weight::Zero, Weight::Neg, Weight::Pos],
    [Weight::Neg, Weight::Pos, Weight::Pos, Weight::Zero],
    [Weight::Zero, Weight::Neg, Weight::Pos, Weight::Pos],
    [Weight::Pos, Weight::Pos, Weight::Zero, Weight::Neg],
];

fn aplicar(acc: i32, w: Weight, x: i32) -> i32 {
    match w {
        Weight::Neg => acc - x,
        Weight::Zero => acc,
        Weight::Pos => acc + x,
    }
}

fn main() -> i32 {
    let x = [3, 5, 7, 11];
    let mut huella = 0;
    for fila in 0..4 {
        let mut acc = 0;
        for col in 0..4 {
            acc = aplicar(acc, W[fila][col], x[col]);
        }
        print_i32(acc);
        print_char(32);
        huella = huella * 2 + acc;
    }
    huella
}
