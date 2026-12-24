# Plainship

[![CI](https://github.com/guimilreu/Plainship/actions/workflows/ci.yml/badge.svg)](https://github.com/guimilreu/Plainship/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

Plainship is a self-hosted panel for running apps on your own server. Choose a GitHub repository or a Docker image, and Plainship builds it, runs it, gives it HTTPS, updates it on every push without downtime, and shows you what happened when it goes down. It runs your databases too, and proves that their backups work by restoring them.

It is free, all of it: no paid plan, no locked features, no project limit.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/apps-dark.png">
  <img src="docs/images/apps-light.png" alt="The Plainship overview: the memory of the last 24 hours drawn in dots, with a rocket at the end, above a card for each app">
</picture>

> [!WARNING]
> **Plainship is young.** There is no installer and no upgrade command yet, and nobody has reviewed its security. Use it for experiments until [0.9.0](#roadmap).

**Contents:** [Try it](#try-it) · [Why](#why) · [Features](#features) · [Comparison](#how-it-compares-with-easypanel) · [How it works](#how-it-works) · [Security](#security) · [Roadmap](#roadmap) · [Development](#development) · [Contributing](#contributing) · [FAQ](#faq)

## Try it

You need Linux with [Docker](https://docs.docker.com/engine/install/), on x86-64 or ARM64. Download the binary for your machine from the [latest release](https://github.com/guimilreu/Plainship/releases), and run it as a user that can access Docker:

```sh
tar -xzf plainship-*.tar.gz
./plainship serve --data ./plainship-data
```

It prints a link to create your account. The panel listens only on the server itself, so to open it from your computer, forward the port first:

```sh
ssh -L 4600:127.0.0.1:4600 you@your-server
```

Then point a domain to the server and add it to your app. Give the panel a domain too, in its settings, and you can connect GitHub there for private repositories and push to deploy. There is no installer yet; it comes with 0.9.0.

## Why

Running your own server is cheap. Running it comfortably often means paying for the panel, giving it a good part of the server's memory, or installing a second set of tools to find out why something broke at 3 a.m.

Plainship is built around four commitments:

1. **Free.** Everything is Apache-2.0. There is no paid edition to move features into.
2. **Light.** One binary with the web interface inside it, and no separate database, queue, or runtime to operate. The target is under 50 MB of memory at idle, with metrics collection on.
3. **Observable.** You can answer "what is wrong, and since when?" without installing anything else.
4. **Private.** Plainship sends no usage data anywhere. Your metrics and logs stay on your server.

## Features

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/launch-dark.png">
  <img src="docs/images/launch-light.png" alt="Launching an app from GitHub: a rocket fires its engines while Plainship builds it and shows the last line of the build">
</picture>

### Go back to the moment it broke

Drag the chart, and the whole panel goes back with it: states, usage, logs, and deploys, as they were at that minute.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/rewind-dark.png">
  <img src="docs/images/rewind-light.png" alt="An app at the moment it crashed the day before: its memory climbs until it reaches the limit, and the last lines of the log say why">
</picture>

### Backups that were tried

A backup that was never restored is a hope. Plainship loads yours into an empty copy, counts what is there, and tells you if it did not work. A restore keeps the data that it replaced for three days, in case it was the wrong one.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/backups-dark.png">
  <img src="docs/images/backups-light.png" alt="The backups of a database: one for each night, with its tables, its size, and the result of restoring it in a test">
</picture>

### Available now

- Build a GitHub repository, with its Dockerfile or without one, and deploy on every push
- Go back to an earlier version in seconds, without building it again
- Run any public Docker image, with limits for memory and CPU
- Put it on your own domains, with HTTPS certificates that are issued and renewed for you
- Update it without losing a request: visitors move to the new version once it answers, and never if it does not
- Set environment variables, encrypted on disk
- Run PostgreSQL and Redis, and connect an app to them in one click
- Keep the folders of an app between versions
- Back up databases and folders to any S3-compatible storage, on a schedule, and restore them here or on another server
- See what crashed and why, such as running out of memory, while Plainship starts it again
- Chart CPU, memory, disk, and network for the server and each app, for up to 90 days
- Follow logs live, and search the ones from last week, even after their container is gone
- Hear about crashes, failed deploys, bad backups, and usage near a limit by email, Slack, Discord, or webhook
- Dark mode, phones, keyboards, and screen readers

An installer and upgrades that can be reverted come before 1.0.0. An API, a CLI, an MCP server, Docker Compose, teams, and multiple servers come [after 1.0.0](docs/PLAN.md#after-100).

## How it compares with Easypanel

[Easypanel](https://easypanel.io) is the product that inspired this one. It is mature and does much more today. This is where the two differ by design:

| | Easypanel | Plainship |
|---|---|---|
| Price | Free plan, and paid plans per server | Free |
| Projects | 3 on the free plan | No limit |
| Metrics | Basic on the free plan, advanced on paid plans | All included, with history and Rewind |
| Notifications | Paid plans | Included |
| Database backups | Paid plans | Included, and tested by restoring them |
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
| State, metrics, and logs | SQLite | No database server to run, upgrade, or back up separately |
| Containers | Docker Engine API | Works with the Docker you already have, without Swarm |
| Proxy and HTTPS | Caddy, in its own container | Your apps stay online while Plainship restarts or upgrades |
| Builds without a Dockerfile | Railpack | Detects the language and builds the image |

GitHub access goes through a GitHub App that your server creates and only you own. The reasoning and the risks are in the [plan](docs/PLAN.md#architecture).

## Security

A deployment panel controls Docker, and access to Docker is equivalent to root on the server. These rules apply to every change:

- User input never becomes part of a shell command.
- Names, paths, and domains are validated where they enter the system.
- Secrets are encrypted at rest and never written to logs.
- The panel listens only on the local machine unless you choose to expose it.
- Every endpoint requires authentication unless it is explicitly listed as public.

Until there is a private channel, please report problems as [issues](https://github.com/guimilreu/Plainship/issues) without the details of how to exploit them. A security policy and a security review are part of the road to 1.0.0.

## Roadmap

Each milestone is a release that is useful on its own. It ships when it is demonstrated on a clean Linux server.

| Release | Goal | Status |
|---|---|---|
| 0.1.0 | **Run an image:** sign in, deploy a Docker image, watch its logs | **Released** |
| 0.2.0 | **Serve it:** domains, HTTPS, deploys without downtime | **Released** |
| 0.3.0 | **Build from source:** GitHub, push to deploy, rollback | **Released** |
| 0.4.0 | **See everything:** metrics, log search, rewind, alerts | **Released** |
| 0.5.0 | **Keep data safe:** databases, volumes, backups, restore | **Released** |
| 0.9.0 | **Release candidate:** installer, upgrades, documentation, security review | Next |
| 1.0.0 | **Stable:** no new features, only what 0.9.0 proved it needed | Planned |

There are no dates. The [plan](docs/PLAN.md#road-to-100) says exactly what "done" means for each release.

## Development

You need macOS or Linux, Docker, Node.js 22 or newer, and [rustup](https://rustup.rs), which installs the pinned Rust version on first use.

```sh
git clone https://github.com/guimilreu/Plainship.git
cd Plainship
npm --prefix web ci
npm --prefix web run build
cargo run -- serve
```

The panel opens on `127.0.0.1:4600` with the interface inside it. To work on the interface, run `npm --prefix web run dev` next to it and open the address it prints.

| Command | What it does |
|---|---|
| `plainship serve` | Starts the panel on `127.0.0.1:4600`, with its data in `./data` |
| `plainship serve --addr <host:port> --data <directory>` | Starts it somewhere else |
| `plainship version` | Prints the version |

CI runs these on every push, and builds static Linux binaries for x86-64 and ARM64. The last two need Docker, and the last one also needs Chrome:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo test --locked --test e2e -- --ignored
npm --prefix web test
```

| Path | Contents |
|---|---|
| [`src`](src) | The server: accounts, apps, Docker, and the HTTP API |
| [`web`](web) | The interface, and its browser tests |
| [`tests`](tests) | Tests of the server against a real Docker |
| [`docs/PLAN.md`](docs/PLAN.md) | Scope, architecture, milestones, and risks |

## Contributing

The project is young, so opinions are as useful as code.

- **Ideas and questions:** open an [issue](https://github.com/guimilreu/Plainship/issues). Describing the problem you have with your current setup helps more than a feature name.
- **Code:** open an issue before anything larger than a small fix, so nobody works on something that is about to change.
- **Scope:** new ideas go to "After 1.0.0" unless something else leaves 1.0.0.
- **Dependencies:** each one needs a reason, and is added in the commit that first uses it.

Contributions are accepted under the project's license.

## FAQ

**Can I use it now?**
For experiments, yes. For production, wait for 0.9.0: upgrades and a security review are not there yet. Watch the repository's releases to follow along.

**Will there be a paid version?**
No. There is no paid plan and no feature reserved for one.

**What will I need to run it?**
A Linux server with Docker, on x86-64 or ARM64. Exact requirements will be published with the first release, once they have been measured.

**Will my apps go down if Plainship stops?**
No. Apps and the proxy run in their own containers, separate from the panel. Upgrading Plainship without interrupting a running app is a requirement for 1.0.0.

**Why not Kubernetes?**
Plainship is for people with one server. Plain Docker is enough for that, and much easier to understand when something goes wrong.

## License

[Apache-2.0](LICENSE)
