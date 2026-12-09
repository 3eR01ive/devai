#!/usr/bin/env python3
"""probe cl/short-units — candidates for long function bodies.

The previous revision matched only `\\s{0,8}(pub )?fn`, so an `async fn` (and a
`pub async fn`) was invisible, and it counted braces inside string literals —
`format!("{key}")` reads as an opening brace. Both miss exactly the bodies this
probe exists to find (the server's async handlers), so "no candidates" proves
nothing. This revision:
  * matches `fn`, `async fn`, `pub fn`, `pub async fn`, `const fn`, `unsafe fn`
    at any indentation up to eight spaces (impl/trait nesting),
  * stops at the file's `#[cfg(test)]` module (scenario bodies are long by
    design; the probe is about production units), and
  * counts braces on a comment/literal-stripped copy of each line, so a brace
    inside a string or a char literal never moves the counter.
"""
import glob
import re

#: A declaration table is DATA, not a unit of logic: the line above such a
#: function carries `fn_size: data` and the probe leaves it alone (the
#: operation table and the hand-written wire schema are the two cases).
DATA_MARKER = "fn_size: data"

FN = re.compile(
    r"^\s{0,8}(?:pub(?:\([^)]*\))?\s+)?(?:const\s+|unsafe\s+|extern\s+\"[^\"]*\"\s+)*"
    r"(?:async\s+)?fn\s+([A-Za-z_0-9]+)"
)
LIMIT = 40


def code_only(line: str) -> str:
    """The line with comments and string/char literal contents removed."""
    out = []
    i = 0
    quote = None
    while i < len(line):
        ch = line[i]
        if quote:
            if ch == "\\":
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if line.startswith("//", i):
            break
        if ch in "\"'":
            # A lifetime (`'a`) is not a char literal: it has no closing quote
            # on this line and no escape.
            if ch == "'" and re.match(r"'[A-Za-z_][A-Za-z_0-9]*\b(?!')", line[i:]):
                out.append(ch)
                i += 1
                continue
            quote = ch
            i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


for path in sorted(glob.glob("crates/*/src/**/*.rs", recursive=True)):
    lines = open(path).read().splitlines()
    # A `#[cfg(test)]` module is the file's tail in this workspace: test bodies
    # are long by design (a scenario written out), and this probe is about the
    # production units.
    for stop, line in enumerate(lines):
        if line.strip() == "#[cfg(test)]":
            lines = lines[:stop]
            break
    index = 0
    while index < len(lines):
        match = FN.match(lines[index])
        if not match:
            index += 1
            continue
        if DATA_MARKER in lines[index - 1]:
            index += 1
            continue
        depth = 0
        opened = False
        cursor = index
        while cursor < len(lines):
            code = code_only(lines[cursor])
            depth += code.count("{") - code.count("}")
            if "{" in code:
                opened = True
            cursor += 1
            if opened and depth <= 0:
                break
        if cursor - index > LIMIT:
            print(f"{path}:{index + 1} {match.group(1)} len={cursor - index}")
        index = cursor
