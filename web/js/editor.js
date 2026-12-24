// Editor: <textarea> transparente sobre el texto coloreado.
import { $, el } from "./util.js";
import { rust } from "./highlight.js";

const ROW = 20;
const PAD = 10;

export class Editor {
  /** `onChange()` al editar; `onHover(línea | 0)` y `onPick(línea)` con el ratón. */
  constructor({ onChange, onHover, onPick }) {
    this.area = $("source");
    this.box = $("editor");
    this.html = [];
    this.links = new Map();
    this.area.addEventListener("input", () => { this.render(); onChange(); });
    this.area.addEventListener("keydown", (e) => this.key(e));
    const line = (e) => {
      const n = Math.floor((e.clientY - this.area.getBoundingClientRect().top) / ROW) + 1;
      return n <= this.html.length ? n : 0;
    };
    this.area.addEventListener("mousemove", (e) => onHover(line(e)));
    this.area.addEventListener("mouseleave", () => onHover(0));
    this.area.addEventListener("click", (e) => onPick(line(e)));
    $("gutter").addEventListener("mousemove", (e) => onHover(line(e)));
    $("gutter").addEventListener("mouseleave", () => onHover(0));
    $("gutter").addEventListener("click", (e) => { onPick(line(e)); this.goto(line(e), 1); });
  }

  get text() { return this.area.value; }
  set text(s) {
    this.area.value = s;
    this.area.setSelectionRange(0, 0);
    this.clear();
    this.render();
    this.box.scrollTo(0, 0);
  }

  /** Actualiza solo las líneas que han cambiado. */
  render() {
    const next = rust(this.area.value);
    const rows = $("rows");
    const gutter = $("gutter");
    if (next.length !== this.html.length) {
      // Se han movido las líneas: los colores y subrayados anteriores ya no valen.
      this.clear();
      while (rows.childElementCount > next.length) { rows.lastChild.remove(); gutter.lastChild.remove(); }
      while (rows.childElementCount < next.length) {
        rows.append(el("div"));
        gutter.append(el("div", {}, String(gutter.childElementCount + 1)));
      }
    }
    next.forEach((h, i) => { if (h !== this.html[i]) rows.children[i].innerHTML = h; });
    this.html = next;
  }

  clear() {
    this.link(new Map(), new Set());
    this.mark([]);
  }

  /** `colors`: línea → índice de color. `gone`: líneas cuyo código ha eliminado el optimizador. */
  link(colors, gone) {
    this.colors = colors;
    for (const id of ["rows", "gutter"]) {
      [...$(id).children].forEach((row, i) => {
        const c = colors.get(i + 1);
        row.className = c == null ? (gone.has(i + 1) && id === "gutter" ? "gone" : "") : `linked c${c}`;
        if (id === "gutter") row.title = gone.has(i + 1) ? "El optimizador ha eliminado o resuelto esta línea" : "";
      });
    }
  }

  hot(line) {
    for (const id of ["rows", "gutter"]) {
      for (const n of $(id).querySelectorAll(".hot")) n.classList.remove("hot");
      if (line) $(id).children[line - 1]?.classList.add("hot");
    }
  }

  /** Subraya los diagnósticos. Las posiciones del compilador son bytes UTF-8. */
  mark(diagnostics) {
    const bytes = new TextEncoder().encode(this.area.value);
    const index = (b) => new TextDecoder().decode(bytes.subarray(0, b)).length;
    for (const n of $("gutter").querySelectorAll(".error")) n.classList.remove("error");
    $("marks").replaceChildren(...diagnostics.map((d) => {
      const start = index(d.span.start);
      const text = this.area.value;
      const from = text.lastIndexOf("\n", start - 1) + 1;
      let stop = text.indexOf("\n", start);
      if (stop < 0) stop = text.length;
      const end = Math.min(Math.max(index(d.span.end), start + 1), Math.max(stop, start + 1));
      const line = text.slice(0, start).split("\n").length;
      if (d.severity === "error") $("gutter").children[line - 1]?.classList.add("error");
      const col = width(text.slice(from, start));
      const cols = Math.max(1, width(text.slice(from, end)) - col);
      return el("span", {
        class: d.severity,
        style: { top: `${(line - 1) * ROW}px`, left: `calc(${PAD}px + ${col}ch)`, width: `${cols}ch` },
      });
    }));
  }

  /** Lleva el cursor a una posición (columna en caracteres, desde 1). */
  goto(line, col) {
    const lines = this.area.value.split("\n");
    const before = lines.slice(0, line - 1).reduce((n, l) => n + l.length + 1, 0);
    const at = before + [...(lines[line - 1] ?? "")].slice(0, col - 1).join("").length;
    this.area.focus({ preventScroll: true });
    this.area.setSelectionRange(at, at);
    this.reveal(line);
  }

  reveal(line) {
    const top = (line - 1) * ROW;
    const { scrollTop, clientHeight } = this.box;
    if (top < scrollTop + ROW || top > scrollTop + clientHeight - 3 * ROW) {
      this.box.scrollTo({ top: Math.max(0, top - clientHeight / 3) });
    }
  }

  key(e) {
    const a = this.area;
    const { selectionStart: from, selectionEnd: to, value } = a;
    const start = value.lastIndexOf("\n", from - 1) + 1;
    // `insertText` conserva el historial de deshacer.
    const insert = (s) => document.execCommand("insertText", false, s);
    const lines = (change) => {
      // Si la selección acaba al principio de una línea, esa línea no cuenta.
      const last = to > from && value[to - 1] === "\n" ? to - 1 : to;
      let end = value.indexOf("\n", last);
      if (end < 0) end = value.length;
      const old = value.slice(start, end);
      const text = change(old.split("\n")).join("\n");
      if (text === old) return;
      a.setSelectionRange(start, end);
      insert(text);
      if (from === to) {
        const at = Math.max(start, from + text.length - old.length);
        a.setSelectionRange(at, at);
      } else a.setSelectionRange(start, start + text.length);
    };
    if (e.key === "Escape") this.escaped = true;
    else if (e.key === "Tab" && !e.ctrlKey && !e.altKey) {
      // Escape y después Tab sale del editor.
      if (this.escaped) { this.escaped = false; return; }
      e.preventDefault();
      if (e.shiftKey) lines((l) => l.map((s) => s.replace(/^ {1,4}|^\t/, "")));
      else if (from !== to) lines((l) => l.map((s) => s && `    ${s}`));
      else insert(" ".repeat(4 - ((from - start) % 4)));
    } else if (e.key === "Enter" && !e.ctrlKey && !e.metaKey) {
      e.preventDefault();
      const indent = /^[ \t]*/.exec(value.slice(start, from))[0];
      insert(`\n${indent}${/[{([]\s*$/.test(value.slice(start, from)) ? "    " : ""}`);
    } else if ((e.ctrlKey || e.metaKey) && (e.key === "/" || e.code === "Slash" || (e.key === "7" && e.shiftKey))) {
      // En el teclado español, «/» es Mayús+7.
      e.preventDefault();
      lines((l) => {
        const all = l.every((s) => !s.trim() || /^\s*\/\//.test(s));
        return l.map((s) => all ? s.replace(/^(\s*)\/\/ ?/, "$1") : s.trim() ? s.replace(/^(\s*)/, "$1// ") : s);
      });
    } else this.escaped = false;
  }
}

/** Columnas que ocupa un texto con tabuladores de 4. */
function width(s) {
  let n = 0;
  for (const c of s) n += c === "\t" ? 4 - (n % 4) : 1;
  return n;
}
