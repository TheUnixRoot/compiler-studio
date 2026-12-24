// Estado de la aplicación y sincronización entre paneles.
import * as api from "./api.js";
import { Editor } from "./editor.js";
import { showAsm, showIr, copyHex, copyOutput } from "./listing.js";
import { showAst } from "./ast.js";
import { showRun, showIdle } from "./run.js";
import { $, el, number, plural, rich, toast } from "./util.js";

const COLORS = 10;
const DELAY = 350;
const TABS = ["asm", "ir", "ast", "run"];

let examples = [];
let compiled = null;
let executed = null;
/** Cambia con el programa y las opciones: distingue las respuestas que ya no interesan. */
let version = 0;
/** `compiled` corresponde a lo que hay en el editor. */
let fresh = false;
/** `AbortController` de la ejecución en curso. */
let running = null;
let timer;

const editor = new Editor({
  onChange: () => { nameExample(); changed(DELAY); },
  onHover: hover,
  onPick: (line) => reveal(line),
});

const request = () => ({ source: editor.text, target: $("target").value, opt_level: Number($("opt").value) });

/** El programa o las opciones han cambiado: nada de lo mostrado sobre la ejecución sigue valiendo. */
function changed(delay) {
  version++;
  fresh = false;
  executed = null;
  stop();
  badges();
  save();
  clearTimeout(timer);
  timer = setTimeout(compile, delay);
}

async function compile() {
  clearTimeout(timer);
  const mine = version;
  try {
    const r = await api.compile(request());
    if (mine !== version) return null;
    show(r);
    return r;
  } catch (e) {
    if (mine === version) fail(e.message);
    return null;
  }
}

/** Resultado del programa actual, o `null` si no se ha podido compilar. */
const current = () => (fresh ? compiled : compile());
const copier = (copy) => async () => {
  const r = await current();
  if (r) copy(r);
};

async function run() {
  if (running) return;
  const focused = document.activeElement?.getAttribute("role") === "tab";
  select("run");
  // En pantallas estrechas los resultados están debajo del editor.
  $("results").scrollIntoView({ block: "nearest" });
  if (focused) $("tab-run").focus();
  const mine = new AbortController();
  running = mine;
  showExecution();
  try {
    const r = await current();
    if (!r?.ok) return;
    const result = await api.run(request(), mine.signal);
    if (running !== mine) return;
    executed = result;
    badges();
  } catch (e) {
    if (running === mine) toast(e.message);
  } finally {
    if (running === mine) stop();
  }
}

/** Abandona la ejecución en curso, si la hay. */
function stop() {
  running?.abort();
  running = null;
  showExecution();
}

function showExecution() {
  $("run").disabled = running != null;
  $("run").textContent = running ? "Ejecutando…" : "Compilar y Ejecutar";
  if (running) showIdle("Ejecutando…");
  else if (executed) showRun(executed, (line, col) => editor.goto(line, col));
  else if (fresh && !compiled.ok) showIdle("El programa no compila: corrige los errores para poder ejecutarlo.");
  else showIdle("Ejecuta el programa para ver la consola, los registros y la comparación con el intérprete de referencia.", run);
}

/** Un color para cada línea del fuente con código, en el orden en que aparecen. */
function palette(...maps) {
  const lines = [...new Set(maps.flat())].filter((l) => l > 0).sort((a, b) => a - b);
  return new Map(lines.map((l, i) => [l, i % COLORS]));
}

function show(r) {
  compiled = r;
  fresh = true;
  if (!executed) showExecution();
  const colors = palette(r.line_map, r.ir_before_map, r.ir_after_map);
  const alive = new Set(r.line_map);
  const gone = new Set(r.ok ? [...colors.keys()].filter((l) => !alive.has(l)) : []);
  editor.link(r.ok ? new Map([...colors].filter(([l]) => alive.has(l))) : new Map(), gone);
  editor.mark(r.diagnostics);
  problems(r);
  if (r.ok) showAsm(r, colors, copier(copyHex));
  else showEmpty("asm", "No hay ensamblador: revisa los diagnósticos.");
  if (r.ir_before_opt) showIr(r, colors);
  else showEmpty("ir", "No hay IR: el programa no ha superado el análisis.");
  showAst(r, (line, col) => editor.goto(line, col));
  $("copy").disabled = !r.ok;
  badges();
  light();
}

const showEmpty = (tab, message) => $(`view-${tab}`).replaceChildren(el("p", { class: "empty" }, message));

/** No hay respuesta del compilador: lo que se veía era de otro programa. */
function fail(message) {
  compiled = null;
  fresh = false;
  executed = null;
  stop();
  editor.clear();
  for (const tab of ["asm", "ir", "ast"]) showEmpty(tab, "No se ha podido compilar.");
  $("problems").className = "bad";
  $("problems-title").textContent = `No se ha podido compilar: ${message}`;
  $("problems-list").replaceChildren();
  $("copy").disabled = true;
  badges();
  toast(message);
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
  const source = editor.text.replace(/^\ufeff/, "").split("\n");
  const items = list.map((d) => el("button", {
    type: "button",
    class: `problem ${d.severity}`,
    onclick: () => editor.goto(d.span.line, d.span.col),
  },
    el("span", { class: "code" }, `${d.severity === "error" ? "error" : "aviso"}[${d.code}]`), ": ", rich(d.message),
    snippet(d, source),
    d.hint && el("span", { class: "hint" }, rich(d.hint))));
  // Los límites de los soft-cores (`T…`) dicen en la pista si sirve cambiar de destino. Basta un botón.
  if (list.some((d) => d.code.startsWith("T") && d.hint?.includes("RV32IM")) && r.target !== "rv32im") {
    items.unshift(el("button", { class: "btn small fix", style: { "margin-top": "10px" }, onclick: () => { $("target").value = "rv32im"; changed(0); } }, "Cambiar a RV32IM"));
  }
  $("problems-list").replaceChildren(...items);
  showCarets();
}

