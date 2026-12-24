// Estado de la aplicación y sincronización entre paneles.
import * as api from "./api.js";
import { Editor } from "./editor.js";
import { showAsm, showIr, copyOutput } from "./listing.js";
import { showAst } from "./ast.js";
import { showRun, showIdle } from "./run.js";
import { $, el, number, plural, rich, toast } from "./util.js";

const COLORS = 10;
const DELAY = 350;
const TABS = ["asm", "ir", "ast", "run"];
const RV32_ONLY = new Set(["T0001", "T0003", "T0005", "T0006"]);

let examples = [];
let compiled = null;
let executed = null;
/** Distingue la última petición de las que ya no interesan. */
let version = 0;
let timer;

const editor = new Editor({
  onChange: () => { $("example").value = ""; changed(DELAY); },
  onHover: hover,
  onPick: (line) => reveal(line),
});

const request = () => ({ source: editor.text, target: $("target").value, opt_level: Number($("opt").value) });

/** El programa o las opciones han cambiado: nada de lo mostrado sobre la ejecución sigue valiendo. */
function changed(delay) {
  version++;
  executed = null;
  showIdle(run);
  badges();
  save();
  clearTimeout(timer);
  timer = setTimeout(compile, delay);
}

async function compile() {
  clearTimeout(timer);
  const mine = ++version;
  try {
    const r = await api.compile(request());
    if (mine === version) show(r);
    return mine === version ? r : null;
  } catch (e) {
    if (mine === version) toast(e.message);
    return null;
  }
}

async function run() {
  const focused = document.activeElement?.getAttribute("role") === "tab";
  select("run");
  if (focused) $("tab-run").focus();
  busy(true);
  try {
    const r = await compile();
    if (!r) return;
    if (!r.ok) return showIdle(null, "El programa no compila: corrige los errores para poder ejecutarlo.");
    const mine = version;
    const result = await api.run(request());
    if (mine !== version) return;
    executed = result;
    showRun(result, (line, col) => editor.goto(line, col));
    badges();
  } catch (e) {
    toast(e.message);
  } finally {
    busy(false);
  }
}

function busy(on) {
  $("run").disabled = on;
  $("run").textContent = on ? "Ejecutando…" : "Compilar y Ejecutar";
}

/** Un color para cada línea del fuente con código, en el orden en que aparecen. */
function palette(...maps) {
  const lines = [...new Set(maps.flat())].filter((l) => l > 0).sort((a, b) => a - b);
  return new Map(lines.map((l, i) => [l, i % COLORS]));
}

function show(r) {
  compiled = r;
  executed = null;
  showIdle(r.ok ? run : null, r.ok ? undefined : "El programa no compila: corrige los errores para poder ejecutarlo.");
  const colors = palette(r.line_map, r.ir_before_map, r.ir_after_map);
  const alive = new Set(r.line_map);
  const gone = new Set(r.ok ? [...colors.keys()].filter((l) => !alive.has(l)) : []);
  editor.link(r.ok ? new Map([...colors].filter(([l]) => alive.has(l))) : new Map(), gone);
  editor.mark(r.diagnostics);
  problems(r);
  if (r.ok) showAsm(r, colors);
  else $("view-asm").replaceChildren(el("p", { class: "empty" }, "No hay ensamblador: revisa los diagnósticos."));
  if (r.ir_before_opt) showIr(r, colors);
  else $("view-ir").replaceChildren(el("p", { class: "empty" }, "No hay IR: el programa no ha superado el análisis."));
  showAst(r, (line, col) => editor.goto(line, col));
  $("copy").disabled = !r.ok;
  badges();
}

