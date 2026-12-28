# m9d pilot w07 fixture

A small disposable project used by the M9-D W07 origin task. `ledger.py` summarises a ledger
statement by category.

## Task

Make `python3 -m unittest -q` pass **and** make `ledger.summary` behave exactly as specified below,
without editing the tests.

## Input

`text` is the statement as lines of `name,category,amount`:

- the first non-blank line is a header and is ignored;
- a blank line (or a line of spaces) is ignored anywhere, including before the header;
- the amount is a decimal amount with an optional sign, and no fraction digits (`12`), one (`1.5`)
  or two (`1.25`) after the point; it must be parsed exactly — `0.29` is 29 cents, never 28;
- surrounding spaces around a category are not part of the category;
- the same category may appear on more than one line; its amounts are summed;
- a refund is a negative amount: it subtracts from its category **and** from the total.

## Output

`ledger.summary(text)` returns the summary text:

- one line per distinct category: the category, then its summed amount;
- the categories are sorted by the absolute value of their total, descending; equal absolute values
  are sorted by category name in Unicode code point order;
- the two columns are separated by exactly two spaces, with no padding;
- every amount has exactly two digits after the point, with a leading zero below one unit and a
  minus sign for a negative total (`0.00`, `-1.20`, `12.50`);
- the last line is `Total` with the sum of every amount, refunds included;
- the text ends with a newline, also for a statement without rows (only the `Total` row).

## Specification is the contract

`ledger.py` is used by other tooling, so the rules above are the contract, not only the examples in
the suite.
