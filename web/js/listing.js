// Pestañas de ensamblador y de IR.
import { $, el, number, hex, segmented, copy, toast } from "./util.js";
import * as highlight from "./highlight.js";

/** Cada fila son varios nodos: con cientos de miles, el navegador se bloquea y agota la memoria. */
const MAX_ROWS = 4000;

/** Filas con la línea del fuente en `data-src`. Copiar usa siempre el texto completo. */
function listing(lines, map, colors, paint, extra = () => []) {
  const box = el("div", { class: "listing" });
  lines.slice(0, MAX_ROWS).forEach((text, i) => {
    const src = map[i] ?? 0;
    const c = colors.get(src);
    const code = el("span");
    code.innerHTML = paint(text); // `highlight` escapa el texto.
    box.append(el("div", { class: c == null ? null : `linked c${c}`, "data-src": src || null }, extra(i), code));
  });
  if (lines.length > MAX_ROWS) box.append(el("p", { class: "pad muted" }, `Se muestran ${number(MAX_ROWS)} de ${number(lines.length)} líneas`));
  return box;
}

const split = (text) => text.replace(/\n$/, "").split("\n");

let asmMode = "asm";

export function showAsm(r, colors, onCopyHex) {
  const s = r.stats;
  const words = r.bram_hex ? split(r.bram_hex) : null;
  const saved = s.baseline_instructions - s.instructions;
  const percent = Math.round((100 * Math.abs(saved)) / s.baseline_instructions);
  const lines = split(r.assembly);
  const body = el("div", { class: "scroll" });
  const paint = () => {
    const raw = asmMode === "hex" && words;
    const addr = (i) => {
      const a = r.addresses[i];
      return [
        el("span", { class: "a" }, a == null ? "" : hex(a * (raw ? 1 : 4), 3)),
        raw && el("span", { class: "h" }, a == null ? "" : words[a]),
      ].filter(Boolean);
    };
    body.replaceChildren(listing(lines, r.line_map, colors, highlight.asm, addr));
  };
  paint();
  $("view-asm").replaceChildren(
    el("div", { class: "stats" },
      el("span", {}, el("b", {}, number(s.instructions)), s.instructions === 1 ? " instrucción" : " instrucciones"),
      r.opt_level > 0 && saved !== 0 && el("span", { class: saved > 0 ? "save" : "muted" },
        `${saved > 0 ? "−" : "+"}${number(Math.abs(saved))} (${percent} %) respecto a -O0`),
      s.bram_words == null
        ? el("span", {}, "Marco de pila ", el("b", {}, number(s.stack_bytes)), " bytes")
        : bram(s),
      el("span", { title: s.register_names.join(", ") }, "Registros ", el("b", {}, String(s.registers))),
      words && el("span", { class: "spacer" }),
      words && segmented("Vista", [["asm", "Ensamblador"], ["hex", "Volcado hex"]], asmMode, (m) => { asmMode = m; paint(); }),
      words && el("button", { class: "btn small", onclick: onCopyHex }, "Copiar hex")),
    body);
}

function bram(s) {
  const { bram_words: n, bram_capacity: max, bram_small: small } = s;
  const cls = n > max ? "meter over" : n > small ? "meter mid" : "meter";
  return el("div", { class: "bram" },
    el("span", {}, "BRAM ", el("b", {}, `${n <= small ? `${n}/${small} · ` : ""}${n}/${max}`)),
    el("div", { class: cls, role: "img", "aria-label": `${n} de ${max} palabras`, title: `Marca: ${small} palabras. Total: ${max}` },
      el("i", { style: { width: `${Math.min(100, (100 * n) / max)}%` } }), el("u")),
    n > max && el("span", { class: "badge bad" }, "No cabe"));
}

let irMode = "both";

export function showIr(r, colors) {
  const o = r.opt_stats;
  const panes = el("div", { class: "ir" });
  const paint = () => panes.replaceChildren(...[
    ["before", "Recién generada", r.ir_before_opt, r.ir_before_map, o.before],
    ["after", `Tras -O${r.opt_level}`, r.ir_after_opt, r.ir_after_map, o.after],
  ].filter(([id]) => irMode === "both" || irMode === id).map(([, title, text, map, n]) =>
    el("section", {},
      el("h3", {}, `${title} `, el("span", { class: "muted" }, `· ${number(n)} instrucciones`)),
      el("div", { class: "scroll" }, listing(split(text), map, colors, highlight.ir)))));
  paint();
  const useful = o.passes.filter((p) => p.changes > 0);
  $("view-ir").replaceChildren(
    el("div", { class: "stats" },
      el("span", {}, "IR: ", el("b", {}, `${number(o.before)} → ${number(o.after)}`), " instrucciones"),
      el("span", { class: "spacer" }),
      segmented("Vista", [["both", "Ambas"], ["before", "Antes"], ["after", "Después"]], irMode, (m) => { irMode = m; paint(); })),
    el("div", { class: "passes" }, useful.length
      ? useful.map((p) => el("span", {
          class: "badge",
          title: `${number(p.removed)} instrucciones menos, en ${p.runs} pasadas`,
        }, `${p.name} `, el("b", {}, `×${number(p.changes)}`)))
      : el("span", { class: "muted" }, r.opt_level === 0 ? "Con -O0 no se optimiza" : "No había nada que optimizar")),
    panes);
}

export function copyHex(r) {
  if (!r.bram_hex) return toast(r.ok ? "Este destino no tiene volcado hex" : "No hay nada que copiar: corrige antes los errores");
  copy(r.bram_hex, `${split(r.bram_hex).length} palabras copiadas, una por línea, para cargar en imem`);
}

export function copyOutput(r) {
  if (!r.ok) return toast("No hay nada que copiar: corrige antes los errores");
  const where = {
    rv32im: "pégalo en el editor de rv32-studio y ejecútalo",
    "mini-mips": "en fpga-studio, ejemplo 05 (Mini-MIPS32), pestaña «Programa BRAM»",
    "mini-arm": "en fpga-studio, ejemplo 06 (Mini-ARM32), pestaña «Programa BRAM»",
  }[r.target];
  copy(r.assembly, `Ensamblador copiado: ${where}`);
}
