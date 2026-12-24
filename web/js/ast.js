// Pestaña «AST & Borrow Checker».
import { $, el, plural, rich } from "./util.js";

function tree(ast) {
  const box = el("div", { class: "tree" });
  const rows = ast.nodes.map((n, i) => {
    const leaf = !(ast.nodes[i + 1]?.depth > n.depth);
    return el("div", { class: leaf ? "leaf" : null, style: { "--d": n.depth }, "data-src": n.line || null },
      el("button", { "aria-label": "Plegar o desplegar", "aria-expanded": leaf ? null : "true", tabindex: leaf ? -1 : null }),
      el("span", { class: "kind" }, n.kind),
      n.text && el("span", {}, n.text),
      n.ty && el("span", { class: "ty" }, n.ty));
  });
  box.addEventListener("click", (e) => {
    if (e.target.tagName !== "BUTTON") return;
    const i = rows.indexOf(e.target.parentElement);
    e.target.setAttribute("aria-expanded", String(!rows[i].classList.toggle("shut")));
    let shut = Infinity;
    rows.forEach((row, k) => {
      const d = ast.nodes[k].depth;
      if (d <= shut) shut = Infinity;
      row.hidden = shut !== Infinity;
      if (shut === Infinity && row.classList.contains("shut")) shut = d;
    });
  });
  box.append(...rows);
  if (ast.truncated) box.append(el("p", { class: "pad muted" }, `Se muestran ${ast.nodes.length} de ${ast.total} nodos`));
  return box;
}

const count = (n) => el("td", { class: "num" }, n || "–");

function ownership(b, onPick) {
  return b.functions.filter((f) => f.variables.length || f.events.length).flatMap((f) => [
    el("h3", {}, `fn ${f.name}`),
    f.variables.length > 0 && el("div", { class: "wide" }, el("table", {},
      el("thead", {}, el("tr", {}, ["Variable", "Tipo", "mut", "Al asignar"].map((t) => el("th", {}, t)),
        ["Movim.", "&", "&mut"].map((t) => el("th", { class: "num" }, t)))),
      el("tbody", {}, f.variables.map((v) => el("tr", { "data-src": v.span.line },
        el("td", { class: "mono" }, v.name, v.param && el("span", { class: "muted" }, " · param.")),
        el("td", { class: "mono" }, v.ty),
        el("td", {}, v.mutable ? el("span", { class: "tag mut" }, "mut") : el("span", { class: "muted" }, "no")),
        el("td", {}, el("span", { class: v.copy ? "tag copy" : "tag move" }, v.copy ? "Copy" : "Move")),
        count(v.moves), count(v.borrows_shared), count(v.borrows_mut)))))),
    el("ul", { class: "events" }, f.events.filter((e) => e.kind !== "declare").map((e) =>
      el("li", { "data-src": e.span.line },
        el("button", { onclick: () => onPick(e.span.line, e.span.col) },
          el("span", { class: "at" }, `L${e.span.line}`), el("span", { class: e.kind }, rich(e.text)))))),
  ]);
}

export function showAst(r, onPick) {
  const a = r.ast_summary;
  const b = r.borrow_report;
  const own = ownership(b, onPick);
  const typed = a.nodes.length > 0;
  // La propiedad se comprueba al final y solo si no hay otros errores: si llegó a empezar sin
  // que haya árbol, los errores son suyos.
  const checked = typed || b.checks > 0 || b.functions.some((f) => f.events.length);
  if (!checked && !own.length) {
    $("view-ast").replaceChildren(el("p", { class: "empty" }, "No hay árbol tipado: el programa tiene errores de sintaxis o de tipos."));
    return;
  }
  const errors = typed ? 0 : r.diagnostics.filter((d) => d.severity === "error").length;
  const badge = !checked
    ? ["", "Propiedad sin comprobar: antes hay que corregir los errores"]
    : errors
      ? ["bad", plural(errors, "error de propiedad", "errores de propiedad")]
      : ["good", `✓ ${plural(b.checks, "comprobación", "comprobaciones")} de propiedad`];
  $("view-ast").replaceChildren(
    el("div", { class: "stats" },
      typed && [
        el("span", {}, plural(a.functions, "función", "funciones")),
        el("span", {}, plural(a.structs, "struct", "structs")),
        el("span", {}, plural(a.enums, "enum", "enums")),
      ],
      el("span", { class: "spacer" }),
      el("span", { class: `badge ${badge[0]}` }, badge[1]),
      checked && el("span", {}, `${plural(b.moves, "movimiento", "movimientos")}, ${plural(b.borrows, "préstamo", "préstamos")}`)),
    el("div", { class: "two" },
      typed ? tree(a) : el("p", { class: "empty" }, "El árbol tipado aparece cuando el programa compila."),
      el("div", { class: "own" }, own.length ? own : el("p", { class: "muted" }, "El programa no usa variables."))));
}
