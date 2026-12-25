import type { Destination } from './api'
import { Field, verbatim } from './form'

/** The place where backups are, for a form that has other things too. */
export function StorageFields({ saved }: { saved?: Destination | null }) {
  return (
    <div className="fields">
      <Field
        label="Endpoint"
        name="endpoint"
        type="url"
        defaultValue={saved?.endpoint}
        placeholder="https://s3.eu-west-1.amazonaws.com"
        required
        {...verbatim}
      />
      <Field
        label="Region"
        hint="Some storages have none."
        name="region"
        defaultValue={saved?.region}
        placeholder="eu-west-1"
        {...verbatim}
      />
      <Field label="Bucket" name="bucket" defaultValue={saved?.bucket} required {...verbatim} />
      <Field
        label="Folder"
        hint="For a bucket that has other things too."
        name="folder"
        defaultValue={saved?.folder}
        placeholder="plainship"
        {...verbatim}
      />
      <Field
        label="Access key"
        name="access_key"
        defaultValue={saved?.access_key}
        required
        {...verbatim}
      />
      <Field
        label="Secret key"
        name="secret_key"
        type="password"
        placeholder={saved ? 'Saved' : ''}
        required={!saved}
        autoComplete="new-password"
      />
    </div>
  )
}

export function readStorage(form: FormData): Destination {
  const text = (name: string) => String(form.get(name)).trim()
  return {
    endpoint: text('endpoint'),
    region: text('region'),
    bucket: text('bucket'),
    folder: text('folder'),
    access_key: text('access_key'),
    secret_key: text('secret_key') || null,
  }
}
