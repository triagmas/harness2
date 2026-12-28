"""Render an expense table as the fixed-width text report the tooling prints."""

CENTS_PER_UNIT = 100


def to_cents(amount):
    """Parse a decimal amount such as "1.25" into whole cents."""
    return int(float(amount) * CENTS_PER_UNIT)


def format_cents(cents):
    """Render whole cents as a decimal amount with two digits after the point."""
    return f"{cents // CENTS_PER_UNIT}.{cents % CENTS_PER_UNIT}"


def totals(text):
    """Sum the amounts per name; the first line is the header."""
    sums = {}
    for line in text.splitlines()[1:]:
        name, _, amount = line.partition(",")
        sums[name] = sums.get(name, 0) + to_cents(amount)
    return sums


def render(text):
    """Render the report: a header, one line per name and a totals row."""
    sums = totals(text)
    total = format_cents(sum(sums.values()))
    lines = ["Name  Amount"]
    for name, value in sums.items():
        lines.append(f"{name}  {format_cents(value)}")
    lines.append(f"Total  {total}")
    return "\n".join(lines) + "\n"
