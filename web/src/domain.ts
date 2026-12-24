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
