// Editor: <textarea> transparente sobre el texto coloreado.
import { $, el } from "./util.js";
import { rust } from "./highlight.js";

const ROW = 20;
const PAD = 10;
/** Hueco a la derecha del cursor, igual que el de las filas. */
const MARGIN = 40;

export class Editor {
  /** `onChange()` al editar; `onHover(línea | 0)` y `onPick(línea)` con el ratón. */
  constructor({ onChange, onHover, onPick }) {
    this.area = $("source");
    this.box = $("editor");
    this.rows = [];
    this.nums = [];
    this.html = [];
    this.lit = 0;
    this.area.addEventListener("input", () => { this.render(); this.follow(); onChange(); });
    this.area.addEventListener("keydown", (e) => this.key(e));
    // Escape solo vale para el Tab siguiente: con el ratón o al salir se olvida.
    for (const type of ["pointerdown", "blur"]) this.area.addEventListener(type, () => { this.escaped = false; });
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

  /** Cambia todo el texto como si se hubiera escrito: Ctrl+Z recupera el anterior. */
  replace(s) {
    const focused = document.activeElement;
    this.area.focus({ preventScroll: true });
    this.area.select();
    document.execCommand("insertText", false, s);
    this.area.setSelectionRange(0, 0);
    this.clear();
    this.box.scrollTo(0, 0);
    focused.focus();
  }

  /** Actualiza solo las líneas que han cambiado. */
  render() {
    const next = rust(this.area.value);
    const { rows, nums } = this;
    if (next.length !== rows.length) {
      // Se han movido las líneas: los colores y subrayados anteriores ya no valen.
      this.clear();
      for (const n of [...rows.splice(next.length), ...nums.splice(next.length)]) n.remove();
      const text = new DocumentFragment();
      const numbers = new DocumentFragment();
      while (rows.length < next.length) {
        rows.push(text.appendChild(el("div")));
        nums.push(numbers.appendChild(el("div", {}, String(rows.length))));
      }
      $("rows").append(text);
      $("gutter").append(numbers);
    }
    next.forEach((h, i) => { if (h !== this.html[i]) rows[i].innerHTML = h; });
    this.html = next;
  }

  clear() {
    this.link(new Map(), new Set());
    this.mark([]);
  }

  /** `colors`: línea → índice de color. `gone`: líneas de la IR que no llegan al ensamblador. */
  link(colors, gone) {
    this.rows.forEach((row, i) => {
      const c = colors.get(i + 1);
      const cls = c == null ? "" : `linked c${c}`;
      const dead = gone.has(i + 1);
      row.className = cls;
      this.nums[i].className = cls || (dead ? "gone" : "");
      this.nums[i].title = dead ? "Esta línea no genera instrucciones propias" : "";
    });
    this.hot(this.lit);
  }

  hot(line) {
    for (const list of [this.rows, this.nums]) {
      list[this.lit - 1]?.classList.remove("hot");
      list[line - 1]?.classList.add("hot");
    }
    this.lit = line;
  }

  /** Subraya los diagnósticos. Las posiciones del compilador son bytes UTF-8. */
  mark(diagnostics) {
    const bytes = new TextEncoder().encode(this.area.value);
    const decoder = new TextDecoder("utf-8", { ignoreBOM: true });
    const index = (b) => decoder.decode(bytes.subarray(0, b)).length;
    for (const n of this.nums) n.classList.remove("error");
    $("marks").replaceChildren(...diagnostics.map((d) => {
      const start = index(d.span.start);
      const text = this.area.value;
      const from = text.lastIndexOf("\n", start - 1) + 1;
      let stop = text.indexOf("\n", start);
      if (stop < 0) stop = text.length;
      const end = Math.min(Math.max(index(d.span.end), start + 1), Math.max(stop, start + 1));
      const line = text.slice(0, start).split("\n").length;
      if (d.severity === "error") this.nums[line - 1]?.classList.add("error");
      const col = width(text.slice(from, start));
      let left = `calc(${PAD}px + ${col}ch)`;
      let size = `${Math.max(1, width(text.slice(from, end)) - col)}ch`;
      // Fuera del alfabeto latino un carácter puede no ocupar una columna: se mide lo pintado.
      if (/[^\t -\u024f]/.test(text.slice(from, end))) {
        const x = this.measure(line, start - from);
        left = `${x}px`;
        size = `max(1ch, ${this.measure(line, end - from) - x}px)`;
      }
      return el("span", { class: d.severity, style: { top: `${(line - 1) * ROW}px`, left, width: size } });
    }));
  }

  /** Píxeles desde el borde del código hasta el carácter `at` de una línea. */
  measure(line, at) {
    if (at === 0) return PAD;
    const row = this.rows[line - 1];
    const range = document.createRange();
    range.selectNodeContents(row);
    const texts = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
    while (texts.nextNode()) {
      const { length } = texts.currentNode;
      if (at <= length) {
        range.setEnd(texts.currentNode, at);
        break;
      }
      at -= length;
    }
    return range.getBoundingClientRect().right - $("code").getBoundingClientRect().left;
  }

  /**
   * Mantiene a la vista el cursor. El navegador no lo hace bien: el <textarea> mide lo que su
   * contenido y no sabe que los números de línea tapan parte de la caja. Espera al siguiente
   * fotograma, cuando la tecla ya ha movido el cursor.
   */
  follow() {
    cancelAnimationFrame(this.frame);
    this.frame = requestAnimationFrame(() => {
      const { box, area } = this;
      const at = area.selectionDirection === "backward" ? area.selectionStart : area.selectionEnd;
      const before = area.value.slice(0, at).split("\n");
      const top = (before.length - 1) * ROW;
      const x = this.measure(before.length, before.at(-1).length);
      box.scrollTop = Math.max(top + 2 * ROW - box.clientHeight, Math.min(box.scrollTop, top));
      const hidden = x < box.scrollLeft + PAD;
      box.scrollLeft = hidden ? x - (2 * this.room()) / 3 : Math.max(box.scrollLeft, x + MARGIN - this.room());
    });
  }

  /** Ancho visible del código. */
  room() { return this.box.clientWidth - $("gutter").offsetWidth; }

  /** Lleva el cursor a una posición (columna en caracteres, desde 1). */
  goto(line, col) {
    const lines = this.area.value.split("\n");
    // El compilador no cuenta la marca BOM en las columnas.
    if (line === 1 && lines[0].startsWith("\ufeff")) col++;
    const at = offset(lines, line, col - 1);
    this.area.focus({ preventScroll: true });
    this.area.setSelectionRange(at, at);
    this.box.scrollIntoView({ block: "nearest" });
    this.reveal(line);
    const x = this.measure(line, at - offset(lines, line, 0));
    const { scrollLeft } = this.box;
    if (x < scrollLeft + PAD || x > scrollLeft + this.room() - 3 * MARGIN) this.box.scrollLeft = x - this.room() / 3;
  }

  reveal(line) {
    const top = (line - 1) * ROW;
    const { scrollTop, clientHeight } = this.box;
    if (top < scrollTop + ROW || top > scrollTop + clientHeight - 3 * ROW) {
      this.box.scrollTo({ top: Math.max(0, top - clientHeight / 3) });
    }
  }

  /**
   * Avanza o retrocede una página con el cursor. El navegador solo movería la vista, porque el
   * <textarea> no tiene nada que desplazar, y `follow` la devolvería al cursor.
   */
  page(way, extend) {
    const { area, box } = this;
    const { selectionStart: from, selectionEnd: to, value } = area;
    const back = area.selectionDirection === "backward";
    const lines = value.split("\n");
    const before = value.slice(0, back ? from : to).split("\n");
    const step = way * Math.max(1, Math.floor(box.clientHeight / ROW) - 1);
    const line = Math.min(lines.length, Math.max(1, before.length + step));
    const at = offset(lines, line, [...before.at(-1)].length);
    const fixed = extend ? (back ? to : from) : at;
    area.setSelectionRange(Math.min(at, fixed), Math.max(at, fixed), at < fixed ? "backward" : "forward");
    box.scrollTop += step * ROW;
    this.follow();
  }

  key(e) {
    // Durante una composición (IME) las teclas son suyas; Safari solo lo indica con el código 229.
    if (e.isComposing || e.keyCode === 229) return;
    // Pulsar Mayús para Mayús+Tab no anula el Escape anterior.
    if (/^(Shift|Control|Alt|AltGraph|Meta)$/.test(e.key)) return;
    const { escaped } = this;
    this.escaped = e.key === "Escape";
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
    if (/^(Arrow|Home|End)/.test(e.key)) this.follow();
    else if (/^Page/.test(e.key) && !e.ctrlKey && !e.altKey && !e.metaKey) {
      e.preventDefault();
      this.page(e.key === "PageUp" ? -1 : 1, e.shiftKey);
    } else if (e.key === "Tab" && !e.ctrlKey && !e.altKey) {
      // Escape y después Tab sale del editor.
      if (escaped) return;
      e.preventDefault();
      if (e.shiftKey) lines((l) => l.map((s) => s.replace(/^ {1,4}|^\t/, "")));
      else if (from !== to) lines((l) => l.map((s) => s && `    ${s}`));
      else insert(" ".repeat(4 - ((from - start) % 4)));
    } else if (e.key === "Enter" && !e.ctrlKey && !e.metaKey) {
      e.preventDefault();
      const indent = /^[ \t]*/.exec(value.slice(start, from))[0];
      insert(`\n${indent}${/[{([]\s*$/.test(value.slice(start, from)) ? "    " : ""}`);
    } else if ((e.ctrlKey || e.metaKey) && (e.key === "/" || (e.key === "7" && e.shiftKey))) {
      // En el teclado español «/» es Mayús+7, y en la tecla del «/» inglés está el «-» del zoom.
      e.preventDefault();
      lines((l) => {
        const all = l.every((s) => !s.trim() || /^\s*\/\//.test(s));
        return l.map((s) => all ? s.replace(/^(\s*)\/\/ ?/, "$1") : s.trim() ? s.replace(/^(\s*)/, "$1// ") : s);
      });
    }
  }
}

/** Posición en el texto del carácter `n` (desde 0) de una línea, o de su final si es más corta. */
function offset(lines, line, n) {
  const before = lines.slice(0, line - 1).reduce((sum, l) => sum + l.length + 1, 0);
  return before + [...(lines[line - 1] ?? "")].slice(0, n).join("").length;
}

/** Columnas que ocupa un texto con tabuladores de 4. */
function width(s) {
  let n = 0;
  for (const c of s) n += c === "\t" ? 4 - (n % 4) : 1;
  return n;
}
