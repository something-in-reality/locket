"""test.py <files> <screenshots> <engine>…: tests the widgets of `example/` in browsers."""

import re
import sys
import time
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread

from playwright.sync_api import Page, expect, sync_playwright

files, screenshots, *engines = sys.argv[1:]
FALLBACK = "There is no document."


class Site(SimpleHTTPRequestHandler):
    """Serves the files, and at `/page/<file>` a page with the element."""

    extensions_map = {".js": "text/javascript", ".wasm": "application/wasm"}

    def end_headers(self):
        policy = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'unsafe-inline'"
        self.send_header("Content-Security-Policy", policy)
        super().end_headers()

    def do_GET(self):
        folder, _, name = self.path[1:].partition("/")
        if folder == "page":
            self.answer("text/html", f"""<!doctype html>
                <title>Test</title>
                <style>:root {{ color-scheme: light dark; font-family: DejaVu Sans }}</style>
                <script type=module src=/locket-app.js></script>
                <locket-app src=/{name}>{FALLBACK}</locket-app>""")
        elif folder == "without-jspi":
            script = Path(files, name).read_text()
            self.answer("text/javascript", f"delete WebAssembly.Suspending; {script}")
        else:
            super().do_GET()

    def answer(self, kind, text):
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.end_headers()
        self.wfile.write(text.encode())

    def log_message(self, *_):
        pass


def forecast(page: Page):
    """A drag keeps the slider, and the document follows it."""
    slider = page.locator("input")
    expect(page.locator("output")).to_have_text("4.0×")
    slider.evaluate("it => window.before = it")
    box = slider.bounding_box()
    middle = box["y"] + box["height"] / 2
    page.mouse.move(box["x"] + box["width"] / 3, middle)
    page.mouse.down()
    values = []
    for step in range(40):
        page.mouse.move(box["x"] + box["width"] * (40 + step) / 100, middle)
        values.append(float(slider.input_value()))
    page.mouse.up()
    assert values == sorted(values) and values[0] < values[-1], values
    expect(page.locator("output")).to_have_text(f"{values[-1]:.1f}×")

    slider.focus()
    for _ in range(3):
        page.keyboard.press("ArrowLeft")
    expect(page.locator("output")).to_have_text(f"{values[-1] - 0.3:.1f}×")
    assert slider.evaluate("it => it === window.before && it.getRootNode().activeElement === it")


# r[browser.newest]
def newest(page: Page):
    """Of the inputs that arrive during a request, the last one is requested."""
    expect(page.locator("output")).to_be_attached()
    documents = page.locator("input").evaluate("""async (input) => {
        const documents = [], output = input.getRootNode().querySelector("output");
        const observer = new MutationObserver(() => documents.push(output.textContent));
        observer.observe(output, { childList: true, characterData: true, subtree: true });
        for (let i = 1; i <= 30; i++) {
            input.value = i;
            input.dispatchEvent(new InputEvent("input", { bubbles: true }));
        }
        while (documents.at(-1) !== "30") await new Promise((resolve) => setTimeout(resolve, 10));
        return documents;
    }""")
    assert documents == ["1", "30"], documents


# r[app.consistent] r[app.order]
def simulation(page: Page):
    """The simulation runs until it is stopped, and continues from there."""
    def day():
        return int(re.match(r"Day (\d+)", page.locator("output").inner_text())[1])

    def runs_until(day):
        page.wait_for_function(
            "([output, day]) => parseInt(output.textContent.slice(4)) >= day",
            arg=[page.locator("output").element_handle(), day],
        )

    expect(page.locator("output")).to_have_text("Day 0: 0.1% infected")
    page.get_by_role("button", name="Start").click()
    runs_until(9)
    page.get_by_role("button", name="Stop").click()
    expect(page.get_by_role("button", name="Start")).to_be_visible()
    stopped = day()
    page.wait_for_timeout(300)
    assert stopped == day() >= 9
    page.get_by_role("button", name="Start").click()
    runs_until(stopped + 3)
    page.get_by_role("button", name="Reset").click()
    expect(page.locator("output")).to_have_text("Day 0: 0.1% infected")


def lists(page: Page):
    """The keys are in the order of their segments, also those that one call publishes."""
    page.get_by_role("button", name="Publish").click()
    expect(page.locator("p")).to_have_text("a a/b a-b ab, a a/b")


# r[browser.failure]
def endless(page: Page):
    """A loop without an end does not stop the page, and ends the app after 10 s."""
    page.locator("input").fill("loop")
    start = time.monotonic()
    page.wait_for_timeout(5000)
    frames = "new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))"
    page.evaluate(frames)
    assert time.monotonic() - start < 8
    expect(page.locator("output")).to_be_attached()
    expect(page.locator("output")).not_to_be_attached(timeout=15_000)
    assert time.monotonic() - start > 9
    expect(page.get_by_text(FALLBACK)).to_be_visible()


# r[browser.failure]
def panics(page: Page):
    """An app that panics is replaced by the content of the element."""
    page.locator("input").fill("panic")
    expect(page.locator("output")).not_to_be_attached()
    expect(page.get_by_text(FALLBACK)).to_be_visible()


# r[browser.failure]
def missing(page: Page):
    """A browser that can't run the app shows the content of the element."""
    deadline = time.monotonic() + 30
    while not any("JSPI is required" in str(error) for error in page.page_errors()):
        assert time.monotonic() < deadline
        page.wait_for_timeout(50)
    expect(page.locator("output")).not_to_be_attached()
    expect(page.get_by_text(FALLBACK)).to_be_visible()


TESTS = [
    (forecast, "forecast.js"),
    (newest, "faults.js"),
    (simulation, "simulation.js"),
    (lists, "faults.js"),
    (endless, "faults.js"),
    (panics, "faults.js"),
    (missing, "without-jspi/forecast.js"),
]

server = ThreadingHTTPServer(("127.0.0.1", 0), partial(Site, directory=files))
Thread(target=server.serve_forever, daemon=True).start()
address = f"http://127.0.0.1:{server.server_port}/page"

with sync_playwright() as playwright:
    for engine in engines:
        browser = getattr(playwright, engine).launch()
        for test, file in TESTS:
            page = browser.new_page()
            page.goto(f"{address}/{file}", wait_until="commit")
            start = time.monotonic()
            test(page)
            print(f"{engine} {browser.version}: {test.__name__} {time.monotonic() - start:.1f} s", flush=True)
            page.close()
        for scheme in ["light", "dark"]:
            page = browser.new_page(color_scheme=scheme, viewport={"width": 720, "height": 440})
            for name in ["forecast", "simulation"]:
                page.goto(f"{address}/{name}.js")
                if name == "simulation":
                    page.get_by_role("button", name="Start").click()
                    expect(page.locator("output")).to_contain_text("Day 160:", timeout=30_000)
                    expect(page.get_by_role("button", name="Start")).to_be_visible()
                expect(page.locator("svg")).to_be_visible()
                page.screenshot(path=Path(screenshots, f"{name}-{scheme}-{engine}.png"))
            page.close()
        browser.close()
