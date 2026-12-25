# Plan

This is the single source of truth for scope and architecture. Change it in the same commit as the decision it records.

## Principles

1. **Free, all of it.** No paid tier, no locked features, no limit on projects, services, or users.
2. **Light.** Target: the panel idles under 50 MB of memory with metrics collection on.
3. **Observable.** An operator can answer "what is wrong and since when?" without installing another tool.
4. **Private.** Plainship sends no usage data anywhere.

## Scope of 1.0.0

One server, one administrator, one web panel.

| Area | Included |
|---|---|
| Sources | GitHub repository, Dockerfile, prebuilt image |
| Networking | Custom domains, automatic HTTPS |
| Operations | Environment variables, health checks, memory and CPU limits, rollback, zero-downtime deploys |
| Overview | Server usage and every app on one screen, with problems first |
| Metrics | CPU, memory, disk, and network, for the server and each container, with history |
| Logs | Live and searchable, with configurable retention |
| Rewind | Move the whole panel to any moment in the retained history: states, metrics, logs, and deploys together |
| Alerts | Failed deploys, crashed apps, and resource thresholds, by email and webhook |
| Databases | PostgreSQL, Redis |
| Backups | Scheduled backups to S3-compatible storage, and restore |
| Distribution | Installer, in-place upgrades, user documentation, security policy |

## After 1.0.0

Planned, in no fixed order:

- **Automation:** public API, CLI
- **Deploys:** Docker Compose, pull request previews, scale to zero
- **Observability:** request metrics from the proxy, OpenTelemetry traces
- **Sources:** private images, other Git providers
- **Data:** more backup destinations
- **Teams:** multiple users, access control
- **Scale:** multiple servers
- **Security:** image vulnerability scans

## Architecture

```mermaid
flowchart LR
  Browser --> Panel[Plainship binary: UI and API]
  GitHub[GitHub webhooks] --> Panel
  Panel --> DB[(SQLite)]
  Panel --> Docker[Docker Engine API]
  Panel --> Builder[BuildKit]
  Builder --> Docker
  Docker --> Apps[App and database containers]
  Internet --> Proxy[Caddy] --> Apps
  Panel -->|routes| Proxy
```

- **Rust** produces one static binary with the web UI embedded in it.
- **SQLite** stores state, so there is no database server to run or upgrade. Metrics and logs have a file each, so their size and their work never get in the way of the state.
- **Metrics** are sampled every 10 seconds and kept for a day, then summarized by minute for 14 days and by 10 minutes for 90. Each summary keeps the highest CPU and memory, because a short peak is often what explains a crash.
- **Caddy** runs in its own container. Restarting or upgrading Plainship must not interrupt app traffic. Its admin API can change every route, so it is never on the network that apps use: Plainship runs commands inside the container instead.
- **Plain Docker, not Swarm.** A deploy starts the new container, waits for it to be healthy, switches the proxy, then stops the old one. The switch replaces a file that the route reads, because reloading Caddy can close a connection that a visitor is about to use.
- **An app with folders stops first,** because two versions must not write to the same files. If the new version does not start, the old one comes back. Databases are apps with a folder.
- **The installer is the binary.** The script only downloads it, and an upgrade does the same and lets the new version install itself, so the steps are always the ones that the new version needs. The state is copied before, and the service tells systemd when it is ready, which is how an upgrade knows that it worked.
- **Backups of databases are dumps, not copies of their files,** so they also restore into a newer version of PostgreSQL. All backups stream to the storage in parts, and are never written to the disk of the server first. A restore fills new volumes while the current ones are in use, so one that fails changes nothing, and one that was a mistake can be undone for three days.

- **The assistant is a client of the same API.** Its tools are one table of requests to the panel's own routes, so it can do nothing that the interface cannot. The table says which ones wait for a person, and a test fails when a new route is not in it.
- **Upgrades from the panel** go through a file that says only which version. A systemd unit that runs as root checks it again and does the rest, so the panel itself keeps running without rights.

## Security rules

Access to the Docker socket is equivalent to root on the host, so a compromised panel means a compromised server.

1. Never put anything that a user wrote into a shell string. Use the Docker API, or run a process with a separate argument list.
2. Validate names, paths, and domains where they enter the system.
3. Encrypt stored secrets, and never write them to logs.
4. Listen on loopback by default. Exposing the panel is an explicit choice.
5. Every endpoint requires authentication unless it is listed as public.

## App states

A state is always written as a word, never shown by color alone.

| State | Entered when |
|---|---|
| Running | The container is up, after its health check passed |
| Deploying | A new version is being built or started |
| High usage | Memory or CPU stays above a threshold while the app still runs |
| Deploy failed | The new version did not start; the previous one still serves traffic |
| Crashed | The app stopped without being asked to |
| Stopped | A person stopped the app |

## Road to 1.0.0

Each milestone is a tagged release that works on its own. A milestone ships when its "done when" is demonstrated on a clean Linux server, not only on a development machine.

### 0.1.0: Run an image

