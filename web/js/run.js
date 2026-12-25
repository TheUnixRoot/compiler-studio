// Pestaña «Ejecución & Verificación».
import { $, el, number, hex } from "./util.js";

export function showIdle(message, onRun) {
  $("view-run").replaceChildren(el("div", { class: "empty" }, message,
    onRun && el("div", {}, el("button", { class: "btn primary", onclick: onRun }, "Compilar y Ejecutar"))));
}

function verdict(r) {
  const detail = r.oracle?.detail;
  const [cls, title, text] = {
    match: ["good", "✓ Verificado: el ensamblador coincide bit a bit con el intérprete de referencia",
      r.trap ? "Los dos se detienen con el mismo error." : "Consola, valor de retorno y periféricos son idénticos."],
    mismatch: ["bad", "✗ El ensamblador no coincide con el intérprete de referencia", `Es un error del compilador: ${detail}.`],
    inconclusive: ["warn", "Sin verificar", `No se ha podido comparar hasta el final (${detail}).`],
  }[r.oracle.status];
  return el("div", { class: `verdict ${cls}` }, title, el("small", {}, text));
}

function screen(b64) {
  const canvas = el("canvas", { width: 64, height: 64, role: "img", "aria-label": "Pantalla de 64×64" });
  const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
  const image = new ImageData(64, 64);
  for (let i = 0; i < 4096; i++) image.data.set([bytes[3 * i], bytes[3 * i + 1], bytes[3 * i + 2], 255], 4 * i);
  canvas.getContext("2d").putImageData(image, 0, 0);
  return canvas;
}

const SEGMENTS = ["M4 2h10l-2 3H6z", "M15 3v11l-3-2V6z", "M15 16v11l-3-3v-6z", "M4 28h10l-2-3H6z", "M3 16v11l3-3v-6z", "M3 3v11l3-2V6z", "M5 15l1-1.5h6L13 15l-1 1.5H6z"];
const DIGITS = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f, 0x77, 0x7c, 0x39, 0x5e, 0x79, 0x71];

/** Visualizador hexadecimal de cuatro cifras. */
function seven(value) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 90 30");
  svg.setAttribute("class", "seven");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", `7 segmentos: ${hex(value & 0xffff, 4)}`);
  for (let i = 0; i < 4; i++) {
    const g = document.createElementNS(ns, "g");
    g.setAttribute("transform", `translate(${5 + i * 21} 0)`);
    const on = DIGITS[(value >> (12 - 4 * i)) & 15];
    SEGMENTS.forEach((d, s) => {
      const p = document.createElementNS(ns, "path");
      p.setAttribute("d", d);
      if ((on >> s) & 1) p.setAttribute("class", "on");
      g.append(p);
    });
    svg.append(g);
  }
  return svg;
}

function board(leds, digits) {
  const lit = [...Array(16).keys()].reverse().map((i) => el("i", { class: (leds >> i) & 1 ? "on" : null, title: `LED ${i}` }));
  return el("div", { class: "board" }, el("div", { class: "leds", role: "img", "aria-label": `LED: ${hex(leds & 0xffff, 4)}` }, lit), seven(digits));
}

export function showRun(r, goto) {
  const soft = r.target !== "rv32im";
  // `port` solo trae los primeros valores.
  const last = r.port_last ?? r.port.at(-1);
  const figure = (label, value, title) => el("div", { title }, el("span", { class: "muted" }, label), el("b", {}, value));
  const peripherals = r.framebuffer_b64 || r.gpio || last != null;
  $("view-run").replaceChildren(el("div", { class: "scroll pad" },
    verdict(r),
    r.trap && el("div", { class: "trap" }, el("b", {}, "Error de ejecución: "), r.trap.message,
      r.trap.line && el("span", {}, " · ", el("button", { class: "btn small", onclick: () => goto(r.trap.line, 1) }, `Ir a la línea ${r.trap.line}`))),
    el("div", { class: "figures" },
      figure("Valor de retorno", r.return_value == null ? "–" : String(r.return_value),
        r.return_value == null ? "main no devuelve ningún valor o no terminó" : `0x${hex(r.return_value >>> 0)}`),
      figure("Ciclos", number(r.cycles), "Un ciclo por instrucción ejecutada"),
      figure("Instrucciones", number(r.stats.instructions))),
    el("div", { class: "result" },
      el("section", {}, el("h3", {}, "Consola"),
        el("pre", { class: "console" }, r.console || el("span", { class: "muted" }, r.uart ? "Nada en la consola" : "El programa no ha escrito nada")),
        r.console_truncated && el("p", { class: "muted" }, "Salida recortada"),
        r.uart && el("h3", {}, "UART"),
        r.uart && el("pre", { class: "console" }, r.uart),
        soft && r.console && el("p", { class: "muted" }, "En la placa, cada valor aparece en los LED y el visualizador (puerto 0xFC).")),
      peripherals && el("section", {},
        el("h3", {}, r.framebuffer_b64 ? `Pantalla 64×64 · ${r.frames === 1 ? "1 fotograma" : `${r.frames} fotogramas`}` : "Placa"),
        r.framebuffer_b64 && screen(r.framebuffer_b64),
        r.gpio && board(r.gpio.leds, r.gpio.seven_seg),
        last != null && board(last, last))),
    el("h3", { class: "regs-title" }, "Registros finales"),
    el("div", { class: "regs" }, r.registers.map((x) =>
      el("div", { class: x.value ? null : "zero", title: String(x.value | 0) }, el("span", {}, x.name), hex(x.value))))));
}
