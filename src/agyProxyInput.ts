// Only the endpoint is ever rendered as plain text. Reject invalid paths and
// query strings without displaying their contents (they may contain tokens).
export function splitAgyProxy(raw: string) {
  const text = raw.trim();
  if (/[\u0000-\u0020\u007f]/.test(text)) return {endpoint:"",auth:"",invalid:true};
  const m = /^([a-zA-Z][a-zA-Z\d+.-]*:\/\/)(.*)$/.exec(text);
  if (!m) return { endpoint: /[@?#]/.test(text) ? "" : text, auth: "", invalid: /[@?#]/.test(text) };
  const boundary = m[2].search(/[\\/?#]/);
  const authority = boundary < 0 ? m[2] : m[2].slice(0, boundary);
  const tail = boundary < 0 ? "" : m[2].slice(boundary);
  // An unescaped / ? # or backslash in a password can move the login
  // separator into what a URL parser calls a path/query. The authority
  // may then be the username and password rather than a proxy host.
  // There is no safe partial display for that ambiguous input.
  if (tail.includes("@")) return { endpoint:"", auth:"", invalid:true };
  const at = authority.lastIndexOf("@");
  if (tail && tail !== "/" && at < 0) {
    try { const url=new URL(m[1]+authority); if (!url.hostname || url.username || url.password) throw Error(); }
    catch {return {endpoint:"",auth:"",invalid:true};}
  }
  const encoded = at < 0 ? "" : authority.slice(0, at);
  let auth = "";
  try { auth = decodeURIComponent(encoded); }
  catch { return { endpoint:"", auth:"", invalid:true }; }
  return { endpoint: m[1] + authority.slice(at + 1), auth, invalid: !!tail && tail !== "/" };
}
export function withAgyProxyAuth(endpoint: string, auth: string) {
  if (!auth) return endpoint;
  const at = auth.indexOf(":");
  const encoded = at < 0 ? encodeURIComponent(auth) : encodeURIComponent(auth.slice(0, at)) + ":" + encodeURIComponent(auth.slice(at + 1));
  return endpoint.replace(/^([a-zA-Z][a-zA-Z\d+.-]*:\/\/)/, prefix => prefix + encoded + "@");
}
