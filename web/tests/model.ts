import { type ServerResponse, createServer } from 'node:http'
import type { AddressInfo } from 'node:net'

export interface FakeModel {
  url: string
  close: () => void
}

interface Message {
  role: string
  content: string | null
}

const REPORT = `**{app}** is fine now. Here is what I looked at:

1. The *logs* of the last hour
2. Its \`memory\`, which is low

| What | Now |
| --- | --- |
| State | Running |

See [its page](/apps/{app}), and never <img src=x onerror=alert(1)> this.`

/** Answers like a server that is compatible with OpenAI, about `app`. */
export async function startModel(app: string): Promise<FakeModel> {
  const send = async (response: ServerResponse, chunks: object[]) => {
    for (const chunk of chunks) {
      response.write(`data: ${JSON.stringify(chunk)}\n\n`)
      await new Promise((resolve) => setTimeout(resolve, 15))
    }
    response.end('data: [DONE]\n\n')
  }
  const usage = { choices: [], usage: { prompt_tokens: 1200, completion_tokens: 80 } }
  const words = (text: string) => [
    ...text.split(/(?<= )/).map((content) => ({ choices: [{ index: 0, delta: { content } }] })),
    { choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] },
    usage,
  ]
  const use = (name: string) => [
    {
      choices: [
        {
          index: 0,
          delta: {
            tool_calls: [
              {
                index: 0,
                id: `call-${name}`,
                type: 'function',
                function: { name, arguments: JSON.stringify({ name: app }) },
              },
            ],
          },
        },
      ],
    },
    { choices: [{ index: 0, delta: {}, finish_reason: 'tool_calls' }] },
    usage,
  ]

  const server = createServer(async (request, response) => {
    if (request.headers.authorization !== 'Bearer key-of-the-test') {
      response.writeHead(401).end('{"error":{"message":"Incorrect API key"}}')
      return
    }
    if (request.url === '/v1/models') {
      response.end('{"data":[{"id":"small-model"},{"id":"large-model"}]}')
      return
    }
    let body = ''
    for await (const chunk of request) body += chunk
    const { messages } = JSON.parse(body) as { messages: Message[] }
    const last = messages.at(-1)!
    const asked = messages.findLast(({ role }) => role === 'user')!.content!
    response.writeHead(200, { 'content-type': 'text/event-stream' })
    if (last.role !== 'user') {
      const text = asked.includes('Delete') ? 'That is up to you.' : REPORT.replaceAll('{app}', app)
      await send(response, words(text))
    } else if (asked.includes('Delete')) {
      await send(response, use('delete_app'))
    } else if (asked.includes('Restart')) {
      await send(response, use('restart_app'))
    } else if (asked.includes('long')) {
      await send(response, words('And so on. '.repeat(2000)))
    } else {
      await send(response, words(REPORT.replaceAll('{app}', app)))
    }
  })
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve))
  return {
    url: `http://127.0.0.1:${(server.address() as AddressInfo).port}/v1`,
    close: () => {
      server.closeAllConnections()
      server.close()
    },
  }
}
