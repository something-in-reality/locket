"""Counts each library crate's exports and fails on one that no other crate names.

Usage: python3 -I nix/exports.py <workspace> <rustdoc JSON directory> <allowed file>

Walks each crate's public items from its root in rustdoc's JSON (types, traits, functions,
constants, aliases, public fields, inherent methods and trait members; modules, enum variants,
trait impls and re-exports of other crates' items are left out), and searches the live code of
every other crate and binary of the workspace for each item's name. An item named nowhere else
fails the check unless the allowed file lists its path, one per line, as its rustdoc states why
it stays public.

It catches an export whose name appears in no other crate's live code. It matches names as
text, so an export another crate leaves unused passes whenever its name appears there for any
reason, as common names (`new`, `open`, `name`) always do; it proves no export has a caller.
"""

import json
import re
import sys
from pathlib import Path

ROOT = Path(sys.argv[1])
DOCS = Path(sys.argv[2])
ALLOWED = {
    line.strip()
    for line in Path(sys.argv[3]).read_text().splitlines()
    if line.strip() and not line.startswith("#")
}
CRATES = sorted(path.parent.name for path in (ROOT / "crates").glob("*/Cargo.toml"))


def owner(path):
    """The crate or binary a path relative to the workspace belongs to."""
    parts = path.parts
    return parts[1] if parts[0] == "crates" else "/".join(parts[:-2])


def live_lines(path):
    """The lines of a source file before its test module; none of a test or fixture file."""
    if "tests" in path.parts or path.name == "fixture.rs" or "benches" in path.parts:
        return []
    lines = path.read_text().splitlines()
    for number, line in enumerate(lines):
        if line.strip() == "#[cfg(test)]" and number + 1 < len(lines):
            if re.match(r"\s*(pub\(crate\) )?mod \w+", lines[number + 1]):
                return lines[:number]
    return lines


SOURCES = []
for path in sorted(ROOT.glob("**/*.rs")):
    relative = path.relative_to(ROOT)
    if relative.parts[0] in ("crates", "bin") and "target" not in relative.parts:
        text = "\n".join(
            line for line in live_lines(path) if not line.lstrip().startswith("//")
        )
        SOURCES.append((owner(relative), text))


def exports(crate):
    """Yields (kind, path) for each public item of `crate` reachable from its root."""
    doc = json.loads((DOCS / f"{crate}.json").read_text())
    index = doc["index"]
    seen = set()

    def item(id_):
        return index.get(str(id_))

    def inherent(entry, path):
        inner = next(iter(entry["inner"].values()))
        for impl_id in inner.get("impls", []):
            body = (item(impl_id) or {}).get("inner", {}).get("impl")
            if not body or body.get("trait") is not None or body.get("is_synthetic"):
                continue
            if body.get("blanket_impl") is not None:
                continue
            for member_id in body["items"]:
                member = item(member_id)
                if member and member["visibility"] == "public":
                    yield next(iter(member["inner"])), f"{path}::{member['name']}"

    def walk(module_id, path):
        if module_id in seen:
            return
        seen.add(module_id)
        for child_id in item(module_id)["inner"]["module"]["items"]:
            child = item(child_id)
            if child is None:
                continue
            kind = next(iter(child["inner"]))
            name = child.get("name")
            if kind == "use":
                use = child["inner"]["use"]
                target = item(use["id"]) if use.get("id") is not None else None
                if target is None or target.get("crate_id") != 0:
                    continue
                child, kind, name = target, next(iter(target["inner"])), use["name"]
            elif child["visibility"] != "public":
                continue
            child_path = f"{path}::{name}"
            inner = child["inner"][kind]
            if kind == "module":
                yield from walk(child["id"], child_path)
            elif kind == "impl":
                continue
            else:
                yield kind, child_path
                if kind == "struct":
                    fields = inner["kind"].get("plain", {}).get("fields", []) if isinstance(inner["kind"], dict) else []
                    for field_id in fields:
                        field = item(field_id)
                        if field and field["visibility"] == "public":
                            yield "field", f"{child_path}.{field['name']}"
                    yield from inherent(child, child_path)
                elif kind == "enum":
                    yield from inherent(child, child_path)
                elif kind == "trait":
                    for member_id in inner["items"]:
                        member = item(member_id)
                        yield "trait " + next(iter(member["inner"])), f"{child_path}::{member['name']}"

    yield from walk(doc["root"], crate)


def named_elsewhere(crate, kind, path):
    """Whether live code outside `crate` names the item at `path`."""
    name = re.split(r"::|\.", path)[-1]
    if kind == "field":
        pattern = re.compile(r"\." + re.escape(name) + r"\b(?!\s*\()|\b" + re.escape(name) + r"\s*[:,}]")
    elif kind in ("function", "assoc_const", "assoc_type") or kind.startswith("trait "):
        pattern = re.compile(r"(\.|::|<)" + re.escape(name) + r"\b|\b" + re.escape(name) + r"\s*=")
    else:
        pattern = re.compile(r"\b" + re.escape(name) + r"\b")
    return any(
        other != crate and re.search(r"\b" + crate + r"\b", text) and pattern.search(text)
        for other, text in SOURCES
    )


unnamed = []
for crate in CRATES:
    items = list(exports(crate))
    alone = [path for kind, path in items if not named_elsewhere(crate, kind, path)]
    print(f"{crate}: {len(items)} exports, {len(alone)} named in no other crate")
    unnamed.extend(alone)

unexplained = [path for path in unnamed if path not in ALLOWED]
stale = sorted(ALLOWED - set(unnamed))
for path in unexplained:
    print(f"expected an export another crate names, or its path in {sys.argv[3]}, found {path}")
for path in stale:
    print(f"expected {path}, listed in {sys.argv[3]}, to be an export no other crate names")
sys.exit(1 if unexplained or stale else 0)
