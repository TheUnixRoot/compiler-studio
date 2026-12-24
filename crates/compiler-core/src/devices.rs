//! Consola y periféricos simulados, comunes al intérprete de referencia y a los emuladores.
//!
//! El mapa de `Platform::Soc` es el de `rv32-studio`; el de `Platform::SoftCore`, el de los
//! procesadores de `fpga-studio`.

use serde::Serialize;

pub const FB_BASE: u32 = 0x4000_0000;
pub const FB_WIDTH: u32 = 0x4000_4000;
pub const FB_HEIGHT: u32 = 0x4000_4004;
pub const FB_CLEAR: u32 = 0x4000_4008;
pub const FB_COMMIT: u32 = 0x4000_400C;
pub const FB_FRAME_COUNT: u32 = 0x4000_4010;
pub const INPUT_STATE: u32 = 0x4001_0000;
pub const INPUT_LAST_KEY: u32 = 0x4001_0004;
pub const UART_TX: u32 = 0x4002_0000;
pub const UART_RX: u32 = 0x4002_0004;
pub const UART_STATUS: u32 = 0x4002_0008;
pub const GPIO_LEDS: u32 = 0x4003_0000;
pub const GPIO_SWITCHES: u32 = 0x4003_0004;
pub const GPIO_SEVEN_SEG: u32 = 0x4003_0008;
pub const RNG_VALUE: u32 = 0x4004_0000;
pub const RNG_SEED: u32 = 0x4004_0004;
const RNG_DEFAULT_SEED: u32 = 0x2545_F491;

/// Interruptores (lectura) y puerto de salida (escritura) de los *soft-cores*.
pub const SOFT_SWITCHES: u32 = 0xF0;
pub const SOFT_OUTPUT: u32 = 0xFC;
/// Las direcciones `0xF0..=0xFF` son de E/S y tapan la memoria de datos.
pub const SOFT_IO: std::ops::RangeInclusive<u32> = 0xF0..=0xFF;

pub const FB_SIDE: usize = 64;
const FB_PIXELS: usize = FB_SIDE * FB_SIDE;
/// Salida que se conserva, igual que en `rv32-studio`.
pub const CONSOLE_LIMIT: usize = 256 * 1024;
const PORT_LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Soc,
    SoftCore,
}

/// Motivo por el que se detiene un programa antes de tiempo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrapKind {
    IndexOutOfBounds,
    DivisionByZero,
    StackOverflow,
    StepLimit,
    /// Se agotó el tiempo real o quien pidió la ejecución ya no la espera.
    TimeLimit,
    BadMmio,
    MemoryFault,
    IllegalInstruction,
}

