# Plainship

[![CI](https://github.com/guimilreu/Plainship/actions/workflows/ci.yml/badge.svg)](https://github.com/guimilreu/Plainship/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

Plainship is a self-hosted panel for deploying apps and databases to your own server. Connect a repository or choose a Docker image, and Plainship builds it, runs it, gives it a domain with HTTPS, and shows you how it is doing.

It is free, all of it: no paid plan, no locked features, no project limit.

> [!WARNING]
> **Plainship is pre-alpha and cannot deploy anything yet.** Today this repository contains the server skeleton and the plan. It is developed in the open from the first commit. Do not run it on a public server.

**Contents:** [Why](#why) · [Features](#features) · [Comparison](#how-it-compares-with-easypanel) · [How it works](#how-it-works) · [Security](#security) · [Roadmap](#roadmap) · [Development](#development) · [Contributing](#contributing) · [FAQ](#faq)

## Why

Running your own server is cheap. Running it comfortably often means paying for the panel, giving it a good part of the server's memory, or installing a second set of tools to find out why something broke at 3 a.m.

Plainship is built around four commitments:

1. **Free.** Everything is Apache-2.0. There is no paid edition to move features into.
2. **Light.** One binary with the web interface inside it, and no separate database, queue, or runtime to operate. The target is under 50 MB of memory at idle, with metrics collection on.
3. **Observable.** You can answer "what is wrong, and since when?" without installing anything else.
4. **Private.** Plainship sends no usage data anywhere. Your metrics and logs stay on your server.

## Features

This is the scope of version 1.0.0: one server, one administrator, one web panel. **None of it is available yet.** The [roadmap](#roadmap) shows which release brings each part.

### Deploy

- Deploy from a GitHub repository, a Dockerfile, or a prebuilt image
- Push to deploy, with or without a Dockerfile
- Switch versions without downtime: the new one must be healthy before it receives traffic
- Roll back to any retained version
- Environment variables, encrypted at rest
- Health checks, and memory and CPU limits

### Networking

- Custom domains
- HTTPS certificates that are issued and renewed automatically

### See what is happening

- CPU, memory, disk, and network, with history, for the server and for each app
- Logs that are live and searchable, with retention you control
- Rewind: move the panel to an earlier moment and see its states, metrics, logs, and deploys together
- Alerts by email and webhook for crashes, failed deploys, and resource thresholds

### Data

- PostgreSQL and Redis as managed services
- Persistent volumes
- Scheduled backups to S3-compatible storage, with verification and restore

### After 1.0.0

Public API, CLI, and MCP server. Docker Compose. Pull request previews. More databases. Multiple users with access control. Multiple servers. One-click templates. The full list is in the [plan](docs/PLAN.md#after-100).

## How it compares with Easypanel

[Easypanel](https://easypanel.io) is the product that inspired this one. It is mature and works today; Plainship does not. This is where the two differ by design:

| | Easypanel | Plainship |
|---|---|---|
| Price | Free plan, and paid plans per server | Free |
| Projects | 3 on the free plan | No limit |
| Metrics | Basic on the free plan, advanced on paid plans | All included, planned for 0.4.0 |
| Notifications | Paid plans | Included, planned for 0.4.0 |
| Database backups | Paid plans | Included, planned for 0.5.0 |
| Multiple users | Paid plans | Included, planned after 1.0.0 |
| One-click templates | More than 890, free | Planned after 1.0.0 |
| API, CLI, and MCP | Available, free | Planned after 1.0.0 |
| Containers | Docker Swarm | Plain Docker |

Easypanel details come from its [pricing page](https://easypanel.io/pricing) and [documentation](https://easypanel.io/docs) in December 2026. If something changed, please open an issue.

## How it works

Plainship is a single Rust program that talks to Docker on your server. This is what the design does when you push a commit:

```mermaid
flowchart LR
  Push[Push to GitHub] --> Build[Build an image]
  Build --> Start[Start the new container]
  Start --> Check{Healthy?}
  Check -->|yes| Switch[Send traffic to it]
  Switch --> Stop[Stop the old container]
  Check -->|no| Keep[Keep the old version running]
```

| Part | Choice | Reason |
|---|---|---|
| Server | Rust, with `axum` | One static binary with low memory use |
| Interface | React and TypeScript | Compiled into the binary, so there is no Node.js on the server |
| State | SQLite | No database server to run, upgrade, or back up separately |
| Containers | Docker Engine API | Works with the Docker you already have, without Swarm |
| Proxy and HTTPS | Caddy, in its own container | Your apps stay online while Plainship restarts or upgrades |
| Builds without a Dockerfile | Railpack | Detects the language and builds the image |

The server is the only part that exists today. The reasoning and the risks are in the [plan](docs/PLAN.md#architecture).

## Security

A deployment panel controls Docker, and access to Docker is equivalent to root on the server. These rules apply to every change:

- User input never becomes part of a shell command.
- Names, paths, and domains are validated where they enter the system.
- Secrets are encrypted at rest and never written to logs.
- The panel listens only on the local machine unless you choose to expose it.
- Every endpoint requires authentication unless it is explicitly listed as public.

There is no release to protect yet, so please report problems as [issues](https://github.com/guimilreu/Plainship/issues). A security policy and a security review are part of the road to 1.0.0.

## Roadmap

Each milestone is a release that is useful on its own. It ships when it is demonstrated on a clean Linux server.

| Release | Goal | Status |
|---|---|---|
| 0.1.0 | **Run an image:** sign in, deploy a Docker image, watch its logs | Next |
| 0.2.0 | **Serve it:** domains, HTTPS, deploys without downtime | Planned |
| 0.3.0 | **Build from source:** GitHub, push to deploy, rollback | Planned |
| 0.4.0 | **See everything:** metrics, log search, rewind, alerts | Planned |
| 0.5.0 | **Keep data safe:** databases, volumes, backups, restore | Planned |
| 0.9.0 | **Release candidate:** installer, upgrades, documentation, security review | Planned |
| 1.0.0 | **Stable:** no new features, only what 0.9.0 proved it needed | Planned |

There are no dates. The [plan](docs/PLAN.md#road-to-100) says exactly what "done" means for each release.

## Development

You need macOS or Linux, Git, and [rustup](https://rustup.rs), which installs the pinned Rust version on first use.

```sh
git clone https://github.com/guimilreu/Plainship.git
cd Plainship
cargo run -- serve
```

The server listens on `127.0.0.1:4600`. In another terminal:

```sh
curl http://127.0.0.1:4600/healthz
```

It answers `ok`. That is all it does for now.

### Commands

| Command | What it does |
|---|---|
| `plainship serve` | Starts the server on `127.0.0.1:4600` |
| `plainship serve --addr <host:port>` | Starts it on another address |
| `plainship version` | Prints the version |

During development, replace `plainship` with `cargo run --`.

### Checks

CI runs these on every pull request, and builds static Linux binaries for x86-64 and ARM64:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

### Repository

| Path | Contents |
|---|---|
| [`src/main.rs`](src/main.rs) | Command line and startup |
| [`src/server.rs`](src/server.rs) | HTTP server, graceful shutdown, and their tests |
| [`docs/PLAN.md`](docs/PLAN.md) | Scope, architecture, milestones, and risks |
| [`.github/workflows/ci.yml`](.github/workflows/ci.yml) | Checks and Linux builds |

## Contributing

The project is young, so opinions are as useful as code.

- **Ideas and questions:** open an [issue](https://github.com/guimilreu/Plainship/issues). Describing the problem you have with your current setup helps more than a feature name.
- **Code:** open an issue before anything larger than a small fix, so nobody works on something that is about to change.
- **Scope:** new ideas go to "After 1.0.0" unless something else leaves 1.0.0.
- **Dependencies:** each one needs a reason, and is added in the commit that first uses it.

Contributions are accepted under the project's license.

## FAQ

**Can I use it now?**
No. Watch the repository's releases to know when 0.1.0 is out.

**Will there be a paid version?**
No. There is no paid plan and no feature reserved for one.

**What will I need to run it?**
A Linux server with Docker, on x86-64 or ARM64. Exact requirements will be published with the first release, once they have been measured.

**Will my apps go down if Plainship stops?**
They should not. Apps and the proxy run in their own containers, separate from the panel. Upgrading Plainship without interrupting a running app is a requirement for 1.0.0.

**Why not Kubernetes?**
Plainship is for people with one server. Plain Docker is enough for that, and much easier to understand when something goes wrong.

## License

[Apache-2.0](LICENSE)
