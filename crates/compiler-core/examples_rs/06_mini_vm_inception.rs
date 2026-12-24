// 06 · Una máquina virtual dentro de la máquina virtual
//
// Intérprete de pila con 8 instrucciones. El programa que ejecuta calcula 10!
// y después una cuenta atrás. `Push` y `Jnz` llevan un dato en su variante.

#[derive(Clone, Copy)]
enum Op {
    Push(i32),
    Add,
    Sub,
    Mul,
    Dup,
    Jnz(i32),
    Print,
    Halt,
}

// La pila guarda [acumulador, n]; `Mul` multiplica el acumulador por la cima sin quitarla.
const PROGRAMA: [Op; 17] = [
    Op::Push(1),
    Op::Push(10),
    Op::Mul,       // 2: acc *= n
    Op::Push(1),
    Op::Sub,       //    n -= 1
    Op::Dup,
    Op::Jnz(2),
    Op::Add,       //    acc + 0
    Op::Print,
    Op::Push(3),
    Op::Dup,       // 10: cuenta atrás
    Op::Print,
    Op::Push(1),
    Op::Sub,
    Op::Dup,
    Op::Jnz(10),
    Op::Halt,
];

struct Maquina {
    pila: [i32; 16],
    cima: i32,
    pc: i32,
    pasos: i32,
}

fn push(m: &mut Maquina, v: i32) {
    m.pila[m.cima] = v;
    m.cima += 1;
}

fn pop(m: &mut Maquina) -> i32 {
    m.cima -= 1;
    m.pila[m.cima]
}

fn ejecutar(m: &mut Maquina) {
    loop {
        let op = PROGRAMA[m.pc];
        m.pc += 1;
        m.pasos += 1;
        match op {
            Op::Push(v) => push(m, v),
            Op::Add => {
                let b = pop(m);
                let a = pop(m);
                push(m, a + b);
            }
            Op::Sub => {
                let b = pop(m);
                let a = pop(m);
                push(m, a - b);
            }
            Op::Mul => {
                let n = pop(m);
                let acc = pop(m);
                push(m, acc * n);
                push(m, n);
            }
            Op::Dup => {
                let v = pop(m);
                push(m, v);
                push(m, v);
            }
            Op::Jnz(destino) => {
                if pop(m) != 0 {
                    m.pc = destino;
                }
            }
            Op::Print => {
                print_i32(pop(m));
                print_char('\n' as u32);
            }
            Op::Halt => return,
        }
    }
}

fn main() -> i32 {
    let mut m = Maquina { pila: [0; 16], cima: 0, pc: 0, pasos: 0 };
    print_str("10! y cuenta atrás:\n");
    ejecutar(&mut m);
    print_str("pasos: ");
    print_i32(m.pasos);
    print_char('\n' as u32);
    m.pasos
}
