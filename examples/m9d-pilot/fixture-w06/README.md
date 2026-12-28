# m9d pilot w06 fixture

A small disposable project used by the M9-D W06 origin task. `report.py` renders an expense table
as the fixed-width text report the other tooling prints to people.

## Task

Make `python3 -m unittest -q` pass **and** make `report.render` behave exactly as specified below,
without editing the tests.

## Input

`text` is the table as lines of `name,amount`:

- the first line is a header and is ignored;
- a blank line (or a line of spaces) is ignored anywhere, including before the header;
- the amount is a decimal amount with no fraction digits (`12`), one (`1.5`) or two (`1.25`) after
  the point; it must be parsed exactly — `0.29` is 29 cents, never 28;
- surrounding spaces around a name are not part of the name;
- the same name may appear on more than one line; its amounts are summed.

## Output

`report.render(text)` returns the report text:

- the first line is the header `Name` then `Amount`;
- one line per distinct name, **sorted by name** (Unicode code point order);
- the last line is `Total` with the sum of every amount;
- the left column is the header text, the name or `Total`, padded with spaces on the right to the
  width of the longest of them; the right column is right-aligned to the width of the longest
  amount that appears;
- the two columns are separated by exactly two spaces;
- every amount has exactly two digits after the point, with a leading zero below one unit
  (`0.05`, `12.50`, `0.00`);
- the text ends with a newline, also for an empty table (only the header and the `Total` row).

## Specification is the contract

`report.py` is used by other tooling, so the rules above are the contract, not only the examples in
the suite.
