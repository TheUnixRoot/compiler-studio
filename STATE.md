# STATE — compiler-studio

> Leer este fichero al iniciar cualquier sesión y continuar donde se quedó.

## Hitos

| Hito | Estado |
|------|--------|
| H0 Workspace | hecho |
| H1 Frontend + oráculo | hecho |
| H2 IR + optimizador | hecho |
| H3 Backends + VMs + invariante de oro | hecho |
| H4 Servidor + API + CLI | hecho |
| H5 Web | hecho |
| H6 Empaquetado y CI | hecho |
| H7 Revisión adversarial + README | hecho |

## Decisiones de diseño

- **Memoria de las variables**: `Slot::life` e `Inst::Call::at` son instantes de un reloj que sigue el orden
  del fuente. Dos variables cuyos ámbitos no se solapan pueden compartir sitio (`ir::Layout`, en el marco
  de RV32 y en `dmem`). La vida de una variable cubre todo instante en que pueda usarse un puntero a ella:
  el comprobador de préstamos lo garantiza salvo para `&literal`, que no genera préstamo; por eso su temporal
  vive toda la función, excepto si es directamente un argumento. Al integrar una función se reserva su
  duración completa. `ir::run` comprueba esta regla en las pruebas y `tests/memoria.rs` la ejercita.
- **Orden de los bloques**: uno se coloca cuando ya lo están los que llevan a él, porque el reparto de
  registros usa un único intervalo por registro y un bloque lejano alarga todas las vidas.
- **Presupuestos de los análisis** (`MAX_RANGES`, `MAX_COPIES`): al agotarse no se supone nada; el código es
  correcto, con menos optimización. Una función con más de 16 palabras de variables en memoria no se
  integra en otra recursiva.
- **Destinos reales consultados** (repos públicos del mismo autor): `risc-v` (= `rv32-studio`) y
  `fpga-studio`. Codificaciones, mapa MMIO, `ecall` y límites salen de su código, no de memoria.
  Commits de referencia: `fpga-studio@321d733` (v2 final) y `risc-v@c212762`. El contrato de los
  *soft-cores* está en `examples_hdl/05_mini_mips32.v`, `06_mini_arm32.v` y `src/softcore_asm/`.
- **Aritmética**: `+ - *` y negación envuelven módulo 2^32 (como Rust en `--release`); los
  desplazamientos usan los 5 bits bajos; `i32::MIN / -1 = i32::MIN` y su resto 0 (como `RV32M`).
- **Errores de ejecución** (índice fuera de rango, división por cero): los tres backends emiten la
  comprobación y saltan a `panic_indice` / `panic_division`; el oráculo da el mismo tipo de error.
- **Mini Borrow Checker léxico**: un préstamo guardado en una variable dura hasta el final del ámbito
  de esa variable (más estricto que NLL). Los arrays son `Move` aunque su elemento sea `Copy`.
  - El préstamo de un temporal sin `let` acaba al usarlo; el de un argumento, cuando vuelve la llamada.
  - La guarda de un `match` solo puede leer el valor examinado y lo que captura el patrón (`E0510`).
    El movimiento o el `&mut` del patrón ocurre después, si la guarda se cumple. Una guarda con efectos se
    evalúa una vez por cada alternativa `|` que encaja.
  - Las referencias de los parámetros se tratan como si compartieran una sola vida `'a`.
  - El límite de trabajo (`S0008`) cuenta entradas del estado copiadas o recorridas; además hay como mucho
    `MAX_LOANS` préstamos activos, que es lo que acota la memoria.
- **Relajaciones conocidas respecto a `rustc`**, sin efecto en la ejecución: la vida única de los parámetros,
  `-(-r)` con un entero de tipo aún sin decidir, `return` o `break` como operando y el tipo del valor
  inalcanzable de un bloque suelto (`let v = { return 3; u };`).
- **Referencias en operaciones**: solo se sigue sola una `&` a entero o `bool` en operadores aritméticos, de
  bits, de desplazamiento y unarios, y a la derecha de una asignación compuesta. En lo demás hay que escribir `*r`.
  En `a[i] += r` Rust calcula el lugar antes que `r`; si el índice cambia `r` se rechaza (`S0010`).
- `let _ = lugar;` (`TExprKind::Discard`) evalúa la raíz y los índices sin leer ni mover el valor.
- **Sintaxis**: el parser cuenta las llaves abiertas para recuperarse de un error sin inventar otros.
  Cada `Token` guarda su posición final. El cuerpo de un brazo de `match` sigue la regla de las sentencias.
