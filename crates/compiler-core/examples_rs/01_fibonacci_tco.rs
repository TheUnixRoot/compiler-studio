// 01 · Fibonacci con recursión de cola
//
// La llamada recursiva es lo último que hace `fib`: con -O2 se convierte en un bucle
// (TCO). Los soft-cores no tienen pila, así que ahí la TCO se aplica siempre.
// Compara el ensamblador con -O0 y con -O2.

fn fib(n: i32, a: i32, b: i32) -> i32 {
    if n == 0 {
        a
    } else {
        fib(n - 1, b, a + b)
    }
}

fn main() -> i32 {
    let resultado = fib(20, 0, 1);
    print_i32(resultado);
    resultado
}
