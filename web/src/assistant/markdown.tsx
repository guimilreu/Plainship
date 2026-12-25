import { Fragment, type ReactNode, memo } from 'react'
import { Link } from 'wouter'

/**
 * Shows the little Markdown that models write. It only ever makes elements from
 * the list below, so nothing in a text can become a script or an image that
 * tells somebody that it was seen.
 */
export const Markdown = memo(function Markdown({ text }: { text: string }) {
  return <>{blocks(text.split('\n'))}</>
})

const FENCE = /^\s*(```|~~~)/
const HEADING = /^\s{0,3}#{1,6}\s+(.*?)#*\s*$/
const ITEM = /^(\s*)(?:[-*+]|(\d{1,4})[.)])\s+(.*)$/
const RULE = /^\s*([-*_])(\s*\1){2,}\s*$/
const QUOTE = /^\s*>\s?/
const TABLE_RULE = /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/

function blocks(lines: string[]): ReactNode[] {
  const found: ReactNode[] = []
  const add = (node: (key: number) => ReactNode) => found.push(node(found.length))
  let i = 0
  /** Takes the lines from here while they belong together. */
  const take = (belongs: (line: string) => boolean) => {
    const start = i
    while (i < lines.length && belongs(lines[i]!)) i++
    return lines.slice(start, i)
  }
  while (i < lines.length) {
    const line = lines[i]!
    const heading = HEADING.exec(line)
    if (!line.trim()) {
      i++
    } else if (FENCE.test(line)) {
      const mark = FENCE.exec(line)![1]!
      i++
      const code = take((line) => !line.trimStart().startsWith(mark))
      i++
      add((key) => (
        <pre key={key} tabIndex={0}>
          <code>{code.join('\n')}</code>
        </pre>
      ))
    } else if (heading) {
      i++
      add((key) => (
        <p key={key} className="heading">
          {inline(heading[1]!)}
        </p>
      ))
    } else if (RULE.test(line)) {
      i++
      add((key) => <hr key={key} />)
    } else if (ITEM.test(line)) {
      const items = take((line) => ITEM.test(line) || (/^\s+\S/.test(line) && !FENCE.test(line)))
      add((key) => <Fragment key={key}>{list(items)}</Fragment>)
    } else if (QUOTE.test(line)) {
      const quoted = take((line) => QUOTE.test(line)).map((line) => line.replace(QUOTE, ''))
      add((key) => <blockquote key={key}>{blocks(quoted)}</blockquote>)
    } else if (line.includes('|') && TABLE_RULE.test(lines[i + 1] ?? '')) {
      const [head, , ...rows] = take((line) => line.includes('|'))
      add((key) => <Table key={key} head={cells(head!)} rows={rows.map(cells)} />)
    } else {
      const start = i
      const words = take(
        (line) =>
          i === start ||
          (!!line.trim() && ![FENCE, HEADING, ITEM, QUOTE, RULE].some((other) => other.test(line))),
      )
      add((key) => <p key={key}>{inline(words.join('\n'))}</p>)
    }
  }
  return found
}

function list(lines: string[]): ReactNode {
  const [, indent, number] = ITEM.exec(lines[0]!)!
  const items: { text: string; inside: string[] }[] = []
  for (const line of lines) {
    const item = ITEM.exec(line)
    if (item && item[1]!.length <= indent!.length + 1) {
      items.push({ text: item[3]!, inside: [] })
    } else {
      items.at(-1)?.inside.push(line)
    }
  }
  const content = items.map(({ text, inside }, index) => {
    const start = inside.findIndex((line) => ITEM.test(line))
    const more = start < 0 ? inside : inside.slice(0, start)
    return (
      <li key={index}>
        {inline([text, ...more.map((line) => line.trim())].join('\n'))}
        {start >= 0 && list(inside.slice(start))}
      </li>
    )
  })
  return number ? <ol start={Number(number)}>{content}</ol> : <ul>{content}</ul>
}

const cells = (line: string) =>
  line
    .trim()
    .replace(/^\||\|$/g, '')
    .split('|')
    .map((cell) => cell.trim())

function Table({ head, rows }: { head: string[]; rows: string[][] }) {
  return (
    <div className="table" tabIndex={0} role="group" aria-label="Table">
      <table>
        <thead>
          <tr>
            {head.map((cell, index) => (
              <th key={index}>{inline(cell)}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, index) => (
            <tr key={index}>
              {row.map((cell, index) => (
                <td key={index}>{inline(cell)}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

/** Each part has an end, so that a long text cannot make this slow. */
const INLINE = new RegExp(
  [
    /(`+)([^`]|[^`].{0,400}?[^`])\1(?!`)/,
    /\*\*(\S(?:.{0,400}?\S)?)\*\*/,
    /(?<![\w*])[*_](\S(?:.{0,400}?\S)?)[*_](?![\w*])/,
    /\[([^\]\n]{1,300})\]\(([^()\s]{1,2000})\)/,
    /(https?:\/\/[^\s<>()]*[^\s<>().,;:!?'"])/,
  ]
    .map((part) => part.source)
    .join('|'),
  's',
)

function inline(text: string): ReactNode[] {
  const found: ReactNode[] = []
  let rest = text
  while (rest) {
    const match = INLINE.exec(rest)
    if (!match) break
    if (match.index) found.push(rest.slice(0, match.index))
    const key = found.length
    const [whole, , code, strong, soft, label, target, address] = match
    if (code !== undefined) found.push(<code key={key}>{code}</code>)
    else if (strong !== undefined) found.push(<strong key={key}>{inline(strong)}</strong>)
    else if (soft !== undefined) found.push(<em key={key}>{inline(soft)}</em>)
    else found.push(link(key, label ?? address!, target ?? address!))
    rest = rest.slice(match.index + whole.length)
  }
  if (rest) found.push(rest)
  return found
}

/** Only to pages of the panel, and to other sites in a tab of their own. */
function link(key: number, label: string, target: string): ReactNode {
  if (/^\/(?![/\\])/.test(target)) {
    return (
      <Link key={key} href={target} className="link">
        {label}
      </Link>
    )
  }
  if (!/^https?:\/\//i.test(target)) return label
  // A label can say another address than the one it leads to.
  const isHonest = target.includes(label) || !/[.:/]/.test(label)
  return (
    <a key={key} href={target} className="link" target="_blank" rel="noreferrer">
      {isHonest ? label : target}
    </a>
  )
}