- **Constantes y tipos** se resuelven bajo demanda (pendiente, en curso, hecho): una longitud puede usar
  otra constante, también un array o un `struct`, y los ciclos dan `E0391` o `E0072`.
  Los tipos se miden en palabras de memoria y en `cells` (valores que contienen).
- **Expresiones que no terminan**: tienen tipo `Ty::Never` y siguen en el árbol. `Ty::Error` significa que
  ya se dio un diagnóstico; si quedara alguno sin errores, sema emite `ICE` y no se genera código.
- Las comprobaciones de un `match` que dependen del tipo entero final se hacen al acabar la función.
- **IR** no SSA con registros virtuales; invariante: todo uso está dominado por alguna definición.
- **Soft-cores**: todo se integra en `main`, sin pila; variables en memoria con dirección estática en
  `dmem`, evitando `0xF0–0xFF` (E/S). MIPS no usa `BNE` ni ARM usa `BMI`/`SUBS`, aunque el hardware
  los tenga: la especificación restringe el repertorio.
- **Valor de retorno de `main`**: `a0` / `$v0` / `r0` al terminar.
- **Fuzz diferencial**: `tests/common` genera programas aleatorios reproducibles;
  `FUZZ=n SEED=s cargo test -p compiler-core --test ir` (o `--test golden`) amplía la campaña.
- **Emuladores**: el de RV32 ensambla el *texto* emitido; los de los soft-cores decodifican las
  *palabras* y rechazan toda instrucción fuera del repertorio. Un ciclo por instrucción.
- **Intérprete**: un agregado es una tira de palabras y las variables de todas las llamadas están en una sola
  pila; una referencia es (variable, palabra). `MAX_HELD` limita los valores que esperan al resto de su
  expresión. No comparte con los backends la bajada a IR ni el reparto de memoria.
- **Límites de una ejecución**: 50 M ciclos, 30 M pasos del intérprete y 20 s. El tiempo agotado, o que el
  cliente se vaya, es `TrapKind::TimeLimit`: un límite de recursos, nunca una discrepancia. Como todo
  cuesta un ciclo, ninguna instrucción puede hacer un trabajo sin límite.
- **RV32**: el tipo de `panic` sale de la última cadena impresa (etiqueta `panic_division_msg`), no de la
  consola, que puede estar recortada.
- **Validación cruzada** (hecha a mano, no está en CI): programas ejecutados en los binarios reales de
  `rv32-studio` y `fpga-studio` (consola, palabras de `imem`, registros finales y LED), sin discrepancias.
- **Constantes en los soft-cores**: `backend/constants.rs` busca la secuencia más corta de sumas y
  duplicaciones; las que se repiten o están en bucles se llevan a la entrada.
- **API**: `/api/compile` y `/api/run` devuelven lo mismo que `--emit json` y `run --json`
  (`report.rs`). El trabajo pesado va a `spawn_blocking` con un semáforo; máximo 50 M ciclos.
  Que el programa no compile no es un error HTTP: `200` con `ok: false` y diagnósticos.
- **Servidor**: bucle de aceptación propio (`serve.rs`) porque `axum::serve` no limita el tiempo de las
  cabeceras. `NoStall` corta las escrituras que pasan 10 s sin avanzar. Los resultados sin enviar tienen un
  presupuesto propio (`MAX_UNSENT`); si uno no cabe se responde 503, sin ocupar un hueco de trabajo.
  Las señales se registran antes de anunciar el servidor. `texts.rs` traduce la ayuda y los errores de clap.
- **Códigos de salida de la CLI**: 1 no compila, 2 uso, 3 error de ejecución, 4 sin verificar.
- **Web**: módulos ES sin dependencias (`web/js`); un color por línea del fuente y `data-src` en cada
  fila de IR/ensamblador/AST para sincronizar. Todo texto del usuario entra como texto, no como HTML.
  Probada con Playwright desde fuera del repositorio (no hay Node en el proyecto).
  - `version` cambia solo si cambian el programa o las opciones; copiar y ejecutar reutilizan el resultado.
  - La insignia de propiedad supone que el comprobador solo actúa si no hay errores anteriores, y el botón
    «Cambiar a RV32IM» aparece si la pista de un error `T…` menciona ese destino.
  - Una ejecución se identifica por su `AbortController`; la respuesta de otra se descarta.
- **Ejecutable Linux distribuible**: estático con musl. Enlazado con la glibc de una distribución
  reciente no arranca en Debian 12.
- **Docker**: la imagen se ha compilado y ejecutado entera. Detrás de un proxy que cambia los certificados hay que dar
  su CA a la etapa de compilación; el `Dockerfile` no lo contempla.
