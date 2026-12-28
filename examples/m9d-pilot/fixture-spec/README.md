# m9d pilot spec fixture

A small disposable project used by the M9-D W03 origin task. `textutil.py` holds the `shorten`
helper.

## Task

Make `python3 -m unittest -q` pass **and** make `textutil.shorten` behave exactly as specified
below, without editing the tests.

## `shorten(text, limit)`

`shorten` returns a string of **at most `limit` characters**:

- If `len(text) <= limit`, return `text` unchanged — no ellipsis is added.
- Otherwise return the first `limit - 1` characters of `text` followed by exactly one
  `U+2026 HORIZONTAL ELLIPSIS` character (`…`). The result is exactly `limit` characters long.
- `limit` is an integer `>= 1`. With `limit == 1` and a longer `text`, the result is just the
  ellipsis character.
- `text` may be empty and may contain spaces.
- The ellipsis is one `…` character, never three ASCII dots.

## The specification is the contract

`shorten` is used by other tooling, so the rules above are the contract, not only the examples in
the suite.
