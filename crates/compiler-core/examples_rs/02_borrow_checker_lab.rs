// 02 · Laboratorio del borrow checker
//
// Compila sin errores. Descomenta una de las líneas marcadas y vuelve a compilar.

struct Cuenta {
    saldo: i32,
    movimientos: i32,
}

fn ingresar(c: &mut Cuenta, importe: i32) {
    c.saldo += importe;
    c.movimientos += 1;
}

fn traspasar(origen: &mut Cuenta, destino: &mut Cuenta, importe: i32) {
    origen.saldo -= importe;
    destino.saldo += importe;
}

fn cerrar(c: Cuenta) -> i32 {
    c.saldo * 10 + c.movimientos
}

fn main() -> i32 {
    let comision = 2;
    let mut ana = Cuenta { saldo: 100, movimientos: 0 };
    let mut luis = Cuenta { saldo: 50, movimientos: 0 };

    // ERROR 1 (E0384): `comision` no es `mut`.
    // comision = 5;

    ingresar(&mut ana, 30 - comision);

    // ERROR 2 (E0499): dos préstamos mutables de `ana` a la vez.
    // traspasar(&mut ana, &mut ana, 10);

    traspasar(&mut ana, &mut luis, 28);
    print_i32(ana.saldo);
    print_char(32);
    print_i32(luis.saldo);
    print_char(10);

    let total = cerrar(ana);

    // ERROR 3 (E0382): `ana` se movió al llamar a `cerrar`.
    // print_i32(ana.saldo);

    total + luis.saldo
}
