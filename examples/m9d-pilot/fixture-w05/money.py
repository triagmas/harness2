"""Money helpers: parse decimal amounts and render whole cents."""

CENTS_PER_UNIT = 100


def to_cents(amount):
    """Parse a decimal amount such as "1.25" into whole cents."""
    return int(float(amount) * CENTS_PER_UNIT)


def format_cents(cents):
    """Render whole cents as a decimal amount with two digits after the point."""
    return f"{cents // CENTS_PER_UNIT}.{cents % CENTS_PER_UNIT}"
