// The world a plugin script sees. Everything that leaves this engine goes through
// `host`, and the other process decides what is allowed.
(function (host) {
  "use strict";
  const G = globalThis;
  delete G.__host;
  const def = (name, value) =>
    Object.defineProperty(G, name, { value, writable: true, configurable: true });
  const send = (message) => host.send(JSON.stringify(message));

  // ---- timers
  const timers = new Map();
  let nextTimer = 1;
  const addTimer = (fn, ms, every, args) => {
    const id = nextTimer++;
    ms = Math.max(0, Math.min(Number(ms) || 0, 2 ** 31));
    timers.set(id, { at: host.now() + ms, fn, every: every ? Math.max(ms, 4) : 0, args });
    return id;
  };
  def("setTimeout", (fn, ms, ...args) => addTimer(fn, ms, false, args));
  def("setInterval", (fn, ms, ...args) => addTimer(fn, ms, true, args));
  def("clearTimeout", (id) => void timers.delete(id));
  def("clearInterval", (id) => void timers.delete(id));
  def("queueMicrotask", (fn) => void Promise.resolve().then(fn));
  // Runs one timer that is due; tells how long until the next one, or -1.
  const tick = () => {
    let first = null;
    for (const [id, t] of timers) if (!first || t.at < first[1].at) first = [id, t];
    if (!first) return -1;
    const [id, t] = first;
    const wait = t.at - host.now();
    if (wait > 0) return wait;
    if (t.every) t.at = host.now() + t.every;
    else timers.delete(id);
    if (typeof t.fn === "function") t.fn(...t.args);
    return 0;
  };

  // ---- text and bytes
  const bytesOf = (v) => {
    if (v instanceof ArrayBuffer) return new Uint8Array(v);
    if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
    return new Uint8Array(host.encode(String(v)));
  };
  const copy = (u8) => u8.buffer.slice(u8.byteOffset, u8.byteOffset + u8.byteLength);
  const join = (parts) => {
    const all = parts.map(bytesOf);
    const out = new Uint8Array(all.reduce((n, p) => n + p.length, 0));
    let at = 0;
    for (const p of all) {
      out.set(p, at);
      at += p.length;
    }
    return out;
  };
  class TextEncoder {
    get encoding() {
      return "utf-8";
    }
    encode(s = "") {
      return bytesOf(String(s));
    }
  }
  class TextDecoder {
    constructor(label = "utf-8") {
      this.encoding = String(label).toLowerCase();
      if (!/^utf-?8$/.test(this.encoding)) throw new RangeError("unsupported encoding: " + label);
    }
    decode(v) {
      return v === undefined ? "" : host.decode(copy(bytesOf(v)));
    }
  }
  def("TextEncoder", TextEncoder);
  def("TextDecoder", TextDecoder);
  def("btoa", (s) => {
    s = String(s);
    const u8 = new Uint8Array(s.length);
    for (let i = 0; i < s.length; i++) {
      const c = s.charCodeAt(i);
      if (c > 255) throw new Error("btoa: character out of range");
      u8[i] = c;
    }
    return host.toBase64(u8.buffer);
  });
  def("atob", (s) => {
    const data = host.fromBase64(String(s).replace(/[\t\n\f\r ]/g, ""));
    if (data === null) throw new Error("atob: not correctly encoded");
    const u8 = new Uint8Array(data);
    let out = "";
    for (let i = 0; i < u8.length; i += 8192) out += String.fromCharCode(...u8.subarray(i, i + 8192));
    return out;
  });

  // ---- addresses
  const plus = (s) => encodeURIComponent(s).replace(/%20/g, "+").replace(/[!'()~]/g,
    (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase());
  const unplus = (s) => {
    s = s.replace(/\+/g, " ");
    try {
      return decodeURIComponent(s);
    } catch {
      return s;
    }
  };
  class URLSearchParams {
    #list = [];
    #changed = null;
    constructor(init = "", changed = null) {
      if (typeof init === "string") this.#parse(init);
      else if (init && typeof init[Symbol.iterator] === "function")
        for (const [k, v] of init) this.#list.push([String(k), String(v)]);
      else if (init) for (const k of Object.keys(init)) this.#list.push([k, String(init[k])]);
      this.#changed = changed;
    }
    #parse(text) {
      for (const part of text.replace(/^\?/, "").split("&")) {
        if (!part) continue;
        const at = part.indexOf("=");
        this.#list.push(
          at < 0 ? [unplus(part), ""] : [unplus(part.slice(0, at)), unplus(part.slice(at + 1))]);
      }
    }
    #tell() {
      if (this.#changed) this.#changed(this.toString());
    }
    get size() {
      return this.#list.length;
    }
    get(k) {
      const hit = this.#list.find((e) => e[0] === String(k));
      return hit ? hit[1] : null;
    }
    getAll(k) {
      return this.#list.filter((e) => e[0] === String(k)).map((e) => e[1]);
    }
    has(k) {
      return this.#list.some((e) => e[0] === String(k));
    }
    append(k, v) {
      this.#list.push([String(k), String(v)]);
      this.#tell();
    }
    set(k, v) {
      const at = this.#list.findIndex((e) => e[0] === String(k));
      if (at < 0) this.#list.push([String(k), String(v)]);
      else {
        this.#list[at][1] = String(v);
        this.#list = this.#list.filter((e, i) => i <= at || e[0] !== String(k));
      }
      this.#tell();
    }
    delete(k) {
      this.#list = this.#list.filter((e) => e[0] !== String(k));
      this.#tell();
    }
    sort() {
      this.#list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      this.#tell();
    }
    forEach(fn, self) {
      for (const [k, v] of this.#list) fn.call(self, v, k, this);
    }
    *entries() {
      for (const [k, v] of this.#list) yield [k, v];
    }
    *keys() {
      for (const e of this.#list) yield e[0];
    }
    *values() {
      for (const e of this.#list) yield e[1];
    }
    [Symbol.iterator]() {
      return this.entries();
    }
    toString() {
      return this.#list.map(([k, v]) => plus(k) + "=" + plus(v)).join("&");
    }
    get [Symbol.toStringTag]() {
      return "URLSearchParams";
    }
  }
  class URL {
    #u;
    #params;
    constructor(href, base) {
      const u = host.url(String(href), base === undefined ? "" : String(base));
      if (u == null) throw new TypeError("Invalid URL");
      this.#take(u);
    }
    #take(text) {
      this.#u = JSON.parse(text);
      this.#params = new URLSearchParams(this.#u.search, (s) => {
        this.#u = JSON.parse(host.urlSet(this.#u.href, "search", s));
      });
    }
    get searchParams() {
      return this.#params;
    }
    toString() {
      return this.#u.href;
    }
    toJSON() {
      return this.#u.href;
    }
    static canParse(href, base) {
      return host.url(String(href), base === undefined ? "" : String(base)) != null;
    }
    static {
      for (const part of ["protocol", "username", "password", "host", "hostname", "port",
        "pathname", "search", "hash"])
        Object.defineProperty(URL.prototype, part, {
          get() {
            return this.#u[part];
          },
          set(v) {
            this.#take(host.urlSet(this.#u.href, part, String(v)));
          },
          enumerable: true, configurable: true,
        });
      Object.defineProperty(URL.prototype, "origin", {
        get() {
          return this.#u.origin;
        }, enumerable: true, configurable: true,
      });
      Object.defineProperty(URL.prototype, "href", {
        get() {
          return this.#u.href;
        },
        set(v) {
          const u = host.url(String(v), "");
          if (u == null) throw new TypeError("Invalid URL");
          this.#take(u);
        }, enumerable: true, configurable: true,
      });
    }
  }
  def("URL", URL);
  def("URLSearchParams", URLSearchParams);

  // ---- events and cancelling
  class Event {
    constructor(type) {
      this.type = type;
    }
  }
  class EventTarget {
    #on = {};
    addEventListener(type, fn) {
      (this.#on[type] ??= []).push(fn);
    }
    removeEventListener(type, fn) {
      this.#on[type] = (this.#on[type] || []).filter((f) => f !== fn);
    }
    dispatchEvent(event) {
      event.target ??= this;
      const own = this["on" + event.type];
      if (typeof own === "function") own.call(this, event);
      for (const fn of [...(this.#on[event.type] || [])])
        typeof fn === "function" ? fn.call(this, event) : fn.handleEvent(event);
      return true;
    }
  }
  const failure = (name, message) => {
    const e = new Error(message);
    e.name = name;
    return e;
  };
  class AbortSignal extends EventTarget {
    aborted = false;
    reason = undefined;
    onabort = null;
    throwIfAborted() {
      if (this.aborted) throw this.reason;
    }
    static timeout(ms) {
      const c = new AbortController();
      setTimeout(() => c.abort(failure("TimeoutError", "timed out")), ms);
      return c.signal;
    }
  }
  class AbortController {
    signal = new AbortSignal();
    abort(reason = failure("AbortError", "aborted")) {
      if (this.signal.aborted) return;
      this.signal.aborted = true;
      this.signal.reason = reason;
      this.signal.dispatchEvent(new Event("abort"));
    }
  }
  def("Event", Event);
  def("EventTarget", EventTarget);
  def("AbortSignal", AbortSignal);
  def("AbortController", AbortController);

  // ---- bodies
  class Blob {
    #data;
    constructor(parts = [], options = {}) {
      this.#data = join([...parts].map((p) => (p instanceof Blob ? p.#data : p)));
      this.type = String(options.type || "").toLowerCase();
    }
    static bytes(blob) {
      return blob.#data;
    }
    get size() {
      return this.#data.length;
    }
    async arrayBuffer() {
      return copy(this.#data);
    }
    async text() {
      return host.decode(copy(this.#data));
    }
    slice(from, to, type = "") {
      return new Blob([this.#data.slice(from, to)], { type });
    }
  }
  const blobBytes = Blob.bytes;
  delete Blob.bytes;
  class File extends Blob {
    constructor(parts, name, options) {
      super(parts, options);
      this.name = String(name);
    }
  }
  class FormData {
    #list = [];
    append(k, v, name) {
      if (v instanceof Blob) {
        if (name !== undefined || !(v instanceof File))
          v = new File([v], name ?? "blob", { type: v.type });
      } else v = String(v);
      this.#list.push([String(k), v]);
    }
    set(k, v, name) {
      this.delete(k);
      this.append(k, v, name);
    }
    get(k) {
      const hit = this.#list.find((e) => e[0] === String(k));
      return hit ? hit[1] : null;
    }
    getAll(k) {
      return this.#list.filter((e) => e[0] === String(k)).map((e) => e[1]);
    }
    has(k) {
      return this.#list.some((e) => e[0] === String(k));
    }
    delete(k) {
      this.#list = this.#list.filter((e) => e[0] !== String(k));
    }
    forEach(fn, self) {
      for (const [k, v] of this.#list) fn.call(self, v, k, this);
    }
    *entries() {
      for (const [k, v] of this.#list) yield [k, v];
    }
    [Symbol.iterator]() {
      return this.entries();
    }
    get [Symbol.toStringTag]() {
      return "FormData";
    }
  }
  def("Blob", Blob);
  def("File", File);
  def("FormData", FormData);
  const quoted = (s) =>
    s.replace(/\r/g, "%0D").replace(/\n/g, "%0A").replace(/"/g, "%22");
  // Bytes and content type of a request body.
  const pack = (body) => {
    if (body === undefined || body === null) return [null, null];
    if (body instanceof Blob) return [blobBytes(body), body.type || null];
    if (body instanceof URLSearchParams)
      return [bytesOf(body.toString()), "application/x-www-form-urlencoded;charset=UTF-8"];
    if (body instanceof FormData) {
      const edge = "----sluice" + Math.random().toString(36).slice(2);
      const parts = [];
      for (const [k, v] of body) {
        const file = v instanceof Blob;
        parts.push(`--${edge}\r\nContent-Disposition: form-data; name="${quoted(k)}"` +
          (file ? `; filename="${quoted(v.name)}"\r\nContent-Type: ${v.type || "application/octet-stream"}` : "") +
          "\r\n\r\n", file ? blobBytes(v) : v, "\r\n");
      }
      parts.push(`--${edge}--\r\n`);
      return [join(parts), "multipart/form-data; boundary=" + edge];
    }
    if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return [bytesOf(body), null];
    return [bytesOf(String(body)), "text/plain;charset=UTF-8"];
  };

  // ---- fetch
  class Headers {
    #list = [];
    constructor(init) {
      if (!init) return;
      const pairs = typeof init[Symbol.iterator] === "function" ? init : Object.entries(init);
      for (const [k, v] of pairs) this.append(k, v);
    }
    append(k, v) {
      this.#list.push([String(k).toLowerCase(), String(v).trim()]);
    }
    set(k, v) {
      this.delete(k);
      this.append(k, v);
    }
    get(k) {
      k = String(k).toLowerCase();
      const all = this.#list.filter((e) => e[0] === k).map((e) => e[1]);
      return all.length ? all.join(", ") : null;
    }
    getSetCookie() {
      return this.#list.filter((e) => e[0] === "set-cookie").map((e) => e[1]);
    }
    has(k) {
      return this.get(k) !== null;
    }
    delete(k) {
      k = String(k).toLowerCase();
      this.#list = this.#list.filter((e) => e[0] !== k);
    }
    forEach(fn, self) {
      for (const [k, v] of this.#list) fn.call(self, v, k, this);
    }
    *entries() {
      for (const [k, v] of this.#list) yield [k, v];
    }
    *keys() {
      for (const e of this.#list) yield e[0];
    }
    *values() {
      for (const e of this.#list) yield e[1];
    }
    [Symbol.iterator]() {
      return this.entries();
    }
  }
  class Body {
    #data = new Uint8Array(0);
    bodyUsed = false;
    _fill(data) {
      this.#data = data;
    }
    #use() {
      if (this.bodyUsed) throw new TypeError("body already used");
      this.bodyUsed = true;
      return this.#data;
    }
    _peek() {
      return this.#data;
    }
    async arrayBuffer() {
      return copy(this.#use());
    }
    async bytes() {
      return this.#use().slice();
    }
    async text() {
      return host.decode(copy(this.#use()));
    }
    async json() {
      return JSON.parse(await this.text());
    }
    async blob() {
      return new Blob([this.#use()], { type: this.headers.get("content-type") || "" });
    }
  }
  class Response extends Body {
    constructor(body = null, init = {}) {
      super();
      this.status = init.status ?? 200;
      this.statusText = init.statusText ?? "";
      this.headers = new Headers(init.headers);
      this.url = init.url ?? "";
      this.redirected = init.redirected ?? false;
      this.type = "basic";
      this._fill(pack(body)[0] || new Uint8Array(0));
    }
    get ok() {
      return this.status >= 200 && this.status < 300;
    }
    clone() {
      return new Response(this._peek(), this);
    }
  }
  class Request extends Body {
    constructor(input, init = {}) {
      super();
      const from = input instanceof Request ? input : {};
      this.url = input instanceof Request ? input.url : new URL(String(input)).href;
      this.method = String(init.method || from.method || "GET").toUpperCase();
      this.headers = new Headers(init.headers || from.headers);
      this.redirect = init.redirect || from.redirect || "follow";
      this.signal = init.signal || from.signal || null;
      this.sent = init.body !== undefined ? init.body : from.sent;
    }
  }
  const waiting = new Map();
  let nextFetch = 1;
  const exchange = (method, url, headers, body, redirect, signal) =>
    new Promise((resolve, reject) => {
      if (signal && signal.aborted) return reject(signal.reason);
      const [data, type] = pack(body);
      if (type && !headers.has("content-type")) headers.set("content-type", type);
      const id = nextFetch++;
      waiting.set(id, { resolve, reject });
      if (signal)
        signal.addEventListener("abort", () => {
          waiting.delete(id);
          reject(signal.reason);
        });
      send({ t: "fetch", id, method, url, headers: [...headers], redirect,
        body: data && host.toBase64(copy(data)) });
    });
  def("fetch", async (input, init) => {
    const r = new Request(input, init);
    if (r.sent != null && (r.method === "GET" || r.method === "HEAD"))
      throw new TypeError("a GET request cannot have a body");
    const a = await exchange(r.method, r.url, r.headers, r.sent, r.redirect, r.signal);
    return new Response(a.data, a);
  });
  def("Headers", Headers);
  def("Response", Response);
  def("Request", Request);

  class XMLHttpRequest extends EventTarget {
    static UNSENT = 0;
    static OPENED = 1;
    static HEADERS_RECEIVED = 2;
    static LOADING = 3;
    static DONE = 4;
    readyState = 0;
    status = 0;
    statusText = "";
    response = "";
    responseText = "";
    responseType = "";
    responseURL = "";
    timeout = 0;
    withCredentials = false;
    upload = new EventTarget();
    #ask = null;
    #headers = new Headers();
    #answer = new Headers();
    #abort = null;
    open(method, url) {
      this.#ask = [String(method).toUpperCase(), new URL(String(url)).href];
      this.#headers = new Headers();
      this.#state(1);
    }
    #state(n) {
      this.readyState = n;
      this.dispatchEvent(new Event("readystatechange"));
    }
    setRequestHeader(k, v) {
      this.#headers.append(k, v);
    }
    getResponseHeader(k) {
      return this.#answer.get(k);
    }
    getAllResponseHeaders() {
      return [...this.#answer].map(([k, v]) => k + ": " + v + "\r\n").join("");
    }
    overrideMimeType() {}
    #end(kind) {
      this.#abort = null;
      this.#state(4);
      this.dispatchEvent(new Event(kind));
      this.dispatchEvent(new Event("loadend"));
    }
    send(body = null) {
      const [method, url] = this.#ask;
      const control = (this.#abort = new AbortController());
      let late = false;
      const timer = this.timeout > 0 && setTimeout(() => {
        late = true;
        control.abort();
      }, this.timeout);
      if (method === "GET" || method === "HEAD") body = null;
      exchange(method, url, this.#headers, body, "follow", control.signal).then((a) => {
        this.status = a.status;
        this.statusText = a.statusText;
        this.responseURL = a.url;
        this.#answer = new Headers(a.headers);
        this.#state(2);
        if (this.responseType === "arraybuffer") this.response = copy(a.data);
        else if (this.responseType === "blob") this.response = new Blob([a.data]);
        else {
          const text = host.decode(copy(a.data));
          if (this.responseType === "json") {
            try {
              this.response = JSON.parse(text);
            } catch {
              this.response = null;
            }
          } else this.response = this.responseText = text;
        }
        return "load";
      }, () => (late ? "timeout" : control.signal.aborted ? "abort" : "error")).then((kind) => {
        if (timer) clearTimeout(timer);
        this.#end(kind);
      });
    }
    abort() {
      if (this.#abort) this.#abort.abort();
    }
  }
  for (const k of ["UNSENT", "OPENED", "HEADERS_RECEIVED", "LOADING", "DONE"])
    XMLHttpRequest.prototype[k] = XMLHttpRequest[k];
  def("XMLHttpRequest", XMLHttpRequest);

  // ---- what Gopeed plugins expect
  class MessageError extends Error {
    constructor(message) {
      super(message);
      this.name = "MessageError";
    }
  }
  def("MessageError", MessageError);
  def("self", G);
  def("global", G);
  const show = (v) => {
    if (typeof v === "string") return v;
    if (v instanceof Error) return `${v.name}: ${v.message}\n${v.stack || ""}`;
    try {
      return JSON.stringify(v) ?? String(v);
    } catch {
      return String(v);
    }
  };
  const log = (level) => (...parts) =>
    send({ t: "log", level, message: parts.map(show).join(" ").slice(0, 8192) });
  def("console", { log: log("info"), info: log("info"), debug: log("debug"), warn: log("warn"),
    error: log("error") });

  // Gopeed can imitate a browser's TLS handshake. Sluice does not, and says so in the log.
  def("__gopeed_setFingerprint", (name) =>
    log("debug")(`TLS fingerprint "${name}" is ignored`));

  const handlers = {};
  const on = (event) => (fn) => {
    handlers[event] = fn;
  };
  const labelled = (req) => {
    const tools = {
      setLabels(labels) {
        this.labels = labels;
      },
      putLabel(k, v) {
        (this.labels ??= {})[k] = v;
      },
      delLabel(k) {
        delete (this.labels || {})[k];
      },
    };
    for (const k of Object.keys(tools)) Object.defineProperty(req, k, { value: tools[k] });
    return req;
  };
  const finish = (message) => send(message);

  return {
    tick,
    start(text) {
      const { info, settings, storage } = JSON.parse(text);
      const kept = new Map(Object.entries(storage));
      def("gopeed", {
        events: { onResolve: on("onResolve"), onStart: on("onStart"), onError: on("onError"),
          onDone: on("onDone") },
        info,
        logger: { debug: log("debug"), info: log("info"), warn: log("warn"), error: log("error") },
        settings,
        storage: {
          get: (k) => kept.get(String(k)) ?? null,
          set(k, v) {
            kept.set(String(k), String(v));
            send({ t: "store", key: String(k), value: String(v) });
          },
          remove(k) {
            kept.delete(String(k));
            send({ t: "store", key: String(k), value: null });
          },
          keys: () => [...kept.keys()],
          clear() {
            for (const k of [...kept.keys()]) this.remove(k);
          },
        },
        runtime: {},
      });
    },
    async run(text) {
      try {
        const ctx = { req: labelled(JSON.parse(text)), res: undefined };
        if (handlers.onResolve) await handlers.onResolve(ctx);
        finish({ t: "done", res: ctx.res ?? null });
      } catch (e) {
        finish({ t: "failed", told: e instanceof MessageError || (e && e.name === "MessageError"),
          message: String((e && e.message) ?? e), detail: show(e) });
      }
    },
    reply(text) {
      const a = JSON.parse(text);
      const w = waiting.get(a.id);
      if (!w) return;
      waiting.delete(a.id);
      if (a.error !== undefined && a.error !== null) return w.reject(new TypeError(a.error));
      a.data = new Uint8Array(host.fromBase64(a.body));
      w.resolve(a);
    },
  };
})
