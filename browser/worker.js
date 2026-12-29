// Runs an app in a worker, by the rules of RFC 0001, with a log in memory (RFC 0006).

import { cli, http, random } from "@bytecodealliance/preview3-shim";
import { instantiate } from "component";

const { Fields, Request, Response: { consumeBody } } = http.types;

/** The result of a body without trailers. */
const COMPLETE = { tag: "ok", val: undefined };

/** The current values by their keys, such as `timer/tea`. */
const log = new Map();
let position = 0n;

/**
 * The calls that run: the time of each, the keys and prefixes that it has read or published, and its
 * events.
 */
const calls = new Set();

/** The end of the last call that handles an event. */
let handled = Promise.resolve();

// An error of a promise becomes an error of the worker, which the page receives.
addEventListener("unhandledrejection", ({ reason }) => reportError(reason));

addEventListener("message", async ({ data: { method, fields } }) => {
  if (method === "ping") return postMessage({ idle: true });
  const document = await transact(now(), (app) => respond(app.handler, method, fields));
  if (method === "get") postMessage({ document });
});

/** Returns the nanoseconds since 1970. */
function now() {
  return BigInt(Date.now()) * 1_000_000n;
}

// r[app.consistent] r[app.atomic]
/**
 * Calls a new instance of the app, and appends the events that it has published.
 *
 * If something that it has read changes before, the call begins again.
 */
async function transact(time, run) {
  for (;;) {
    const call = { time, keys: [], events: new Map(), isCurrent: true };
    const conflict = new Promise((resolve) => (call.end = resolve));
    calls.add(call);
    const result = await Promise.race([conflict, start(call).then(run)]);
    calls.delete(call);
    if (call.isCurrent) {
      append(call.events);
      return result;
    }
  }
}

function append(events) {
  for (const [key, value] of [...events].sort(byKey)) {
    log.set(key, value);
    const event = { key, value, position: ++position, time: now() };
    for (const call of calls) {
      if (call.keys.some((prefix) => isBelow(key, prefix))) {
        call.isCurrent = false;
        call.end();
      }
    }
    // r[app.order]
    handled = handled.then(() => transact(event.time, (app) => handle(app, event)));
  }
  if (events.size > 0) postMessage({ changed: true });
}

/** Calls the handler of the type of an event, if the app has one. */
function handle(app, { key, value, position }) {
  const [type, ...id] = key.split("/");
  const name = Object.keys(app).find((name) => name.includes(`/on-${type}@`));
  const meta = { id: id.join("/"), position, author: { tag: "app", val: ["", ""] } };
  return app[name]?.handle(meta, value);
}

/** Calls `wasi:http/handler` with the fields of a form, and returns the body of the response. */
async function respond(handler, method, fields) {
  const type = new TextEncoder().encode("application/x-www-form-urlencoded");
  const isPost = method === "post";
  const headers = Fields.fromList(isPost ? [["content-type", type]] : []);
  const contents = isPost ? new Response(fields).body : undefined;
  const [request] = Request.new(headers, contents, COMPLETE);
  request.setMethod({ tag: method });
  request.setScheme({ tag: "HTTP" });
  request.setAuthority("localhost");
  request.setPathWithQuery(isPost ? "/" : `/?${fields}`);
  const [body] = consumeBody(await handler.handle(request), COMPLETE);
  const parts = [];
  for (let part; !(part = await body.read({ count: 65536 })).done; ) parts.push(part.value);
  return new Blob(parts).text();
}

const modules = {};

/** Creates an instance of the app, whose imports are those of `call`. */
async function start(call) {
  const compile = (name) =>
    (modules[name] ??= WebAssembly.compileStreaming(fetch(new URL(name, import.meta.url))));
  const provided = { ...wasi, ...clocks(call) };
  const get = (_, name) => provided[name] ?? events(call, name.split("/")[1]);
  return instantiate(compile, new Proxy(provided, { get }));
}

/** Returns the functions of an event type. */
function events(call, type) {
  const key = (id) => (id ? `${type}/${id}` : type);
  const list = (prefix) => {
    call.keys.push(key(prefix));
    const values = [...new Map([...log, ...call.events])];
    const current = values.filter(([it, value]) => value !== undefined && isBelow(it, key(prefix)));
    return current.sort(byKey).map(([it, value]) => [it.slice(type.length + 1), value]);
  };
  const read = (id) => list(id).find(([it]) => it === id)?.[1];
  const publish = (id, value) => {
    call.keys.push(key(id));
    call.events.set(key(id), value);
  };
  return { list, read, publish };
}

/** Returns whether a key is `prefix` or below it. */
function isBelow(key, prefix) {
  return key === prefix || key.startsWith(`${prefix}/`);
}

/** Orders keys by their segments. */
function byKey([a], [b]) {
  return a.replaceAll("/", "\0") < b.replaceAll("/", "\0") ? -1 : 1;
}

/** Returns the clocks, which have the time of the call or the one that it has waited for. */
function clocks(call) {
  const getResolution = () => 1_000_000n;
  // r[app.wait]
  const waitUntil = async (time) => {
    for (let left; (left = time - now()) > 0n; ) {
      const pause = Math.min(Math.ceil(Number(left) / 1e6), 60_000);
      await new Promise((resolve) => setTimeout(resolve, pause));
    }
    // A call that has begun again does not continue.
    if (!call.isCurrent) await new Promise(() => {});
    if (time > call.time) call.time = time;
  };
  return {
    "wasi:clocks/monotonic-clock": {
      getResolution,
      now: () => call.time,
      waitUntil,
      waitFor: (time) => waitUntil(call.time + time),
    },
    "wasi:clocks/system-clock": {
      getResolution,
      now: () => ({
        seconds: call.time / 1_000_000_000n,
        nanoseconds: Number(call.time % 1_000_000_000n),
      }),
    },
  };
}

const wasi = {
  "wasi:cli/environment": cli.environment,
  "wasi:cli/exit": cli.exit,
  "wasi:cli/stdin": cli.stdin,
  "wasi:cli/stdout": cli.stdout,
  "wasi:cli/stderr": cli.stderr,
  "wasi:cli/terminal-input": cli.terminalInput,
  "wasi:cli/terminal-output": cli.terminalOutput,
  "wasi:cli/terminal-stdin": cli.terminalStdin,
  "wasi:cli/terminal-stdout": cli.terminalStdout,
  "wasi:cli/terminal-stderr": cli.terminalStderr,
  "wasi:http/types": http.types,
  "wasi:random/insecure": random.insecure,
  "wasi:random/insecure-seed": random.insecureSeed,
  "wasi:random/random": random.random,
};

postMessage({ idle: true });
