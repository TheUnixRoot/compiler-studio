//! Mensajes en español para los errores que redactan en inglés el sistema y `clap`.

use clap::error::{ContextKind, ContextValue, ErrorKind};
use std::error::Error;
use std::io;

/// Causa de un error de entrada o salida.
pub fn io_cause(e: &io::Error) -> String {
    use io::ErrorKind as K;
    let text = match e.kind() {
        K::NotFound => "no existe el fichero o la carpeta",
        K::PermissionDenied => "permiso denegado",
        K::IsADirectory => "es una carpeta",
        K::NotADirectory => "una parte de la ruta no es una carpeta",
        K::StorageFull => "no queda espacio en el disco",
        K::ReadOnlyFilesystem => "el disco es de solo lectura",
        K::InvalidInput | K::InvalidFilename => "el nombre no es válido",
        K::BrokenPipe => "el programa que leía la salida la ha cerrado",
        K::AddrInUse => "el puerto está ocupado",
        K::AddrNotAvailable => "la dirección no es de esta máquina",
        K::ConnectionRefused => "conexión rechazada",
        K::ConnectionReset | K::ConnectionAborted => "conexión interrumpida",
        K::TimedOut | K::WouldBlock => "se agotó el tiempo de espera",
        _ => {
            return match e.raw_os_error() {
                Some(code) => format!("error {code} del sistema"),
                None => "error del sistema".to_owned(),
            }
        }
    };
    text.to_owned()
}

/// Ayuda de `clap` con sus rótulos en español. El orden importa: lo más largo va antes.
pub fn help(text: &str) -> String {
    let labels = [
        ("Usage:", "Uso:"),
        ("Commands:", "Órdenes:"),
        ("Arguments:", "Argumentos:"),
        ("Options:", "Opciones:"),
        ("[OPTIONS]", "[OPCIONES]"),
        ("[COMMAND]", "[ORDEN]"),
        ("[default: ", "[por defecto: "),
        ("[possible values: ", "[valores: "),
        ("Possible values:", "Valores posibles:"),
        (
            "Print this message or the help of the given subcommand(s)",
            "Muestra esta ayuda o la de una orden",
        ),
        (
            "Print help (see more with '--help')",
            "Muestra esta ayuda (más detalles con `--help`)",
        ),
        (
            "Print help (see a summary with '-h')",
            "Muestra esta ayuda (resumen con `-h`)",
        ),
        ("Print help", "Muestra esta ayuda"),
        ("Print version", "Muestra la versión"),
    ];
    labels
        .iter()
        .fold(text.to_owned(), |t, (en, es)| t.replace(en, es))
}

/// Explica un error en los argumentos de la línea de órdenes.
pub fn usage(e: &clap::Error) -> String {
    let get = |kind| match e.get(kind) {
        Some(ContextValue::String(s)) => s.clone(),
        Some(ContextValue::Strings(v)) => v.join(", "),
        _ => String::new(),
    };
    let arg = get(ContextKind::InvalidArg);
    let value = get(ContextKind::InvalidValue);
    let what = match e.kind() {
        ErrorKind::MissingRequiredArgument => format!("falta {arg}"),
        ErrorKind::InvalidValue if value.is_empty() => format!("falta el valor de {arg}"),
        ErrorKind::InvalidValue => format!(
            "`{value}` no sirve para {arg}; los valores posibles son: {}",
            get(ContextKind::ValidValue)
        ),
        // La causa la escriben nuestras funciones de análisis.
        ErrorKind::ValueValidation => {
            let why = e.source().map(|s| format!(": {s}")).unwrap_or_default();
            format!("`{value}` no sirve para {arg}{why}")
        }
        ErrorKind::UnknownArgument => format!("no se esperaba `{arg}`"),
        ErrorKind::InvalidSubcommand => {
            format!(
                "no existe la orden `{}`",
                get(ContextKind::InvalidSubcommand)
            )
        }
        ErrorKind::ArgumentConflict => format!("{arg} está repetido o sobra"),
        ErrorKind::TooManyValues => format!("sobra el valor `{value}` de {arg}"),
        ErrorKind::InvalidUtf8 => "hay un argumento que no es texto UTF-8".to_owned(),
        _ => "los argumentos no son válidos".to_owned(),
    };
    format!("{what}. Consulta el uso con --help")
}
