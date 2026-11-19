"""Counts each library crate's exports and fails on one that no other crate references.

Usage: python3 -I nix/exports.py <workspace> <rustdoc JSON directory> <SCIP JSON> <allowed file>

Walks each crate's public items from its root in rustdoc's JSON (types, traits, functions,
constants, aliases, public fields, inherent methods and trait members; modules, enum variants,
trait impls and re-exports of other crates' items are left out), and finds each item's symbol in
rust-analyzer's SCIP index of the workspace (`scip print --json`) at the item's definition, or,
for an item a macro generates, among the references to the crate's symbols. An export is
referenced when live code of another crate or binary holds an occurrence of its symbol, or
implements it as a trait member; and an export is used when it is referenced, when a member of it
is used, or when the signature of a used export names it, as an error type its functions return.
Live code is a source file up to its `#[cfg(test)]` module, outside `tests/`, `benches/` and
`fixture.rs`.

An export no other crate uses fails the check unless the allowed file lists its path, one
per line, as its rustdoc states why it stays public. An entry for an export another crate uses
fails it too, so the file holds exactly the exports without a caller.
"""

import json
import re
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(sys.argv[1])
DOCS = Path(sys.argv[2])
INDEX = json.loads(Path(sys.argv[3]).read_text())
ALLOWED_FILE = sys.argv[4]
ALLOWED = {
    line.strip()
    for line in Path(ALLOWED_FILE).read_text().splitlines()
    if line.strip() and not line.startswith("#")
}
CRATES = sorted(path.parent.name for path in (ROOT / "crates").glob("*/Cargo.toml"))


def owner(path):
    """The crate or binary a path relative to the workspace belongs to."""
    parts = Path(path).parts
    return parts[1] if parts[0] == "crates" else "/".join(parts[:-2])


def live_end(path, cache={}):
    """The 1-based line at which a source file's test code starts: 1 for a test or fixture file,
    the line of its `#[cfg(test)] mod`, or past its end."""
    if path not in cache:
        parts = Path(path).parts
        if "tests" in parts or "benches" in parts or parts[-1] == "fixture.rs":
            cache[path] = 1
        else:
            lines = (ROOT / path).read_text().splitlines()
            cache[path] = len(lines) + 1
            for number, line in enumerate(lines):
                if line.strip() == "#[cfg(test)]" and number + 1 < len(lines):
                    if re.match(r"\s*(pub\(crate\) )?mod \w+", lines[number + 1]):
                        cache[path] = number + 1
                        break
    return cache[path]


def name_of(symbol):
    """The name the last descriptor of a SCIP symbol gives: `read` of `credential/Credential#read().`."""
    descriptors = symbol.split(" ", 4)[-1]
    last = re.search(r"(`[^`]+`|[^/#.()\[\]`]+)(\(\))?[/#.!]?$", descriptors)
    return last.group(1).strip("`") if last else None


DEFINITIONS = defaultdict(list)  # path -> [(line, symbol)]
REFERENCES = defaultdict(set)  # symbol -> {owner of a live reference}
IMPLEMENTED = defaultdict(set)  # (trait name, member name) -> {owner of an impl's member}
for document in INDEX["documents"]:
    path = document["relative_path"]
    for occurrence in document.get("occurrences", []):
        symbol = occurrence.get("symbol", "")
        if not symbol or symbol.startswith("local "):
            continue
        line = occurrence["range"][0] + 1
        if occurrence.get("symbol_roles", 0) & 1:
            DEFINITIONS[path].append((line, symbol))
            member = re.search(r"impl#\[[^\]]*\]\[`?([^\]`]+)`?\]([^/#.()\[\]]+)(\(\))?[.#]$", symbol)
            if member and line < live_end(path):
                trait = member.group(1).split("<")[0]
                IMPLEMENTED[(trait, member.group(2))].add(owner(path))
        elif line < live_end(path):
            REFERENCES[symbol].add(owner(path))


def symbol_at(crate, entry, parent):
    """The symbol rust-analyzer defines for the item rustdoc describes as `entry`, within its
    span; for an item a macro generates, the symbol of `crate` that references to it name."""
    name, span = entry["name"], entry.get("span")
    if span is not None:
        begin, end = span["begin"][0], span["end"][0]
        for line, symbol in sorted(DEFINITIONS.get(span["filename"], [])):
            if begin <= line <= end and name_of(symbol) == name:
                return symbol
    package = f"rust-analyzer cargo {crate} "
    for symbol in REFERENCES:
        if symbol.startswith(package) and name_of(symbol) == name and f"[{parent}]" in symbol:
            return symbol
    return None