- First-run setup protected by a one-time token, sign-in, and sessions
- Deploy, stop, restart, and remove an app from a prebuilt image
- Live logs, app states, and the overview screen

**Done when** a signed-in administrator deploys an image, watches its logs, and sees it crash and recover on the overview.

### 0.2.0: Serve it

- Caddy managed by Plainship, custom domains, automatic HTTPS
- Environment variables, encrypted at rest
- Health checks, resource limits, and traffic switching between versions

**Done when** an app answers on its own domain over HTTPS, and a deploy under constant load drops no requests.

### 0.3.0: Build from source

- GitHub App connection, push to deploy
- Builds from a Dockerfile, or without one through Railpack
- Build logs, deploy history, and rollback

**Done when** a push to GitHub reaches the live domain, a broken push leaves the old version serving, and rollback restores any retained version.

### 0.4.0: See everything

- Metrics for the server and every container, downsampled as they age
- Log storage, search, and retention
- Rewind, thresholds, and alerts by email and webhook

**Done when** an operator can find the cause of a crash from the previous day without a terminal, within the memory target.

### 0.5.0: Keep data safe

- PostgreSQL and Redis as managed services
- Persistent volumes
- Scheduled backups to S3-compatible storage, verification, and restore

**Done when** a database is destroyed and restored from its latest backup using only the panel.

### 0.9.0: Release candidate

- One-command installer and in-place upgrades that can be reverted
- User documentation and a security policy
- Security review of authentication, the Docker boundary, and every input
- Accessibility review of every screen

**Done when** someone who has never used Plainship goes from a clean server to a deployed app using only the documentation.

### 1.0.0

1.0.0 is 0.9.0 with its problems fixed. It adds no features. All of these must hold, and CI checks all but the fifth on every change:

- [x] The panel idles under 50 MB of memory while collecting metrics from 20 apps. It used 17 MB in [`tests/install.sh`](../tests/install.sh).
- [x] Upgrading Plainship does not interrupt a running app. Someone visits one during an upgrade and the way back, and no visit fails.
- [x] An upgrade from every 0.x release since 0.5.0 keeps all data. The same test starts from each of them.
- [x] A backup restores on a different server. In [`tests/e2e/data.rs`](../tests/e2e/data.rs), a second installation that knows only the storage restores what the first one saved.
- [x] No known critical or high severity vulnerability is open. The review before 0.9.0 found none that serious, its five medium findings are fixed, and no dependency had a known vulnerability on 24 December 2026.
- [x] Every screen works with a keyboard and at 360 px wide. [`web/tests`](../web/tests/panel.spec.ts) goes through each one.

### 1.1.0: Anyone can put something online

- An assistant in the panel that works with the administrator's own key, and an MCP server with the same tools
- One-click catalog, MySQL, MariaDB, MongoDB, scheduled tasks, and redirects between domains
- Terminal and files of an app, activity, and two-factor sign-in
- Backup of the whole panel, upgrades from the panel, and disk cleaning

**Done when** a server is lost and comes back from the storage and the recovery code alone, and the assistant deletes nothing until a person agrees. Both are tests in [`tests/e2e`](../tests/e2e).

## Risks

| Risk | Response |
|---|---|
| Builds exhaust a small server and take apps down | Builds get half of the memory and yield the CPU to the apps, and run one at a time |
| Metrics and logs fill the disk | Logs have a hard limit of 500 MB, or what the administrator chooses, and the app that writes the most loses its lines first. Metrics have a fixed number of rows for each app |
| Something that the assistant reads tells it to do harm | The panel, and not the model, stops every request that deletes, replaces, runs, or exposes something until a person confirms exactly that request. Known secrets are removed from what it reads |
| `bollard` falls behind the Docker API | Keep Docker calls behind one module |
| Scope grows faster than the product | New ideas go to "After 1.0.0" unless something else leaves 1.0.0 |

## Dependencies

A dependency is added in the commit that first uses it.

| Need | Choice | Why |
|---|---|---|
| HTTP server | `axum`, on `tokio` | Widely used and maintained |
| Docker API | `bollard` | Most complete Docker client for Rust; community maintained |
| Storage | SQLite through `sqlx` | Built-in migrations, and values are always bound |
| Backup storage | `rusty-s3`, and `flate2` | Only signs requests, which go through the HTTP client that is already there. The whole AWS SDK is many times larger |
| Secrets at rest | `chacha20poly1305` | Pure Rust, from RustCrypto |
| Builds | BuildKit without privileges, in its own container | Limits on memory and CPU, and its cache has a maximum size. It stops when nothing is being built |
| Builds without a Dockerfile | Railpack | Nixpacks is in maintenance mode and recommends it as the replacement |
| Two-factor codes | `sha1`, `hmac`, and `uqr` for the QR code | Authenticator apps only agree on SHA-1 |
| Terminal | `@xterm/xterm` | What VS Code uses. It loads only when a terminal opens |
| Web UI | React, TypeScript, Vite | Build-time only; the output is embedded in the binary |
