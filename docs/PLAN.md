# Plan

This is the single source of truth for scope and architecture. Change it in the same commit as the decision it records.

## Principles

1. **Free, all of it.** No paid tier, no locked features, no limit on projects, services, or users.
2. **Light.** Target: the panel idles under 50 MB of memory with metrics collection on.
3. **Observable.** An operator can answer "what is wrong and since when?" without installing another tool.
4. **Private.** Plainship sends no usage data anywhere.

## Scope of v1

One server, managed from one web panel.

| Area | Included |
|---|---|
| Sources | GitHub repository, Dockerfile, prebuilt image |
| Networking | Custom domains, automatic HTTPS |
| Operations | Environment variables, rollback, zero-downtime deploys |
| Metrics | CPU, memory, disk, and network, for the server and each container, with history |
| Logs | Live and searchable, with configurable retention |
| Alerts | Failed deploys, unhealthy apps, and resource thresholds, by email and webhook |
| Databases | PostgreSQL, Redis |
| Backups | Scheduled backups to S3-compatible storage, and restore |
| Distribution | Installer, in-place upgrades, user documentation, security policy |

## After v1

Planned, in no fixed order:

- **Automation:** public API, CLI, MCP server, cron jobs
- **Deploys:** Docker Compose, pull request previews, scale to zero
- **Observability:** request metrics from the proxy, OpenTelemetry traces
- **Data:** MySQL, MariaDB, MongoDB, more backup destinations
- **Teams:** multiple users, access control, audit log
- **Scale:** multiple servers
- **Catalog:** one-click templates, image vulnerability scans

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
  Panel -->|admin API| Proxy
```

- **Rust** produces one static binary with the web UI embedded in it.
- **SQLite** stores state, so there is no database server to run or upgrade.
- **Caddy** runs in its own container. Restarting or upgrading Plainship must not interrupt app traffic.
- **Plain Docker, not Swarm.** A deploy starts the new container, waits for it to be healthy, switches the proxy, then stops the old one.

## Security rules

Access to the Docker socket is equivalent to root on the host, so a compromised panel means a compromised server.

1. Never build a shell string. Use the Docker API, or run a process with a separate argument list.
2. Validate names, paths, and domains where they enter the system.
3. Encrypt stored secrets, and never write them to logs.
4. Listen on loopback by default. Exposing the panel is an explicit choice.
5. Every endpoint requires authentication unless it is listed as public.

## Milestones

| # | Outcome | Done when |
|---|---|---|
| 0 | Foundation | The server starts, stops cleanly, and is checked in CI |
| 1 | Run an image | An authenticated user deploys an image and reads its logs |
| 2 | Serve it | The app answers on a custom domain over HTTPS, and a deploy drops no requests |
| 3 | Build from source | A push to GitHub builds and deploys, and rollback works |
| 4 | See everything | Metrics with history, log search, and alerts work within the memory target |
| 5 | Keep data safe | PostgreSQL and Redis run, back up to S3, and restore |
| 6 | Release v1 | A clean server goes from installer to deployed app using only the docs |

## Dependencies

A dependency is added in the commit that first uses it.

| Need | Choice | Why |
|---|---|---|
| HTTP server | `axum`, on `tokio` | Widely used and maintained |
| Docker API | `bollard` | Most complete Docker client for Rust; community maintained |
| Storage | SQLite through `sqlx` | Built-in migrations and checked queries |
| Builds without a Dockerfile | Railpack | Nixpacks is in maintenance mode and recommends it as the replacement |
| Web UI | React, TypeScript, Vite | Build-time only; the output is embedded in the binary |
