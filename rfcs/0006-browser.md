- Feature Name: `browser`
- Start Date: 2026-12-29
- Status: Draft

# RFC 0006: Apps in a browser

## Summary

The element `<locket-app>` runs an app in the browser of a visitor and shows the documents that it answers with. The component is the one that a host runs. The log of the app is in the memory of the browser.

## Motivation

An article explains a model better if the reader can change its assumptions, or watch it run. On a host, each change of a slider is a request over the network, and each step of a simulation is an event in the log of the locket. Both concern one reader only, and end with the visit.

**Goals.** One component for hosts and browsers. An author writes HTML, SVG and an app, and no JavaScript.

**Non-goals.** A framework for user interfaces. Browsers without [JavaScript Promise Integration](https://github.com/WebAssembly/js-promise-integration).

## Guide-level explanation

```html
<script type="module" src="/locket-app.js"></script>
<locket-app src="/forecast.js">In 2030, a training run takes 5e29 FLOP if the compute grows by 4× a year.</locket-app>
```

`forecast` is an app that answers a GET with a document:

```html
<form>
  <label>Growth per year <input type="range" name="growth" min="1" max="10" step="0.1" value="4"></label>
  <button>Show</button>
</form>
<svg viewBox="0 0 640 310">…</svg>
```

The element requests the document again on each input to a form with the method GET, and the request has the fields of the form as its query. A form with the method POST is sent when it is submitted, and the app publishes events, as it does on a host. The element then requests the document again. The same document works without the element if a host serves the app at an address: the visitor presses the button.

`simulation` handles an event type that it also publishes. Each call waits by `wasi:clocks` and publishes the next step:

```rust
async fn handle(_: Meta, value: Option<Run>) {
    let Some(mut run) = run::read("").filter(|run| run.running && Some(run) == value.as_ref()) else {
        return;
    };
    wait_for(DAY).await;
    // …
    run::publish("", Some(&run));
}
```

The call has read `run`, so it begins again when the reader presses "Stop", and finds that `running` is false.

The package `browser` of an app contains the files. An app or a service that has an address serves them like the other files of its site:

```text
$ nix build .#browser
locket-app.js           the element
forecast.js             the app
forecast.core.wasm      its WebAssembly modules, which `forecast.js` loads from the same directory
…
```

A widget has the font and the colors of the page. Its style applies to its own document only.

## Reference-level explanation

### Build

`mkApp` (RFC 0001) translates the component to core WebAssembly modules and JavaScript with [`jco`](https://github.com/bytecodealliance/jco), and bundles this with the worker, which supplies the imports. `package-lock.json` pins the versions, and no install script runs. A host takes no part in it.

### The element

The element has the attribute `src`, the URL of the app. It starts the app as a [module worker](https://html.spec.whatwg.org/multipage/workers.html), which has no access to the page. The page sends the fields of forms, and the worker sends documents. The element shows a document in its shadow root by changing the previous one into it with [Idiomorph](https://github.com/bigskysoftware/idiomorph), so that an element which is in both remains, with its focus and a drag.

An app that is removed from the page ends, and its log with it.

> `r[browser.input]` The element MUST request the document when a field of a form with the method GET changes or the form is submitted, and MUST send a form with the method POST only when it is submitted. It MUST NOT change the value of the field that the user has changed last, until a form is submitted.
>
> `r[browser.newest]` The element MUST have at most one request for a document at a time. If fields change or events are published during the request, the element MUST request the document once more after it, with the fields as they are then.
>
> `r[browser.failure]` The element MUST end the app and show its own content if a call fails, if the browser can't run the app, or if the worker has not answered the page for 10 s. The page asks every second. An app that waits answers, and the time for which its files load does not count.

### The app

The worker keeps the rules of RFC 0001: each call has a new instance, its events are appended together or not at all, a call begins again if something that it has read changes before its end, and the app handles its events one after another in the order of the log. The clock has the time of the event or the request, and after a wait the time that was waited for.

It differs from a host:

| | On a host | In a browser |
|---|---|---|
| Log | of the locket, durable | in memory, of one element |
| Event types | those of all apps | those of the app, whose names need no version |
| `locket:host/setting`, `locket:host/account`, `locket:host/root`, `locket:log/blob` | provided | missing: the app does not start |
| Limit of a call | fuel, 256 MiB of memory | 10 s without a pause, and no limit of memory of its own |
| Failure | `failed` is published, and a web call that fails does not end the app | the app ends |
| Random numbers | derived, so that a call can be repeated | of the browser |
| `author` of an event | the app and the host | an app without a name |
| Request | the URL, and some headers | the path `/`, and `Content-Type` for a POST |
| Response | the whole | the body, and for a POST nothing |

## Security considerations

The component has no access to the page, but its documents have the rights of the page: a document can contain an event handler or a link. A page therefore embeds only apps that its author trusts as much as a script.

A page with a [content security policy](https://developer.mozilla.org/docs/Web/HTTP/Guides/CSP) has to permit `script-src 'self' 'wasm-unsafe-eval'`, and `style-src 'unsafe-inline'` if a document contains a style.

## Drawbacks

- The support of `jco` for asynchronous components is marked as experimental. Its version is pinned, and a new one is tried with the tests.
- A widget transfers about 170 KB with gzip, of which 73 KB are JavaScript that each widget contains again. The proxy (RFC 0003) does not compress, so without a server that does, it is about 540 KB.
- Chrome 137, Firefox 153 and Safari 27 are the first versions that can run an app. Safari 27 is from September 2026.
- There is no limit of fuel. An app that computes in parts, with a pause between them, can use a processor without an end. An endless loop uses one for up to 11 s.
- A document that arrives while the user has changed several fields of a form with the method POST resets all of them except the last one.
- A form sends its fields as `application/x-www-form-urlencoded`, so it can't send a file, and its attribute `action` has no effect.
- `src` has to have the origin of the page, since a browser starts no worker of another origin.

## Rationale and alternatives

**Why a worker?** In a trial without it, a request took as long, but a call that computes would stop scrolling and every other script of the page.

**Why does the page ask the worker, and not the worker report that it computes?** In a trial, the report was wrong in Firefox: the worker has pauses while it creates an instance, and computed after it had reported the last one.

**Why no attribute for an input that requests the document?** The method of a form states already whether it can be repeated: GET is safe, and POST is not.

**Why is the component translated by Nix?** A host would need `jco`, and URLs that belong to no app. In the browser, `jco` itself would be a larger download than the app.

**Why Idiomorph?** Replacing the document ends the drag of a slider at its first step.

**Why no snapshot of the log in the storage of the browser?** A widget that begins anew on each visit has no state that a later version has to read.

## Prior art

- [htmx](https://htmx.org/) and [Turbo](https://turbo.hotwired.dev/): a server answers with documents, which replace parts of the page. Both can use Idiomorph.
- [Phoenix LiveView](https://hexdocs.pm/phoenix_live_view/): the state is on the server, and an event changes the document.
- [Observable](https://observablehq.com/documentation/): an article whose cells are computed again when an input changes.

## Future possibilities

**Frames.** An app that draws exports another interface than `wasi:http/handler`, such as one of [`wasi-gfx`](https://github.com/WebAssembly/wasi-gfx). The element gives its worker an [`OffscreenCanvas`](https://developer.mozilla.org/docs/Web/API/OffscreenCanvas). The exports of the component determine the output, so `src` remains the only attribute.

**Event types of the locket.** An app in a browser reads an event type of the locket, such as `comment`, and changes it by a request to the app on the host. Two points are open: the public address at which a host answers such reads, and who decides which event types a visitor may read. The permissions of an app name event types and not ids, so a type is public as a whole.
