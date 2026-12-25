/** Accepts what people paste, such as `https://Café.com/menu`, and returns the
 * form that DNS uses. The server says what is wrong with anything else. */
export function toDomain(text: string): string {
  const trimmed = text.trim()
  try {
    return new URL(trimmed.includes('://') ? trimmed : `https://${trimmed}`).hostname
  } catch {
    return trimmed
  }
}

/**
 * The other name that people try, with or without `www`. Nothing for a name like
 * `shop.example.com`, where nobody would. `example.com.br` is not one of those.
 */
export function counterpart(domain: string): string | null {
  if (domain.startsWith('www.')) return domain.slice(4)
  const isMain = /^[^.]+\.([^.]+|[^.]{2,3}\.[^.]{2})$/.test(domain)
  return isMain ? `www.${domain}` : null
}
