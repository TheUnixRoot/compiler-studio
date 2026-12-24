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
| H7 Revisión adversarial + README | en curso |

## Decisiones de diseño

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
- **IR** no SSA con registros virtuales; invariante: todo uso está dominado por alguna definición.
- **Soft-cores**: todo se integra en `main`, sin pila; variables en memoria con dirección estática en
  `dmem`, evitando `0xF0–0xFF` (E/S). MIPS no usa `BNE` ni ARM usa `BMI`/`SUBS`, aunque el hardware
  los tenga: la especificación restringe el repertorio.
- **Valor de retorno de `main`**: `a0` / `$v0` / `r0` al terminar.
- **Fuzz diferencial**: `tests/common` genera programas aleatorios reproducibles;
  `FUZZ=n SEED=s cargo test -p compiler-core --test ir` (o `--test golden`) amplía la campaña.
- **Emuladores**: el de RV32 ensambla el *texto* emitido; los de los soft-cores decodifican las
  *palabras* y rechazan toda instrucción fuera del repertorio. Un ciclo por instrucción.
- **Validación cruzada de H3** (hecha a mano, no está en CI): 507 programas ejecutados en los binarios
  reales de `rv32-studio` y `fpga-studio` (consola, palabras de `imem`, registros finales y LED),
  sin discrepancias.
- **Constantes en los soft-cores**: `backend/constants.rs` busca la secuencia más corta de sumas y
  duplicaciones; las que se repiten o están en bucles se llevan a la entrada.
- **API**: `/api/compile` y `/api/run` devuelven lo mismo que `--emit json` y `run --json`
  (`report.rs`). El trabajo pesado va a `spawn_blocking` con un semáforo; máximo 50 M ciclos.
  Que el programa no compile no es un error HTTP: `200` con `ok: false` y diagnósticos.
- **Códigos de salida de la CLI**: 1 no compila, 2 uso, 3 error de ejecución, 4 sin verificar.
- **Web**: módulos ES sin dependencias (`web/js`); un color por línea del fuente y `data-src` en cada
  fila de IR/ensamblador/AST para sincronizar. Todo texto del usuario entra como texto, no como HTML.
  Probada con Playwright desde fuera del repositorio (no hay Node en el proyecto).
- **Ejecutable Linux distribuible**: estático con musl. Enlazado con la glibc de una distribución
  reciente no arranca en Debian 12.
- **Docker**: en el entorno de desarrollo Docker Hub está bloqueado; se probó la etapa de ejecución
  (distroless) con el binario ya compilado y las instrucciones de la etapa de compilación por separado.
