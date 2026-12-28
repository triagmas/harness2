const numberFormat = new Intl.NumberFormat("ru-RU")

export function formatNumber(value: number): string {
  return numberFormat.format(value)
}

export function plural(
  value: number,
  one: string,
  few: string,
  many: string
): string {
  const mod10 = value % 10
  const mod100 = value % 100
  if (mod10 === 1 && mod100 !== 11) {
    return one
  }
  if (mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14)) {
    return few
  }
  return many
}

export function percent(part: number, total: number): number {
  if (total <= 0) {
    return 0
  }
  return Math.round((part / total) * 100)
}
