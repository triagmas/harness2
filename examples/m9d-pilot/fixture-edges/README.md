# m9d pilot edges fixture

A small disposable project used by the M9-D W04 origin task. `durations.py` holds two helpers for
the duration strings the other tooling shows to people: `parse_duration` and `format_duration`.

## Task

Make `python3 -m unittest -q` pass **and** make both helpers behave exactly as specified below,
without editing the tests.

## The specification is the contract

`parse_duration` and `format_duration` are used by other tooling, so the rules in this file are the
contract, not only the examples in the suite. `python3 -m unittest -q` covers a few ordinary cases;
every rule here is part of what the helpers must do.

## `parse_duration(text) -> int`

`parse_duration` returns the whole number of seconds described by `text`.

- A duration is one or more segments written back to back: `1h30m`, `90m`, `45s`, `1h1m1s`.
- A segment is one or more ASCII digits followed by exactly one unit letter. Leading zeros are
  allowed: `05m` is `5m`.
- The units are `h` (hours), `m` (minutes) and `s` (seconds), and the letter is case-insensitive:
  `1H30M` equals `1h30m`. A unit letter outside `h`, `m`, `s` makes the text invalid (`1d`).
- There are no fractions: `1.5h` is invalid.
- Spaces are allowed **between** segments, in any number: `1h 5m` and `1h  5m` are valid. Only
  the ASCII space separates segments; a tab is not a separator. A space before the first
  segment or after the last segment is invalid (`1h ` and ` 1h`), and so is a text made only
  of spaces.
- Within one text every unit appears **at most once**: `1h2h` is invalid, and so is `1h1h30m`.
- Segments are written in strictly decreasing unit order: `1h30m`, `1h30m20s`, `90m`, `45s`.
  `30m1h` is invalid, and so are `1s1h` and `1m1h`.
- An empty text, a text without a unit (`30`), or any other trailing text (`1h30`, `abc`) is
  invalid.
- A negative duration cannot be written: `-5s` is invalid.

Invalid input raises `ValueError` whose message starts with `invalid duration: `.

## `format_duration(seconds) -> str`

`format_duration` renders a whole number of seconds in the canonical form:

- Only the non-zero components appear, in decreasing unit order, with no spaces: `5400` is
  `1h30m`, `90` is `1m30s`, `3600` is `1h`, `59` is `59s`.
- Zero renders as `0s`.
- `seconds` is an integer `>= 0`; a negative value is invalid and raises `ValueError` whose
  message starts with `invalid duration: `.

## Round trip

For every integer `n >= 0`, `parse_duration(format_duration(n)) == n`.
