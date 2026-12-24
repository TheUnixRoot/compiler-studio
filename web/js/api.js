// Cliente de la API.

async function request(path, body) {
  let res;
  try {
    res = await fetch(`api/${path}`, body && {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
  } catch {
    throw new Error("El servidor no responde. ¿Sigue en marcha compiler-studio?");
  }
  const data = await res.json().catch(() => null);
  if (!res.ok || !data) throw new Error(data?.error ?? `Error ${res.status} del servidor`);
  return data;
}

export const examples = () => request("examples");
export const compile = (r) => request("compile", r);
export const run = (r) => request("run", r);
