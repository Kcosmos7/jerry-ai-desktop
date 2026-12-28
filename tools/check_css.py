#!/usr/bin/env python3
"""Design-system guard for Jerry's CSS.

Raw hex colours must live in `web/tokens.css`: Soft Spectrum
(`designsystem.md`) makes every colour a variable so the whole palette
can be retuned in one place, and this script is what keeps that true.

The single deliberate exception is `#000` inside a `mask-image`
gradient. In a mask, black means "fully opaque" — it is an alpha stop,
not a colour choice, and there is no meaningful token for it. Only
`#000` / `#000000` is tolerated there; any *other* hex inside a mask is
still a violation, as is any hex anywhere else.

The mask exception is multiline-safe: a declaration's value runs to the
first `;` or `}` outside parentheses, so gradients that span many lines
are read as one value.

Usage:
    check_css.py FILE...     exit 1 and list violations
    check_css.py --self-test prove the rule itself still works
"""

import re
import sys

# Longest alternative first so #123456ab is not read as #123456.
HEX = re.compile(r"#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3})\b")

MASK_PROPS = {"mask", "-webkit-mask", "mask-image", "-webkit-mask-image"}
OK_IN_MASK = {"#000", "#000000"}

# A declaration may only begin where one can legally begin: at the start
# of the file or straight after `;`, `{` or `}`. Anchoring to line starts
# instead would silently skip a second declaration sharing a line (and
# would never see `color:` inside `.gate-card:hover { color: #fff; }`),
# which the self-test below pins down.
PROP_START = re.compile(r"\s*([-a-zA-Z]+)[ \t]*:")
COMMENT = re.compile(r"/\*.*?\*/", re.S)
VAR = re.compile(r"var\([^()]*\)")


def declarations(css):
    """Yield (property, value) for every declaration in `css`.

    A value runs to the first `;` or `}` outside parentheses, so
    multi-line gradients are read as one value rather than as a series of
    bogus declarations.
    """
    pos = 0
    end = len(css)
    boundary = True
    while pos < end:
        if boundary:
            match = PROP_START.match(css, pos)
            if match:
                prop = match.group(1)
                start = match.end()
                depth = 0
                i = start
                while i < end:
                    ch = css[i]
                    if ch == "(":
                        depth += 1
                    elif ch == ")":
                        depth = max(0, depth - 1)
                    elif depth == 0 and ch in ";}":
                        break
                    i += 1
                yield prop, css[start:i]
                # Land just past the terminator, still at a boundary.
                pos = i + 1 if i < end else end
                boundary = True
                continue
        boundary = css[pos] in ";{}"
        pos += 1


def violations(css):
    """Yield (property, hex, reason) for every raw hex that must move."""
    css = COMMENT.sub("", css)
    for prop, value in declarations(css):
        # var() is exactly how a colour is supposed to reach a property.
        value = VAR.sub("", value)
        for hit in HEX.findall(value):
            if prop in MASK_PROPS:
                if hit.lower() in OK_IN_MASK:
                    continue
                yield prop, hit, "only #000 is allowed as a mask stop"
            else:
                yield prop, hit, "use a tokens.css variable"


def check(paths):
    """Report violations across `paths`; True means clean."""
    clean = True
    for path in paths:
        try:
            with open(path, encoding="utf-8") as handle:
                css = handle.read()
        except OSError as error:
            print(f"❌ cannot read {path}: {error}")
            clean = False
            continue
        for prop, hit, reason in violations(css):
            print(f"❌ {path}: raw hex {hit} in `{prop}:` — {reason}")
            clean = False
    if clean:
        print("✅ no raw hex outside tokens.css")
    return clean


# Each case: (css snippet, True if it must be rejected).
SELF_TEST = [
    ("color: #fff;", True),
    ("background: #123456;", True),
    ("border-color: #abc123;", True),
    ("color: var(--text);", False),
    ("color: var(--a); background: #abc;", True),
    ("/* color: #fff; */", False),
    # The mask exception, single line and multiline.
    ("mask-image: linear-gradient(#000 0%, transparent 100%);", False),
    ("-webkit-mask-image: radial-gradient(#000000 30%, transparent 88%);", False),
    (
        "mask-image: radial-gradient(\n"
        "  ellipse at 50% 40%,\n"
        "  transparent 0,\n"
        "  #000 100%\n"
        ");",
        False,
    ),
    # ...but a mask is not a licence for arbitrary colour.
    ("mask-image: linear-gradient(#123456 0%);", True),
    ("-webkit-mask-image: linear-gradient(#fff 0%);", True),
    # A hex on the line after a mask property is still inside its value.
    ("mask-image: radial-gradient(\n  #0abc12 10%\n);", True),
    # A real colour property after a mask must still be caught.
    ("mask-image: linear-gradient(#000 0%, transparent 100%);\ncolor: #fff;", True),
    # Selectors that look like properties must not confuse the parser.
    (".gate-card:hover { color: #fff; }", True),
    (".gate-card:hover { color: var(--text); }", False),
    # The colon inside an at-rule condition is not a property, and must
    # not swallow the declaration that follows it.
    ("@media (min-width: 600px) { color: #fff; }", True),
    ("@media (min-width: 600px) { color: var(--text); }", False),
    # A second declaration sharing a line is still checked.
    ("color: var(--a); background: #abc;", True),
    # ...and a value that legitimately contains ';' inside a function.
    ("background: url(data:image/png;base64,AAAA); color: var(--a);", False),
]


def self_test():
    failures = 0
    for css, must_fail in SELF_TEST:
        found = list(violations(css))
        rejected = bool(found)
        if rejected != must_fail:
            failures += 1
            want = "reject" if must_fail else "accept"
            got = f"rejected ({found})" if rejected else "accepted"
            print(f"❌ self-test wanted {want}: {css!r} — was {got}")
        else:
            print(f"✅ {'reject' if must_fail else 'accept'}: {css!r}")
    if failures:
        print(f"\n{failures} self-test case(s) failed")
        return False
    print(f"\nall {len(SELF_TEST)} self-test cases passed")
    return True


def main(argv):
    if not argv:
        print(__doc__)
        return 2
    if argv[0] == "--self-test":
        return 0 if self_test() else 1
    return 0 if check(argv) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
