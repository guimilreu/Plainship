import { type ComponentProps, useId, useState } from 'react'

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

interface ConfirmProps {
  label: React.ReactNode
  /** What it changes, for someone who has to decide. */
  question: string
  yes: string
  onConfirm: () => void
  disabled?: boolean
  className?: string
  /** For a button that only has an icon. */
  name?: string
}

/** A button that asks before it does something that is hard to take back. */
export function Confirm(props: ConfirmProps) {
  const { label, question, yes, onConfirm, disabled, className = 'pill', name } = props
  const [asking, setAsking] = useState(false)
  if (!asking) {
    return (
      <button
        type="button"
        className={className}
        disabled={disabled}
        onClick={() => setAsking(true)}
        aria-label={name}
        title={name}
      >
        {label}
      </button>
    )
  }
  return (
    <div className="confirm" role="group" aria-label={question}>
      <p>{question}</p>
      <div className="row">
        <button
          type="button"
          className="pill danger"
          disabled={disabled}
          onClick={() => {
            setAsking(false)
            onConfirm()
          }}
        >
          {yes}
        </button>
        <button type="button" className="pill" onClick={() => setAsking(false)} autoFocus>
          Cancel
        </button>
      </div>
    </div>
  )
}
