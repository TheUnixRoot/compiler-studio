# compiler-studio

Compilador educativo de **Mini-Rust** (`#![no_std]`) escrito en Rust, con tres destinos reales —**RV32IM**,
**Mini-MIPS32** y **Mini-ARM32**— y una interfaz web al estilo de Godbolt: pasas el ratón por una línea y se
iluminan su IR y su ensamblador, y al revés.

- Un único ejecutable de unos 3 MB, sin dependencias, sin conexión y sin `rustc` ni LLVM.
- *Borrow checker* léxico con diagnósticos en español, como los de `rustc`.
- Optimizador de verdad: recursión de cola a bucle, *inlining*, propagación, CSE, análisis de rangos...
- Cada ejecución se compara con un **intérprete de referencia** del árbol tipado.
- La salida se pega tal cual en [`rv32-studio`](https://github.com/TheUnixRoot/risc-v) y
  [`fpga-studio`](https://github.com/TheUnixRoot/fpga-studio).

## Inicio rápido

**Docker**

```bash
docker compose up --build        # http://localhost:8080
```

**Linux**

```bash
cargo build --release
./target/release/compiler-studio            # interfaz web en http://localhost:8080
```

**Windows**: doble clic en `compiler-studio.exe`; se abre el navegador. Para compilarlo, `cargo build --release`.

`scripts/build_targets.sh` deja en `dist/` un ejecutable estático de Linux y, si están el *target* de Rust y
mingw-w64, el `.exe`.

### Línea de órdenes

```bash
compiler-studio serve [--host 0.0.0.0] [--port 8080] [--open]
compiler-studio compile prog.rs --target mini-mips [-O 0|1|2] [--emit asm|ir|hex|json] [-o salida]
compiler-studio run prog.rs --target rv32im [-O 0|1|2] [--verify] [--json] [--max-cycles N]
compiler-studio examples [nombre]
```

En lugar de un fichero vale `-` (entrada estándar) o `example:04`. `run` termina con 0 si todo va bien, 1 si no
compila, 2 si los argumentos son incorrectos, 3 si el programa falla al ejecutarse y 4 si `--verify` no puede
confirmar que coincide con el intérprete.

### API

| Ruta | Qué hace |
|---|---|
| `GET /api/health` · `/api/targets` · `/api/examples` | Estado, destinos y ejemplos |
| `POST /api/compile` | `{source, target, opt_level}` → diagnósticos, AST, propiedad, IR antes y después, ensamblador, mapa de líneas y BRAM |
| `POST /api/run` | Lo mismo → consola, retorno, ciclos, registros, `oracle_match` y `framebuffer_b64` |

Un programa que no compila no es un error HTTP: responde `200` con `ok: false` y los diagnósticos.
Una ejecución se detiene a los 50 millones de ciclos, a los 20 segundos o si el cliente se desconecta, y muestra
como mucho 256 KiB de salida. Con demasiados resultados pendientes de enviar, el servidor responde `503`.

## La interfaz

| Tecla | Acción |
|---|---|
| `Ctrl+Enter` | Compilar (también se compila solo al dejar de escribir) |
| `F5` | Compilar y ejecutar |
| `Ctrl+/` | Comentar o descomentar la línea: útil en el ejemplo 02 |
| `Tab` / `Mayús+Tab` | Sangrar. Tras `Esc`, salen del editor hacia delante o hacia atrás |

Un clic en una línea lleva los demás paneles a su código. Una marca gris junto al número indica que esa
línea no genera instrucciones propias. Elegir un ejemplo se deshace con `Ctrl+Z`.

## Mini-Rust

| | |
|---|---|
| Tipos | `i32`, `u32`, `bool`, `[T; N]`, `struct`, `enum` (cada variante, con un `i32`, `u32` o `bool` opcional), `&T` y `&mut T` (solo en parámetros y variables) |
| Elementos | `fn`, `struct`, `enum`, `const`, `#[derive(Clone, Copy)]` |
| Control | `if`/`else` como expresión, `while`, `loop` con `break valor`, `for i in a..b` y `a..=b`, `match` con guardas |
| Operadores | aritméticos, de bits, desplazamientos, comparaciones, `&&`, `||`, `!`, `as` y asignación compuesta |
| No hay | `usize` (se indexa con `i32` o `u32`), `impl`, tuplas, *slices*, `if let`, `use`, `let` sin valor inicial, `for` sobre arrays, *traits*, genéricos, *lifetimes* explícitos, *closures* ni memoria dinámica |

Las longitudes de los arrays pueden ser cualquier constante, incluidas `N * 2`, `TABLA.len()` o `TABLA[0]`.
Un programa puede ocupar hasta 64 KiB.

La aritmética envuelve módulo 2³², como Rust en `--release`. Dividir por cero o salirse de un array detiene el
programa. `main` puede devolver un `i32`, que queda en `a0`, `$v0` o `r0`.

### Propiedad y préstamos

- Los enteros, `bool` y los tipos con `#[derive(Clone, Copy)]` se copian. Los demás —también los arrays— se mueven.
- Usar un valor movido es un error, también si se movió en una rama de un `if` o en la vuelta anterior de un bucle.
- A la vez puede haber varios `&` o un solo `&mut`.
- Una `&` a un entero se usa directamente en sumas y demás operaciones; al compararla con un número, en `as`,
  en índices y con `&mut` hay que escribir `*r`.
- La guarda de un `match` no puede modificar el valor que se examina.
- El análisis es **léxico**: un préstamo guardado en una variable dura hasta el final de su bloque. Es más
  estricto que `rustc`; encierra el préstamo entre llaves para acortarlo.

```text
error[E0382]: uso de un valor movido: `ana.saldo`
  --> main.rs:46:15
   |
43 |     let total = cerrar(ana);
   |                        --- `ana` se movió aquí
...
46 |     print_i32(ana.saldo);
   |               ^^^^^^^^^ se usa después de haberse movido
   |
   = pista: `Cuenta` no es `Copy`: pásalo por referencia con `&` si quieres seguir usándolo
```

### Intrínsecos

| Función | RV32IM | Mini-MIPS32 y Mini-ARM32 |
|---|---|---|
| `print_i32(i32)`, `print_hex(u32)`, `print_char(u32)` | `ecall` 1, 34 y 11 | escritura en el puerto `0xFC` |
| `print_str("...")` | `ecall` 4 con `.rodata` | error: la BRAM no guarda texto |
| `mmio_read(u32) -> u32`, `mmio_write(u32, u32)` | `lw` / `sw` | solo `0xF0` (interruptores) y `0xFC` (salida) |

Periféricos de `rv32-studio`: pantalla de 64×64 en `0x4000_0000` (`0x00RRGGBB`), `FB_CLEAR` `0x4000_4008`,
`FB_COMMIT` `0x4000_400C`, LED `0x4003_0000`, 7 segmentos `0x4003_0008`, UART `0x4002_0000` y números aleatorios `0x4004_0000`.

## Los tres destinos

| | RV32IM | Mini-MIPS32 | Mini-ARM32 |
|---|---|---|---|
| Simulador | `rv32-studio` | `fpga-studio`, ejemplo 05 | `fpga-studio`, ejemplo 06 |
| Instrucciones | RV32I + M + `ecall` | `add sub and or slt addi lw sw beq j` | `ADD SUB AND ORR MOV CMP LDR STR B BEQ BNE` |
| Programa | hasta 256 KiB | 256 palabras de BRAM | 256 palabras de BRAM |
| Datos | 1 MiB de pila + `.rodata` | 252 palabras estáticas | 252 palabras estáticas |
| Funciones | llamadas y recursión | todo se integra en `main` | todo se integra en `main` |
| Recursión | sí | solo de cola | solo de cola |
| Multiplicar y dividir | `mul`, `div`, `rem` | sumas, o un bucle | sumas, o un bucle |
| Texto | sí | no | no |

En los *soft-cores* la recursión de cola se convierte en bucle y las funciones se integran incluso con `-O0`,
porque no hay pila. Cuando algo no se puede traducir, el diagnóstico explica por qué y qué alternativa hay.

### Llevar el código al simulador

- **`rv32-studio`**: «Copiar salida lista para simulador», pégalo en el editor y ejecútalo. Desde la terminal:
  `compiler-studio compile example:07 -t rv32im -o fractal.s && rv32-studio run fractal.s`.
- **`fpga-studio`**: abre el ejemplo 05 (MIPS) o 06 (ARM), pega el ensamblador en la pestaña «Programa BRAM» y
  pulsa «Ensamblar y cargar en BRAM». El resultado aparece en los LED y en el visualizador. Con `--emit hex` o
  «Copiar hex» obtienes las palabras, una por línea.

## Ejemplos

| | Destinos | Enseña |
|---|---|---|
| 01 Fibonacci | los tres | recursión de cola → bucle |
| 02 Laboratorio del *borrow checker* | los tres | tres errores listos para descomentar |
| 03 Estadísticas de un array | los tres | referencias y eliminación de comprobaciones de índice |
| 04 Matriz ternaria | los tres | `enum` + `match`, sin multiplicaciones |
| 05 Quicksort | RV32IM | recursión real sobre `&mut` |
| 06 Máquina virtual de pila | RV32IM | un intérprete dentro del emulador |
| 07 Conjunto de Julia | RV32IM | pantalla, LED y 7 segmentos |

## Cifras medidas

Con `cargo run --release -p compiler-core --example tabla`; un ciclo por instrucción ejecutada.

<!-- tabla -->
| Ejemplo | Destino | Instrucciones O0 → O2 | Ciclos O0 → O2 | Ciclos | BRAM con O2 |
|---|---|---:|---:|---:|---:|
| `01_fibonacci_tco` | RV32IM | 37 → 17 | 369 → 112 | −70 % | — |
| `01_fibonacci_tco` | Mini-MIPS32 | 16 → 11 | 188 → 124 | −34 % | 11 de 256 (4 %) |
| `01_fibonacci_tco` | Mini-ARM32 | 17 → 12 | 190 → 126 | −34 % | 12 de 256 (5 %) |
| `04_ternary_gemv` | RV32IM | 98 → 54 | 702 → 374 | −47 % | — |
| `04_ternary_gemv` | Mini-MIPS32 | 100 → 64 | 774 → 374 | −52 % | 64 de 256 (25 %) |
| `04_ternary_gemv` | Mini-ARM32 | 139 → 64 | 992 → 387 | −61 % | 64 de 256 (25 %) |
| `06_mini_vm_inception` | RV32IM | 196 → 201 | 4 676 → 2 947 | −37 % | — |
<!-- /tabla -->

## Pruebas

`cargo test --workspace` ejecuta 178 pruebas. Entre ellas hay programas aleatorios que se ejecutan en el intérprete, en
la IR y en los tres emuladores, con y sin optimizar, y deben dar lo mismo. Además, antes de cerrar la versión:

| Comprobación | Alcance | Fallos |
|---|---:|---:|
| Código ejecutado en los binarios reales de `rv32-studio` y `fpga-studio` | 5 774 ejecuciones | 0 |
| Programas aleatorios con la misma salida que con `rustc` | 19 301 programas | 0 |
| Esos programas en los tres destinos y niveles, frente al intérprete | 289 030 ejecuciones | 0 |
| Interfaz en Chromium: resaltado, errores, teclado, pantallas pequeñas | 71 comprobaciones | 0 |
| API y línea de órdenes del ejecutable `--release`, con los siete ejemplos | 45 combinaciones de destino y nivel | 0 |
| Imagen de Docker | compilada y ejecutada, también con `docker compose` | 0 |

Estas campañas se hicieron a mano y no están en `cargo test`. El `.exe` de Windows se compila, pero **no se ha
ejecutado** en ningún Windows. El código para FPGA se ha probado en el simulador, no en una placa.

## Cómo está hecho

```text
fuente → lexer → parser → sema (tipos + borrow checker) → árbol tipado ──→ eval.rs, intérprete de referencia
                                                              │                         ║ ¿idénticos?
                                                              └→ IR → optimizador → backend → vm.rs, emulador
```

- `crates/compiler-core`: biblioteca pura con todas las fases, los emuladores y los ejemplos.
- `crates/compiler-server`: línea de órdenes, API e interfaz incrustada.
- `web/`: HTML, CSS y módulos de JavaScript sin dependencias ni Node.
- `STATE.md`: decisiones de diseño.

```bash
cargo test --workspace
FUZZ=20000 SEED=7 cargo test -p compiler-core --test golden   # campaña larga de programas aleatorios
```
