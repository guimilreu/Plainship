import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import type { AddressInfo } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

type Files = Record<string, string>

export interface FakeGitHub {
  url: string
  commit: (message: string, files: Files) => void
  close: () => void
}

/** Answers like GitHub, for a panel at `panel`. The real one needs an account. */
export async function startGitHub(panel: string): Promise<FakeGitHub> {
  const commits: { message: string; files: Files }[] = [{ message: 'Start', files: {} }]
  let url = ''
  const repository = { full_name: 'acme/shop', private: true, default_branch: 'main' }

  const answer = (path: string): unknown => {
    if (path === '/app-manifests/right-code/conversions') {
      return {
        id: 7,
        slug: 'plainship-test',
        html_url: `${url}/apps/plainship-test`,
        pem: execFileSync('openssl', ['genrsa', '2048'], { encoding: 'utf8', stdio: 'pipe' }),
        webhook_secret: 'a secret that signs webhooks',
      }
    }
    if (path === '/app/installations') return [{ id: 5 }]
    if (path === '/app/installations/5/access_tokens') return { token: 'token' }
    if (path === '/installation/repositories') return { repositories: [repository] }
    if (path === '/repos/acme/shop') return repository
    if (path === '/repos/acme/shop/installation') return { id: 5 }
    if (path === '/repos/acme/shop/commits/heads%2Fmain') {
      const last = commits.length - 1
      const sha = `${String(last).padStart(7, '0')}${'0'.repeat(33)}`
      return { sha, commit: { message: commits[last]!.message } }
    }
  }

  const server = createServer((request, response) => {
    const path = new URL(request.url!, 'http://github').pathname
    if (path === '/apps/plainship-test/installations/new') {
      response.writeHead(302, { location: `${panel}/github?installation_id=5` }).end()
      return
    }
    const tarball = /^\/repos\/acme\/shop\/tarball\/(\d{7})/.exec(path)
    if (tarball) {
      response.end(pack(commits[Number(tarball[1])]!.files))
      return
    }
    const data = answer(path)
    response.writeHead(data ? 200 : 404).end(JSON.stringify(data ?? {}))
  })
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve))
  url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`
  return {
    url,
    commit: (message, files) => commits.push({ message, files }),
    close: () => server.close(),
  }
}

/** Everything inside one directory, compressed, as GitHub sends it. */
function pack(files: Files): Buffer {
  const dir = mkdtempSync(join(tmpdir(), 'plainship-code-'))
  mkdirSync(join(dir, 'acme-shop'))
  for (const [name, content] of Object.entries(files)) {
    writeFileSync(join(dir, 'acme-shop', name), content)
  }
  // Everything belongs to root, as in what GitHub sends.
  const owner =
    process.platform === 'darwin' ? ['--uid=0', '--gid=0'] : ['--owner=0', '--group=0']
  const archive = execFileSync('tar', ['--no-xattrs', ...owner, '-czf', '-', '-C', dir, 'acme-shop'], {
    // macOS adds files of its own otherwise.
    env: { ...process.env, COPYFILE_DISABLE: '1' },
  })
  rmSync(dir, { recursive: true })
  return archive
}
