import { type ComponentProps, useId } from 'react'

interface FieldProps extends ComponentProps<'input'> {
  label: string
  hint?: string
}

/** The hint is read after the name of the field, and not as part of it. */
export function Field({ label, hint, ...input }: FieldProps) {
  const id = useId()
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <input id={id} aria-describedby={hint ? `${id}-hint` : undefined} {...input} />
      {hint && <small id={`${id}-hint`}>{hint}</small>}
    </div>
  )
}

/** For names, addresses, and code, which a phone must not correct. */
export const verbatim = { autoCapitalize: 'none', autoComplete: 'off', spellCheck: false } as const

export function ErrorText({ text }: { text: string | null }) {
  return (
    text && (
      <p className="error" role="alert">
        {text}
      </p>
    )
  )
}
