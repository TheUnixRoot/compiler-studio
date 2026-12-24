// Utilidades del DOM.

export const $ = (id) => document.getElementById(id);

/** Crea un elemento. El texto se inserta siempre como texto, nunca como HTML. */
export function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v == null || v === false) continue;
    if (k === "class") node.className = v;
    else if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
    else if (k === "style") for (const [p, x] of Object.entries(v)) node.style.setProperty(p, x);
    else node.setAttribute(k, v === true ? "" : v);
  }
  node.append(...children.flat().filter((c) => c != null && c !== false));
  return node;
}

/** Texto con `código` entre acentos graves. */
export const rich = (text) => text.split("`").map((s, i) => (i % 2 ? el("code", {}, s) : s));

export const number = (n) => n.toLocaleString("es-ES", { useGrouping: "always" });
export const hex = (n, digits = 8) => n.toString(16).padStart(digits, "0");
export const plural = (n, one, many) => `${number(n)} ${n === 1 ? one : many}`;

/** Grupo de botones excluyentes. */
export function segmented(label, options, value, onChange) {
  const buttons = options.map(([id, text]) =>
    el("button", {
      type: "button",
      "aria-pressed": String(id === value),
      onclick: () => {
        for (const b of buttons) b.setAttribute("aria-pressed", String(b === buttons[options.findIndex((o) => o[0] === id)]));
        onChange(id);
      },
    }, text));
  return el("div", { class: "seg", role: "group", "aria-label": label }, buttons);
}

let timer;
export function toast(text) {
  const t = $("toast");
  t.textContent = text;
  t.hidden = false;
  clearTimeout(timer);
  timer = setTimeout(() => (t.hidden = true), 4500);
}

export async function copy(text, done) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Sin HTTPS ni localhost no hay API de portapapeles.
    const t = el("textarea", { style: { position: "fixed", opacity: "0" } });
    t.value = text;
    document.body.append(t);
    t.select();
    const ok = document.execCommand("copy");
    t.remove();
    if (!ok) return toast("El navegador no permite copiar: selecciona el texto a mano");
  }
  toast(done);
}
