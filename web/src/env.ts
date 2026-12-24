import type { Variable } from './api'

/** `NAME=value`, where a value in quotes can have more than one line. */
const VARIABLE =
  /^[ \t]*(?:export[ \t]+)?([A-Za-z_]\w*)[ \t]*=[ \t]*(?:"((?:\\[^]|[^"\\])*)"|'([^']*)'|(.*?))[ \t]*(?:(?<=[\s=])#.*)?$/gm
const ESCAPED: Record<string, string> = { n: '\n', '"': '"', '\\': '\\' }

interface Pasted {
  variables: Variable[]
  /** Names that a variable cannot have. */
  ignored: string[]
}

/** Reads a `.env` file. */
export function parseEnv(pasted: string): Pasted {
  const text = pasted.replaceAll('\r\n', '\n')
  const variables = [...text.matchAll(VARIABLE)].map(([, key, double, single, plain]) => ({
    key: key!,
    value: double?.replace(/\\(["\\n])/g, (_, c: string) => ESCAPED[c]!) ?? single ?? plain ?? '',
  }))
  const rest = text.replace(VARIABLE, '')
  const ignored = [...rest.matchAll(/^[ \t]*(?:export[ \t]+)?([\w.-]+)[ \t]*=/gm)]
  return { variables, ignored: ignored.map(([, name]) => name!) }
}