/** Desplaza cada fragmento hasta que se vea su `^^^`, con algo de lo que tiene a la izquierda. */
function showCarets() {
  for (const pre of document.querySelectorAll(".problem pre")) {
    pre.scrollLeft = 0;
    const [c, b] = [pre.querySelector(".caret").getBoundingClientRect(), pre.getBoundingClientRect()];
    if (c.right > b.right) pre.scrollLeft = Math.min(c.right - b.right + 10, c.left - b.left - 80);
  }
}
// Plegados no tienen medidas.
$("problems").addEventListener("toggle", showCarets);

/** Fragmento del fuente con `^^^`, como `rustc`. */
function snippet(d, source) {
  const parts = [{ span: d.span, message: d.label, main: true }, ...d.secondary].sort((a, b) => a.span.line - b.span.line);
  const pad = String(Math.max(...parts.map((p) => p.span.line))).length;
  const out = el("pre");
  for (const p of parts) {
    const chars = [...(source[p.span.line - 1] ?? "")];
    const from = p.span.col - 1;
    const bytes = p.span.end - p.span.start;
    let n = 0;
    for (let b = 0; b < bytes && from + n < chars.length; n++) b += new TextEncoder().encode(chars[from + n]).length;
    out.append(`${String(p.span.line).padStart(pad)} │ ${chars.join("")}\n${" ".repeat(pad)} │ `,
      // El propio texto, oculto, deja el hueco exacto aunque haya caracteres anchos.
      el("span", { class: "lead" }, chars.slice(0, from).join("")),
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
  light();
}

function light() {
  for (const n of document.querySelectorAll(".view .hot")) n.classList.remove("hot");
  if (hovered) for (const n of document.querySelectorAll(`.view [data-src="${hovered}"]`)) n.classList.add("hot");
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
    if (line(e) && !e.target.closest("button")) editor.reveal(line(e));
  });
}

// --- Controles ------------------------------------------------------------------

function select(tab) {
  for (const id of TABS) {
    $(`tab-${id}`).setAttribute("aria-selected", String(id === tab));
    $(`tab-${id}`).tabIndex = id === tab ? 0 : -1;
    $(`view-${id}`).hidden = id !== tab;
  }
  // `scrollIntoView` movería también la página.
  const strip = $("tabs");
  const [t, s] = [$(`tab-${tab}`).getBoundingClientRect(), strip.getBoundingClientRect()];
  strip.scrollLeft += Math.max(0, t.right - s.right) + Math.min(0, t.left - s.left);
}
TABS.forEach((id, i) => {
  $(`tab-${id}`).addEventListener("click", () => select(id));
  $(`tab-${id}`).addEventListener("keydown", (e) => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
    if (!step) return;
    // Por defecto la flecha desplaza la tira y corta la pestaña.
    e.preventDefault();
    const next = TABS[(i + step + TABS.length) % TABS.length];
    select(next);
    $(`tab-${next}`).focus();
  });
});

$("compile").addEventListener("click", compile);
$("run").addEventListener("click", run);
$("copy").addEventListener("click", copier(copyOutput));
$("target").addEventListener("change", () => changed(0));
$("opt").addEventListener("change", () => changed(0));
$("example").addEventListener("change", (e) => {
  const example = examples.find((x) => x.name === e.target.value);
  if (!example) return;
  editor.replace(example.source);
  // Es un cambio completo: no hace falta esperar a que se siga escribiendo.
  changed(0);
});
addEventListener("keydown", (e) => {
  if (e.key === "F5" && !e.ctrlKey && !e.shiftKey) { e.preventDefault(); run(); }
  else if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); compile(); }
});

const divider = $("divider");
function resize(percent) {
  const left = Math.min(75, Math.max(20, percent));
  $("split").style.setProperty("--left", `${left}%`);
  divider.setAttribute("aria-valuenow", String(Math.round(left)));
}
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
    sessionStorage.setItem(KEY, JSON.stringify(request()));
  } catch { /* Sin almacenamiento, no se conserva. */ }
}
function saved() {
  try {
    return JSON.parse(sessionStorage.getItem(KEY));
  } catch {
    return null;
  }
}

/** Marca el ejemplo que hay en el editor; si se ha modificado, «Código propio». */
function nameExample() {
  $("example").value = examples.find((x) => x.source === editor.text)?.name ?? "";
}

async function start() {
  select("asm");
  showExecution();
  const old = saved();
  if (old) {
    $("target").value = old.target;
    $("opt").value = old.opt_level;
    editor.text = old.source;
    compile();
  }
  try {
    examples = await api.examples();
  } catch (e) {
    toast(e.message);
  }
  $("example").replaceChildren(
    el("option", { value: "", hidden: true }, "Código propio"),
    ...examples.map((e) => el("option", { value: e.name, title: e.description }, `${e.name.slice(0, 2)} · ${e.title}`)));
  // Los ejemplos pueden tardar: lo que ya se haya escrito se queda.
  if (!old && !editor.text) {
    editor.text = examples[0]?.source ?? "fn main() -> i32 {\n    0\n}\n";
    changed(0);
  }
  nameExample();
}
start();
