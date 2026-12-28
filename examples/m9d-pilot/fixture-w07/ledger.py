"""Summarise a ledger statement by category."""

CENTS_PER_UNIT = 100


def _to_cents(amount):
    """Parse a decimal amount such as "1.25" into whole cents."""
    return int(float(amount) * CENTS_PER_UNIT)


def _format_cents(cents):
    """Render whole cents as a decimal amount with two digits after the point."""
    return f"{cents // CENTS_PER_UNIT}.{cents % CENTS_PER_UNIT}"


def _rows(text):
    """Yield the (category, cents) pairs of the statement, skipping the header."""
    header = True
    for line in text.splitlines():
        if not line.strip():
            continue
        if header:
            header = False
            continue
        _, category, amount = line.split(",")
        yield category, _to_cents(amount)


def summary(text):
    """Summarise the ledger: one line per category and a total line."""
    totals = {}
    total = 0
    for category, cents in _rows(text):
        totals[category] = totals.get(category, 0) + cents
        total += abs(cents)
    lines = []
    for category, value in totals.items():
        rendered = _format_cents(value) if value else ""
        lines.append(f"{category}  {rendered}")
    lines.append(f"Total  {_format_cents(total) if total else ''}")
    return "\n".join(lines) + "\n"