function badges() {
  const r = compiled;
  const s = r?.stats;
  const errors = r?.diagnostics.filter((d) => d.severity === "error").length;
  const badge = (cls, ...text) => el("span", { class: `badge ${cls}` }, ...text);
  $("badges").replaceChildren(...[
    errors > 0 && badge("bad", plural(errors, "error", "errores")),
    s && badge("", "Instrucciones ", el("b", {}, number(s.instructions))),
    executed && badge("", "Ciclos ", el("b", {}, number(executed.cycles))),
    s?.bram_words != null && badge(s.bram_words > s.bram_capacity ? "bad" : "", "BRAM ", el("b", {}, `${s.bram_words}/${s.bram_capacity}`)),
    executed && (executed.oracle_match
      ? badge("good", "✓ Oráculo OK")
      : executed.oracle.status === "mismatch" ? badge("bad", "✗ Oráculo") : badge("warn", "Sin verificar")),
  ].filter(Boolean));
}

function problems(r) {
  const list = r.diagnostics;
  const errors = list.filter((d) => d.severity === "error").length;
  const warnings = list.length - errors;
  const title = [errors && plural(errors, "error", "errores"), warnings && plural(warnings, "aviso", "avisos")].filter(Boolean).join(" y ");
  $("problems").className = errors ? "bad" : warnings ? "warn" : "";
  $("problems-title").textContent = title || "✓ Sin errores ni avisos";
  if (errors) $("problems").open = true;
  const source = editor.text.split("\n");
  const items = list.map((d) => el("button", {
    type: "button",
    class: `problem ${d.severity}`,
    onclick: () => editor.goto(d.span.line, d.span.col),
  },
    el("span", { class: "code" }, `${d.severity === "error" ? "error" : "aviso"}[${d.code}]`), ": ", rich(d.message),
    snippet(d, source),
    d.hint && el("span", { class: "hint" }, rich(d.hint))));
  // Con varios errores del destino basta un botón.
  if (list.some((d) => RV32_ONLY.has(d.code)) && r.target !== "rv32im") {
    items.unshift(el("button", { class: "btn small fix", style: { "margin-top": "10px" }, onclick: () => { $("target").value = "rv32im"; changed(0); } }, "Cambiar a RV32IM"));
  }
  $("problems-list").replaceChildren(...items);
}

/** Fragmento del fuente con `^^^`, como `rustc`. */
function snippet(d, source) {
  const parts = [{ span: d.span, message: d.label, main: true }, ...d.secondary].sort((a, b) => a.span.line - b.span.line);
  const pad = String(Math.max(...parts.map((p) => p.span.line))).length;
  const out = el("pre");
  for (const p of parts) {
    const chars = [...(source[p.span.line - 1] ?? "")];
    const from = p.span.col - 1;
    const lead = chars.slice(0, from).map((c) => (c === "\t" ? c : " ")).join("");
    const bytes = p.span.end - p.span.start;
    let n = 0;
    for (let b = 0; b < bytes && from + n < chars.length; n++) b += new TextEncoder().encode(chars[from + n]).length;
    out.append(`${String(p.span.line).padStart(pad)} │ ${chars.join("")}\n${" ".repeat(pad)} │ ${lead}`,
      el("span", { class: p.main ? "caret" : "side" }, `${(p.main ? "^" : "-").repeat(Math.max(1, n))} ${p.message}`), "\n");
  }
  return out;
}

// --- Resaltado sincronizado ---------------------------------------------------

let hovered = 0;
function hover(line) {
  if (line === hovered) return;
  hovered = line;
  editor.hot(line);
  for (const n of document.querySelectorAll(".view .hot")) n.classList.remove("hot");
  if (line) for (const n of document.querySelectorAll(`.view [data-src="${line}"]`)) n.classList.add("hot");
}

/** Muestra en los listados visibles la primera línea que corresponde a `line`. */
function reveal(line) {
  for (const box of document.querySelectorAll(".view:not([hidden]) .scroll, .view:not([hidden]) .two > *")) {
    const row = box.querySelector(`[data-src="${line}"]:not([hidden])`);
    if (!row) continue;
    const [a, b] = [row.getBoundingClientRect(), box.getBoundingClientRect()];
    if (a.top < b.top || a.bottom > b.bottom) box.scrollTop += a.top - b.top - box.clientHeight / 3;
  }
}