def exports(doc):
    """Yields (path, entry, parent, trait) for each public item of `crate` reachable from its
    root: rustdoc's entry, the path of the item it is a member of, and the name of the trait whose
    member it is."""
    index = doc["index"]
    crate = index[str(doc["root"])]["name"]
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
                    yield f"{path}::{member['name']}", member, path, None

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
                yield child_path, child, None, None
                if kind == "struct":
                    plain = inner["kind"].get("plain", {}) if isinstance(inner["kind"], dict) else {}
                    for field_id in plain.get("fields", []):
                        field = item(field_id)
                        if field and field["visibility"] == "public":
                            yield f"{child_path}.{field['name']}", field, child_path, None
                    yield from inherent(child, child_path)
                elif kind == "enum":
                    yield from inherent(child, child_path)
                elif kind == "trait":
                    for member_id in inner["items"]:
                        member = item(member_id)
                        yield f"{child_path}::{member['name']}", member, child_path, child["name"]

    yield from walk(doc["root"], crate)


def named(value):
    """The ids of the items a rustdoc entry's signature names."""
    if isinstance(value, dict):
        if "path" in value and isinstance(value.get("id"), int):
            yield value["id"]
        for inner in value.values():
            yield from named(inner)
    elif isinstance(value, list):
        for inner in value:
            yield from named(inner)


def unused(crate):
    """Returns the count of `crate`'s exports, those of them no other crate uses, and those whose
    definition the index lacks.

    A type that implements `Format` is a record, and a record's fields, the types they hold and
    theirs in turn, are its data: a used record uses all of it, as each reader decodes it whole.
    """
    doc = json.loads((DOCS / f"{crate}.json").read_text())
    index = doc["index"]
    items = list(exports(doc))
    by_id = {entry["id"]: path for path, entry, _, _ in items}
    fields = defaultdict(set)
    for path, entry, parent, _ in items:
        if parent is not None and "struct_field" in entry["inner"]:
            fields[parent].add(path)

    def reached(entry):
        """The exports a used entry's signature names, with those its variants' fields hold."""
        ids = set(named(entry["inner"]))
        for variant_id in entry["inner"].get("enum", {}).get("variants", []):
            kind = index[str(variant_id)]["inner"]["variant"]["kind"]
            for field_id in kind.get("tuple", []) + kind.get("struct", {}).get("fields", []) if isinstance(kind, dict) else []:
                if field_id is not None:
                    ids |= set(named(index[str(field_id)]["inner"]))
        return {by_id[id_] for id_ in ids if id_ in by_id}

    def format_of(entry):
        impls = next(iter(entry["inner"].values())).get("impls", []) if isinstance(next(iter(entry["inner"].values())), dict) else []
        traits = ((index.get(str(id_)) or {}).get("inner", {}).get("impl", {}).get("trait") for id_ in impls)
        return any(trait and trait["path"].rsplit("::", 1)[-1] == "Format" for trait in traits)

    data = {path for path, entry, _, _ in items if format_of(entry)}
    used, unindexed = set(), []
    for path, entry, parent, trait in items:
        symbol = symbol_at(crate, entry, (parent or "").rsplit("::", 1)[-1])
        if symbol is None:
            unindexed.append(path)
            continue
        users = REFERENCES.get(symbol, set())
        if trait is not None:
            users = users | IMPLEMENTED.get((trait, entry["name"]), set())
        if users - {crate}:
            used.add(path)
    changed = True
    while changed:
        changed = False
        for path, entry, parent, _ in items:
            if path not in used:
                continue
            reach = reached(entry)
            if parent is not None:
                reach.add(parent)
            if path in data:
                reach |= fields[path]
                held = reached(entry) | {field for field in fields[path]}
                if not held <= data:
                    data |= held
                    changed = True
            if not reach <= used:
                used |= reach
                changed = True
    alone = [path for path, _, _, _ in items if path not in used and path not in unindexed]
    return len(items), alone, unindexed


unreferenced, unindexed = [], []
for crate in CRATES:
    count, alone, lacking = unused(crate)
    print(f"{crate}: {count} exports, {len(alone)} used by no other crate")
    unreferenced.extend(alone)
    unindexed.extend(lacking)

unexplained = [path for path in unreferenced if path not in ALLOWED]
stale = sorted(ALLOWED - set(unreferenced))
for path in unindexed:
    print(f"expected the definition of {path} in the SCIP index, found none")
for path in unexplained:
    print(f"expected an export another crate uses, or its path in {ALLOWED_FILE}, found {path}")
for path in stale:
    print(f"expected {path}, listed in {ALLOWED_FILE}, to be an export no other crate uses")
sys.exit(1 if unexplained or stale or unindexed else 0)
