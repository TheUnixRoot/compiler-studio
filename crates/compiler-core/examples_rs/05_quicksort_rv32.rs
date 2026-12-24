// 05 · Quicksort recursivo in situ
//
// Dos llamadas recursivas sobre el mismo `&mut`: el borrow checker lo permite porque
// cada préstamo termina antes de empezar el siguiente. Necesita pila: solo RV32IM.
// Prueba a compilarlo para Mini-MIPS32 y lee el diagnóstico.

fn intercambiar(v: &mut [i32; 12], i: i32, j: i32) {
    let t = v[i];
    v[i] = v[j];
    v[j] = t;
}

fn particion(v: &mut [i32; 12], bajo: i32, alto: i32) -> i32 {
    let pivote = v[alto];
    let mut i = bajo;
    for j in bajo..alto {
        if v[j] < pivote {
            intercambiar(v, i, j);
            i += 1;
        }
    }
    intercambiar(v, i, alto);
    i
}

fn quicksort(v: &mut [i32; 12], bajo: i32, alto: i32) {
    if bajo < alto {
        let p = particion(v, bajo, alto);
        quicksort(v, bajo, p - 1);
        quicksort(v, p + 1, alto);
    }
}

fn mostrar(titulo: &str, v: &[i32; 12]) {
    print_str(titulo);
    for i in 0..v.len() {
        print_i32(v[i]);
        print_char(' ' as u32);
    }
    print_char('\n' as u32);
}

fn main() -> i32 {
    let mut v = [34, -7, 23, 32, 5, 62, 0, 78, -41, 9, 14, 23];
    mostrar("antes:   ", &v);
    quicksort(&mut v, 0, 11);
    mostrar("después: ", &v);

    let mut ordenado = 1;
    for i in 1..12 {
        if v[i - 1] > v[i] {
            ordenado = 0;
        }
    }
    ordenado
}