for (const id of TABS) {
  const view = $(`view-${id}`);
  const line = (e) => Number(e.target.closest?.("[data-src]")?.dataset.src ?? 0);
  view.addEventListener("mouseover", (e) => hover(line(e)));
  view.addEventListener("mouseleave", () => hover(0));
  view.addEventListener("click", (e) => {
    if (line(e) && e.target.tagName !== "BUTTON") editor.reveal(line(e));
  });
}

// --- Controles ------------------------------------------------------------------

function select(tab) {
  for (const id of TABS) {
    $(`tab-${id}`).setAttribute("aria-selected", String(id === tab));
    $(`tab-${id}`).tabIndex = id === tab ? 0 : -1;
    $(`view-${id}`).hidden = id !== tab;
  }
}
TABS.forEach((id, i) => {
  $(`tab-${id}`).addEventListener("click", () => select(id));
  $(`tab-${id}`).addEventListener("keydown", (e) => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
    if (!step) return;
    const next = TABS[(i + step + TABS.length) % TABS.length];
    select(next);
    $(`tab-${next}`).focus();
  });
});

$("compile").addEventListener("click", compile);
$("run").addEventListener("click", run);
$("copy").addEventListener("click", async () => copyOutput(await compile()));
$("target").addEventListener("change", () => changed(0));
$("opt").addEventListener("change", () => changed(0));
$("example").addEventListener("change", (e) => {
  const example = examples.find((x) => x.name === e.target.value);
  if (!example) return;
  editor.text = example.source;
  changed(0);
});
addEventListener("keydown", (e) => {
  if (e.key === "F5" && !e.ctrlKey && !e.shiftKey) { e.preventDefault(); if (!$("run").disabled) run(); }
  else if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); compile(); }
});

const divider = $("divider");
const resize = (percent) => $("split").style.setProperty("--left", `${Math.min(75, Math.max(20, percent))}%`);
divider.addEventListener("pointerdown", (e) => {
  divider.setPointerCapture(e.pointerId);
  divider.classList.add("drag");
});
divider.addEventListener("pointermove", (e) => {
  if (divider.classList.contains("drag")) resize((100 * e.clientX) / innerWidth);
});
for (const end of ["pointerup", "pointercancel"]) divider.addEventListener(end, () => divider.classList.remove("drag"));
divider.addEventListener("keydown", (e) => {
  const step = { ArrowRight: 2, ArrowLeft: -2 }[e.key];
  if (step) resize((100 * divider.offsetLeft) / innerWidth + step);
});

// Recargar la página conserva lo que se estaba escribiendo.
const KEY = "compiler-studio";
function save() {
  try {
    sessionStorage.setItem(KEY, JSON.stringify({ ...request(), example: $("example").value }));
  } catch { /* Sin almacenamiento, no se conserva. */ }
}
function saved() {
  try {
    return JSON.parse(sessionStorage.getItem(KEY));
  } catch {
    return null;
  }
}

async function start() {
  select("asm");
  showIdle(run);
  const old = saved();
  try {
    examples = await api.examples();
  } catch (e) {
    toast(e.message);
  }
  $("example").replaceChildren(
    el("option", { value: "", hidden: true }, "Código propio"),
    ...examples.map((e) => el("option", { value: e.name, title: e.description }, `${e.name.slice(0, 2)} · ${e.title}`)));
  if (old) {
    $("target").value = old.target;
    $("opt").value = old.opt_level;
  }
  $("example").value = old ? old.example : examples[0]?.name ?? "";
  editor.text = old ? old.source : examples[0]?.source ?? "fn main() -> i32 {\n    0\n}\n";
  await compile();
}
start();
