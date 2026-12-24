// 03 · Suma, máximo y media de un array
//
// El array se presta con `&`: las funciones lo leen sin copiarlo ni moverlo.
// Con -O1, los índices de un `for` no necesitan comprobarse.

const N: i32 = 8;

fn suma(datos: &[i32; 8]) -> i32 {
    let mut s = 0;
    for i in 0..N {
        s += datos[i];
    }
    s
}

fn maximo(datos: &[i32; 8]) -> i32 {
    let mut m = datos[0];
    for i in 1..N {
        if datos[i] > m {
            m = datos[i];
        }
    }
    m
}

fn main() -> i32 {
    let datos = [12, 7, 42, 3, 25, 18, 9, 20];
    let s = suma(&datos);
    let media = s / N;
    print_i32(s);
    print_char(32);
    print_i32(maximo(&datos));
    print_char(32);
    print_i32(media);
    media
}
