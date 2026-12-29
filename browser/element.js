// `<locket-app src="/forecast.js">` shows the documents of an app, which runs in a worker (RFC 0006).
//
// The page sends the requests `{ method, fields }`. The worker sends `{ document }` for each `get`,
// `{ idle }` for each `ping` and when it has loaded, and `{ changed }` when the app has published events.

import { Idiomorph } from "idiomorph";

/** The time for which an app can compute, in milliseconds. */
const LIMIT = 10_000;

class LocketApp extends HTMLElement {
  #worker;
  /** The timer of the next ping, or of the limit while a ping has no answer. */
  #timer;
  /** The fields of the last form with the method GET. */
  #fields = "";
  /** Whether a GET runs, and whether its document is out of date. */
  #runs = false;
  #stale = false;
  /** The field that the user has changed last. */
  #changed;

  constructor() {
    super();
    const root = this.attachShadow({ mode: "open" });
    // r[browser.input]
    root.addEventListener("input", ({ target }) => {
      this.#changed = target;
      if (target.form?.method === "get") this.#send(target.form);
    });
    root.addEventListener("submit", (event) => {
      event.preventDefault();
      this.#changed = undefined;
      this.#send(event.target, event.submitter);
    });
  }

  connectedCallback() {
    this.#worker = new Worker(this.getAttribute("src"), { type: "module" });
    this.#worker.onerror = () => this.disconnectedCallback();
    this.#worker.onmessage = ({ data }) => this.#receive(data);
    this.shadowRoot.innerHTML = "<slot></slot>";
    this.#runs = false;
    this.#show();
  }

  // r[browser.failure]
  /** Ends the app, and shows the content of the element. */
  disconnectedCallback() {
    clearTimeout(this.#timer);
    this.#worker.terminate();
    this.shadowRoot.innerHTML = "<slot></slot>";
  }

  #send(form, submitter) {
    const fields = new URLSearchParams(new FormData(form, submitter)).toString();
    if (form.method === "post") {
      this.#worker.postMessage({ method: "post", fields });
    } else {
      this.#fields = fields;
      this.#show();
    }
  }

  // r[browser.newest]
  /** Requests the document, or requests it again after the request that runs. */
  #show() {
    this.#stale = this.#runs;
    if (this.#runs) return;
    this.#runs = true;
    this.#worker.postMessage({ method: "get", fields: this.#fields });
  }

  /** Ends the app if the worker does not answer within the limit. */
  #ping() {
    this.#worker.postMessage({ method: "ping" });
    this.#timer = setTimeout(() => {
      console.error(`${this.getAttribute("src")} has computed for ${LIMIT / 1000} s`);
      this.disconnectedCallback();
    }, LIMIT);
  }

  #receive({ document, changed, idle }) {
    if (document !== undefined) {
      this.#runs = false;
      Idiomorph.morph(this.shadowRoot, document, {
        morphStyle: "innerHTML",
        callbacks: {
          beforeAttributeUpdated: (name, element) =>
            element !== this.#changed || !["value", "checked"].includes(name),
        },
      });
    }
    if (changed || (document !== undefined && this.#stale)) this.#show();
    if (idle) {
      clearTimeout(this.#timer);
      this.#timer = setTimeout(() => this.#ping(), 1000);
    }
  }
}

customElements.define("locket-app", LocketApp);
