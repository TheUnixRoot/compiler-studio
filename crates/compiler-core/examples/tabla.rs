//! Cifras de los ejemplos: `cargo run -p compiler-core --release --example tabla`.

use compiler_core::{compile, examples::EXAMPLES, vm};

fn main() {
    println!("| Ejemplo | Destino | Nivel | Instrucciones | Ciclos |");
    println!("|---|---|---|---:|---:|");
    for e in &EXAMPLES {
        for t in e.targets {
            for level in 0..3 {
                let c = compile(e.source, *t, level);
                if let Some(o) = &c.output {
                    let r = vm::run(o, 100_000_000).outcome;
                    println!(
                        "| {} | {} | -O{level} | {} | {} |",
                        e.name,
                        t.id(),
                        o.stats.instructions,
                        r.steps
                    );
                }
            }
        }
    }
}
