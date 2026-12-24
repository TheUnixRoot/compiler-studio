// Coloreado léxico de Mini-Rust y del ensamblador.

const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const span = (c, s) => `<span class="${c}">${esc(s)}</span>`;

const KEYWORDS = new Set("as break const continue else enum false fn for if impl in let loop match mut pub ref return self static struct true use while".split(" "));
const TYPES = new Set("i32 u32 bool str Self".split(" "));
const INTRINSICS = new Set("print_i32 print_hex print_char print_str mmio_read mmio_write".split(" "));
const RUST = /(\/\/.*)|(\/\*)|("(?:[^"\\]|\\.)*(?:"|\\?$))|('(?:[^'\\]|\\.[^']*)')|(#!?\[[^\]]*\]?)|(\b\d\w*)|([\p{L}_][\p{L}\p{N}_]*)/gu;

/** HTML de cada línea del fuente. Los comentarios de bloque se anidan y ocupan varias líneas. */
export function rust(source) {
  let depth = 0;
  let quoted = false;
  return source.split("\n").map((line) => {
    let out = "";
    let at = 0;
    const comment = () => {
      const from = at;
      while (at < line.length && depth > 0) {
        if (line.startsWith("*/", at)) { depth--; at += 2; }
        else if (line.startsWith("/*", at)) { depth++; at += 2; }
        else at++;
      }
      out += span("m", line.slice(from, at));
    };
    if (depth > 0) comment();
    if (quoted) {
      const end = /^(?:[^"\\]|\\.)*"/.exec(line);
      at = end ? end[0].length : line.length;
      quoted = !end;
      out += span("s", line.slice(0, at));
    }
    while (at < line.length) {
      RUST.lastIndex = at;
      const m = RUST.exec(line);
      if (!m) break;
      out += esc(line.slice(at, m.index));
      at = m.index + m[0].length;
      const [t, lineComment, block, string, char, attribute, num, word] = m;
      if (block) { depth = 1; at = m.index; at += 2; out += span("m", "/*"); comment(); }
      else if (lineComment || attribute) out += span("m", t);
      else if (string) { quoted = !/^"(?:[^"\\]|\\.)*"$/.test(t); out += span("s", t); }
      else if (char) out += span("s", t);
      else if (num) out += span("n", t);
      else if (KEYWORDS.has(word)) out += span("k", t);
      else if (TYPES.has(word) || /^\p{Lu}/u.test(word)) out += span("t", t);
      else if (INTRINSICS.has(word)) out += span("i", t);
      else if (line[at] === "(") out += span("f", t);
      else out += esc(t);
    }
    return out + esc(line.slice(at));
  });
}

const ASM = /^(\s*)(?:([#;].*)|([\w.$]+:)(.*)|(\.?[A-Za-z]\w*)(.*))$/;

/** Una línea de ensamblador. */
export function asm(line) {
  const m = ASM.exec(line);
  if (!m) return esc(line);
  const [, indent, comment, label, tail, name, args] = m;
  if (comment) return indent + span("m", comment);
  if (label) return indent + span("l", label) + esc(tail);
  const cls = name[0] === "." ? "t" : "k";
  const shown = args.startsWith(" ") && args.includes('"')
    ? span("s", args)
    : esc(args).replace(/(^|[\s,(\[#])(-?(?:0x[\da-f]+|\d+))(?=[\s,(\])]|$)/gi, '$1<span class="n">$2</span>');
  return indent + span(cls, name) + shown;
}

/** Una línea de IR. */
export function ir(line) {
  if (/^(fn |bb\d+:|\})/.test(line)) return span("l", line);
  return esc(line).replace(/\b(load|store|call|ret|jump|if|else|panic|print_\w+|mmio_\w+|bounds|nonzero)\b/g, '<span class="k">$1</span>');
}