impl TrapKind {
    pub fn message(self) -> &'static str {
        match self {
            TrapKind::IndexOutOfBounds => "índice fuera de rango",
            TrapKind::DivisionByZero => "división por cero",
            TrapKind::StackOverflow => "desbordamiento de la pila",
            TrapKind::StepLimit => "se alcanzó el límite de pasos sin terminar",
            TrapKind::TimeLimit => "se alcanzó el límite de tiempo sin terminar",
            TrapKind::BadMmio => "acceso a una dirección MMIO que no existe",
            TrapKind::MemoryFault => "acceso a memoria no válido",
            TrapKind::IllegalInstruction => "instrucción no válida",
        }
    }
    /// Depende de los recursos de cada motor y no del programa: no sirve para compararlos.
    pub fn is_resource(self) -> bool {
        matches!(
            self,
            TrapKind::StackOverflow | TrapKind::StepLimit | TrapKind::TimeLimit
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Trap {
    pub kind: TrapKind,
    pub message: String,
    /// Línea del fuente, si se conoce.
    pub line: Option<u32>,
}

impl Trap {
    pub fn new(kind: TrapKind) -> Self {
        Trap {
            kind,
            message: kind.message().to_owned(),
            line: None,
        }
    }
    pub fn at(kind: TrapKind, addr: u32) -> Self {
        Trap {
            message: format!("{}: 0x{addr:08x}", kind.message()),
            ..Trap::new(kind)
        }
    }
    pub fn on_line(mut self, line: u32) -> Self {
        self.line = Some(line).filter(|l| *l > 0);
        self
    }
}

/// Mensaje que imprime un programa RV32 antes de abortar.
pub fn panic_text(kind: TrapKind) -> String {
    format!("\npanic: {}\n", kind.message())
}

/// Cómo se presenta en la consola un valor impreso.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrintKind {
    Int,
    Hex,
    Char,
    /// Escritura directa en el puerto de salida con `mmio_write`.
    Raw,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Devices {
    platform: Platform,
    console: Vec<u8>,
    pub truncated: bool,
    /// Valores escritos en el puerto de salida de los *soft-cores*.
    port: Vec<u32>,
    /// El último de ellos, aunque ya no quepa en `port`.
    port_last: Option<u32>,
    pixels: Vec<u32>,
    committed: Option<Vec<u32>>,
    /// Se ha dibujado algo desde el último `FB_COMMIT`.
    drawn: bool,
    frames: u32,
    /// Se ha escrito en algún registro de la pantalla.
    pub screen_used: bool,
    pub gpio_used: bool,
    pub leds: u32,
    pub seven_seg: u32,
    uart: Vec<u8>,
    rng: u32,
}

impl Devices {
    pub fn new(platform: Platform) -> Self {
        Devices {
            platform,
            console: Vec::new(),
            truncated: false,
            port: Vec::new(),
            port_last: None,
            pixels: Vec::new(),
            committed: None,
            drawn: false,
            frames: 0,
            screen_used: false,
            gpio_used: false,
            leds: 0,
            seven_seg: 0,
            uart: Vec::new(),
            rng: RNG_DEFAULT_SEED,
        }
    }
    pub fn platform(&self) -> Platform {
        self.platform
    }
    pub fn console(&self) -> String {
        String::from_utf8_lossy(&self.console).into_owned()
    }
    pub fn uart(&self) -> String {
        String::from_utf8_lossy(&self.uart).into_owned()
    }
    pub fn port(&self) -> &[u32] {
        &self.port
    }
    pub fn port_last(&self) -> Option<u32> {
        self.port_last
    }
    pub fn frames(&self) -> u32 {
        self.frames
    }

    /// Lo que muestra la pantalla: el último fotograma confirmado o, si no se usa `FB_COMMIT`,
    /// lo dibujado hasta ahora. `None` si el programa no la toca.
    pub fn screen(&self) -> Option<Vec<u32>> {
        if !self.screen_used {
            return None;
        }
        let mut px = self
            .committed
            .clone()
            .unwrap_or_else(|| self.pixels.clone());
        px.resize(FB_PIXELS, 0);
        Some(px)
    }

    /// Bytes que aún caben en la consola.
    pub fn console_room(&self) -> usize {
        CONSOLE_LIMIT - self.console.len()
    }

    fn push(&mut self, bytes: &[u8]) {
        let room = self.console_room();
        self.truncated |= bytes.len() > room;
        self.console
            .extend_from_slice(&bytes[..bytes.len().min(room)]);
    }

    pub fn print(&mut self, kind: PrintKind, v: u32) {
        match kind {
            PrintKind::Int => self.push((v as i32).to_string().as_bytes()),
            PrintKind::Hex => self.push(format!("0x{v:08x}").as_bytes()),
            PrintKind::Char => self.push(&[v as u8]),
            PrintKind::Raw => {}
        }
        if self.platform == Platform::SoftCore {
            self.port_last = Some(v);
            if self.port.len() < PORT_LIMIT {
                self.port.push(v);
            }
        }
    }
    pub fn print_bytes(&mut self, s: &[u8]) {
        self.push(s);
    }
    /// El programa aborta: en RV32 lo anuncia por la consola.
    pub fn panic(&mut self, kind: TrapKind) {
        if self.platform == Platform::Soc {
            self.push(panic_text(kind).as_bytes());
        }
    }

    pub fn read(&mut self, addr: u32) -> Result<u32, Trap> {
        let bad = Err(Trap::at(TrapKind::BadMmio, addr));
        if addr % 4 != 0 {
            return bad;
        }
        if self.platform == Platform::SoftCore {
            // No hay interruptores que tocar: están todos a cero.
            return if SOFT_IO.contains(&addr) { Ok(0) } else { bad };
        }
        Ok(match addr {
            FB_BASE..FB_WIDTH => {
                let i = ((addr - FB_BASE) / 4) as usize;
                self.pixels.get(i).copied().unwrap_or(0)
            }
            FB_WIDTH | FB_HEIGHT => FB_SIDE as u32,
            FB_FRAME_COUNT => self.frames,
            INPUT_STATE | INPUT_LAST_KEY | UART_RX | GPIO_SWITCHES => 0,
            UART_STATUS => 1,
            GPIO_LEDS => self.leds,
            GPIO_SEVEN_SEG => self.seven_seg,
            // Registros de solo escritura: leen cero.
            FB_CLEAR | FB_COMMIT | UART_TX | RNG_SEED => 0,
            RNG_VALUE => {
                let mut x = self.rng;
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                self.rng = x;
                x
            }
            _ => return bad,
        })
    }

    pub fn write(&mut self, addr: u32, v: u32) -> Result<(), Trap> {
        let bad = Err(Trap::at(TrapKind::BadMmio, addr));
        if addr % 4 != 0 {
            return bad;
        }
        if self.platform == Platform::SoftCore {
            return match addr {
                SOFT_OUTPUT => {
                    self.print(PrintKind::Raw, v);
                    Ok(())
                }
                // El resto de la ventana de E/S ignora las escrituras.
                a if SOFT_IO.contains(&a) => Ok(()),
                _ => bad,
            };
        }
        match addr {
            FB_BASE..FB_WIDTH => {
                self.screen_used = true;
                self.drawn = true;
                self.pixels.resize(FB_PIXELS, 0);
                if let Some(p) = self.pixels.get_mut(((addr - FB_BASE) / 4) as usize) {
                    *p = v;
                }
            }
            FB_CLEAR => {
                self.screen_used = true;
                // Sin pedir memoria nueva: un programa puede hacerlo millones de veces.
                self.drawn = true;
                self.pixels.resize(FB_PIXELS, v);
                self.pixels.fill(v);
            }
            FB_COMMIT => {
                self.screen_used = true;
                self.pixels.resize(FB_PIXELS, 0);
                self.frames = self.frames.wrapping_add(1);
                if self.drawn || self.committed.is_none() {
                    self.committed
                        .get_or_insert_with(Vec::new)
                        .clone_from(&self.pixels);
                    self.drawn = false;
                }
            }
            UART_TX => {
                if self.uart.len() < CONSOLE_LIMIT {
                    self.uart.push(v as u8);
                }
            }
            GPIO_LEDS => {
                self.gpio_used = true;
                self.leds = v & 0xFFFF;
            }
            GPIO_SEVEN_SEG => {
                self.gpio_used = true;
                self.seven_seg = v;
            }
            RNG_SEED => self.rng = if v == 0 { RNG_DEFAULT_SEED } else { v },
            _ => return bad,
        }
        Ok(())
    }
}

/// ¿Existe este registro? `Err` explica por qué no sirve una dirección constante.
pub fn check_address(platform: Platform, addr: u32, write: bool) -> Result<(), String> {
    if addr % 4 != 0 {
        return Err("la dirección debe ser múltiplo de 4".into());
    }
    if platform == Platform::SoftCore {
        return if SOFT_IO.contains(&addr) {
            Ok(())
        } else {
            Err("los soft-cores solo tienen E/S en 0xF0 (interruptores) y 0xFC (salida)".into())
        };
    }
    let ok = match addr {
        FB_BASE..FB_WIDTH | GPIO_LEDS | GPIO_SEVEN_SEG => true,
        FB_WIDTH | FB_HEIGHT | FB_FRAME_COUNT | INPUT_STATE | INPUT_LAST_KEY | UART_RX
        | UART_STATUS | GPIO_SWITCHES | RNG_VALUE => {
            if write {
                return Err("este registro es de solo lectura".into());
            }
            true
        }
        FB_CLEAR | FB_COMMIT | UART_TX | RNG_SEED => true,
        0x0200_0000..=0x0200_FFFF => {
            return Err(
                "el temporizador CLINT depende de los ciclos y no se emula aquí; \
                 funcionará en rv32-studio"
                    .into(),
            )
        }
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err("no hay ningún periférico de rv32-studio en esa dirección".into())
    }
}

/// Resultado de ejecutar un programa en cualquiera de los motores.
#[derive(Clone, Debug)]
pub struct Outcome {
    /// Valor devuelto por `main` (0 si no devuelve nada). No es válido si hay `trap`.
    pub ret: i32,
    pub trap: Option<Trap>,
    /// Pasos del intérprete o ciclos del procesador.
    pub steps: u64,
    pub devices: Devices,
}

/// Comparación de dos ejecuciones.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "status", content = "detail")]
pub enum Verdict {
    Match,
    Mismatch(String),
    /// Alguno agotó sus recursos: no se puede concluir nada.
    Inconclusive(String),
}

impl Outcome {
    /// Compara todo lo observable con el intérprete de referencia.
    pub fn compare(&self, oracle: &Outcome) -> Verdict {
        let kind = |o: &Outcome| o.trap.as_ref().map(|t| t.kind);
        let (a, b) = (kind(self), kind(oracle));
        if let Some(k) = [a, b].into_iter().flatten().find(|k| k.is_resource()) {
            if a == b {
                return Verdict::Inconclusive(k.message().to_owned());
            }
            let who = if b == Some(k) {
                "el intérprete"
            } else {
                "el emulador"
            };
            return Verdict::Inconclusive(format!("{who}: {}", k.message()));
        }
        if a != b {
            let show = |k: Option<TrapKind>| k.map_or("termina bien", TrapKind::message);
            return Verdict::Mismatch(format!(
                "el emulador {}, el intérprete {}",
                show(a),
                show(b)
            ));
        }
        if a.is_none() && self.ret != oracle.ret {
            return Verdict::Mismatch(format!(
                "valor de retorno {} en lugar de {}",
                self.ret, oracle.ret
            ));
        }
        let (d, o) = (&self.devices, &oracle.devices);
        let what = if d.console != o.console {
            "la consola"
        } else if d.port != o.port || d.port_last != o.port_last {
            "el puerto de salida"
        } else if d.screen() != o.screen() || d.frames != o.frames {
            "la pantalla"
        } else if (d.leds, d.seven_seg) != (o.leds, o.seven_seg) {
            "los LED o el visualizador"
        } else if d.uart != o.uart || d.rng != o.rng {
            "la UART o el generador aleatorio"
        } else {
            return Verdict::Match;
        };
        Verdict::Mismatch(format!("{what} no coincide"))
    }
}
