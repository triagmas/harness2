# m9d pilot w05 fixture

A small disposable project used by the M9-D W05 origin task. It renders the text of a receipt:

- `money.py` — helpers for amounts written as decimal strings and for whole cents;
- `formatting.py` — a helper that joins the values of one line;
- `receipt.py` — the receipt lines: one item line, the totals row and the prose line under the
  table.

## Task

Make `python3 -m unittest -q` pass without editing the tests.

## Check

    python3 -m unittest -q

The suite is the contract. The project uses only the Python standard library.
