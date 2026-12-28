"""Receipt lines built from the money and formatting helpers."""

import formatting
import money


def item_line(name, amount):
    """One receipt line: the item name and its amount."""
    return formatting.join([name, money.format_cents(money.to_cents(amount))])


def totals_row(values):
    """The compact totals row: values separated by bare commas, with no spaces."""
    return formatting.join(values)


def footer(items):
    """A prose line listing the item names."""
    return "Items: " + formatting.join(items)
