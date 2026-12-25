# Plainship

[![CI](https://github.com/guimilreu/Plainship/actions/workflows/ci.yml/badge.svg)](https://github.com/guimilreu/Plainship/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

Plainship is a self-hosted panel for running apps on your own server. Choose a GitHub repository or a Docker image, and Plainship builds it, runs it, gives it HTTPS, updates it on every push without downtime, and shows you what happened when it goes down. It runs your databases too, and proves that their backups work by restoring them. If you would rather not learn any of it, ask the assistant.

It is free, all of it: no paid plan, no locked features, no project limit.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/apps-dark.png">
  <img src="docs/images/apps-light.png" alt="The Plainship overview: the memory of the last 24 hours drawn in dots, with a rocket at the end, above a card for each app">
</picture>

> [!WARNING]
> **Plainship is new.** Every change is installed, upgraded, broken, and restored on a real Linux machine before a release, but few servers run it yet. Set up backups before you trust it with something that you would miss, and [tell us](https://github.com/guimilreu/Plainship/issues) what goes wrong.

**Contents:** [Try it](#try-it) · [Why](#why) · [Features](#features) · [Comparison](#how-it-compares-with-easypanel) · [How it works](#how-it-works) · [Security](#security) · [Roadmap](#roadmap) · [Development](#development) · [Contributing](#contributing) · [FAQ](#faq)

## Try it

You need a Linux server with systemd, on x86-64 or ARM64. This installs Plainship as a service, and Docker if it is missing:

```sh
curl -fsSL https://github.com/guimilreu/Plainship/releases/latest/download/install.sh | sudo sh
```

It ends with a link to create your account. The panel listens only on the server itself until you give it a domain, so the installer also prints the command that brings it to your computer.

`sudo plainship upgrade` installs the latest version while your apps keep running. If it does not start, the one before comes back on its own, and `sudo plainship revert` goes back whenever you want.

The [guide](docs/GUIDE.md) covers domains, GitHub, databases, backups, moving to another server, and what to do when something is wrong.

## Why

Running your own server is cheap. Running it comfortably often means paying for the panel, giving it a good part of the server's memory, or installing a second set of tools to find out why something broke at 3 a.m.

Plainship is built around four commitments:

1. **Free.** Everything is Apache-2.0. There is no paid edition to move features into.
2. **Light.** One binary with the web interface inside it, and no separate database, queue, or runtime to operate. With 20 apps and metrics collection on, it uses 17 MB of memory.
3. **Observable.** You can answer "what is wrong, and since when?" without installing anything else.
4. **Private.** Plainship sends no usage data anywhere. Your metrics and logs stay on your server.

## Features

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/launch-dark.png">
  <img src="docs/images/launch-light.png" alt="Launching an app from GitHub: a rocket fires its engines while Plainship builds it and shows the last line of the build">
</picture>

### Ask for it

Say what you want, and the assistant does it, with an AI key of your own. The panel, and not the model, stops everything risky until you agree. Or choose from 21 apps that install in one click.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/assistant-dark.png">
  <img src="docs/images/assistant-light.png" alt="The assistant next to the ready-made apps: asked for a blog, it suggests WordPress and waits for a confirmation that shows the domain">
</picture>

### Go back to the moment it broke

Drag the chart, and the whole panel goes back with it: states, usage, logs, and deploys, as they were at that minute.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/rewind-dark.png">
  <img src="docs/images/rewind-light.png" alt="An app at the moment it crashed the day before: its memory climbs until it reaches the limit, and the last lines of the log say why">
</picture>

### Backups that were tried

A backup that was never restored is a hope. Plainship loads the ones of your databases into an empty copy, counts what is there, and tells you if it did not work. A restore keeps the data that it replaced for three days, in case it was the wrong one.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/backups-dark.png">
  <img src="docs/images/backups-light.png" alt="The backups of a database: one for each night, with its tables, its size, and the result of restoring it in a test">
</picture>

### Available now

- Ask for what you want: an assistant that works with your own AI key does it, and waits for your yes before anything risky
- Install WordPress, n8n, Nextcloud, and others in one click, with the database that they need
- Build a GitHub repository, with its Dockerfile or without one, and deploy on every push
- Go back to any of the last 5 versions in seconds, without building it again
- Run any public Docker image, with limits for memory and CPU
- Put it on your own domains, with HTTPS certificates that are issued and renewed for you, and redirect one to another
- Update it without losing a request: visitors move to the new version once it answers, and never if it does not. Apps that keep folders stop for a moment instead
- Set environment variables, encrypted on disk
- Run PostgreSQL, MySQL, MariaDB, MongoDB, and Redis, and connect an app to them in one click
- Keep the folders of an app between versions
- Back up databases and folders to any S3-compatible storage, on a schedule, and restore them here or on another server
- Bring back a lost server, with all of its apps, from its backup and a recovery code
- Open a terminal in an app, look at its files, and run commands on a schedule
- See what crashed and why, such as running out of memory, while Plainship starts it again
- Chart CPU, memory, disk, and network for the server and each app, for up to 30 days
- Follow logs live, and search the ones from last week, even after their container is gone
- Protect the panel with two-factor sign-in, and see who did what
- Connect Claude and other assistants through MCP
- Hear about crashes, failed deploys, failed tasks, bad backups, and usage near a limit by email, Slack, Discord, or webhook
- Install with one command, and upgrade from the panel with a way back
- Dark mode, phones, keyboards, and screen readers

An API, a CLI, Docker Compose, teams, and multiple servers [come later](docs/PLAN.md#after-100).

## How it compares with Easypanel

[Easypanel](https://easypanel.io) is the product that inspired this one. It is mature and does much more today. This is where the two differ by design:

| | Easypanel | Plainship |
|---|---|---|
| Price | Free plan, and paid plans per server | Free |
| Projects | 3 on the free plan | No limit |
| Metrics | Basic on the free plan, advanced on paid plans | All included, with history and Rewind |
| Notifications | Paid plans | Included |
| Database backups | Paid plans | Included, and tested by restoring them |
| Multiple users | Paid plans | Planned after 1.0.0, free |
| One-click templates | More than 890, free | 21, free |
| API, CLI, and MCP | Available, free | MCP. The others are planned |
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
| State, metrics, and logs | SQLite | No database server to run or upgrade |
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

To report a problem, follow the [security policy](SECURITY.md).

## Roadmap

Each milestone is a release that is useful on its own. It ships when it is demonstrated on a clean Linux server.

| Release | Goal | Status |
|---|---|---|
| 0.1.0 | **Run an image:** sign in, deploy a Docker image, watch its logs | **Released** |
| 0.2.0 | **Serve it:** domains, HTTPS, deploys without downtime | **Released** |
| 0.3.0 | **Build from source:** GitHub, push to deploy, rollback | **Released** |
| 0.4.0 | **See everything:** metrics, log search, rewind, alerts | **Released** |
| 0.5.0 | **Keep data safe:** databases, volumes, backups, restore | **Released** |
| 0.9.0 | **Release candidate:** installer, upgrades, documentation, security review | **Released** |
| 1.0.0 | **Stable:** no new features, only [proof](docs/PLAN.md#100) of what it promises | **Released** |
| 1.1.0 | **For anyone:** assistant, ready-made apps, more databases, recovery of a whole server | **Released** |

The [changelog](CHANGELOG.md) has what changed in each one. There are no dates. The [plan](docs/PLAN.md#road-to-100) says exactly what "done" means for each release.

## Development

You need macOS or Linux, Docker, Node.js 22.12 or newer, and [rustup](https://rustup.rs), which installs the pinned Rust version on first use.

```sh
git clone https://github.com/guimilreu/Plainship.git
cd Plainship
npm --prefix web ci
npm --prefix web run build
cargo run -- serve
```

The panel opens on `127.0.0.1:4600` with the interface inside it. To work on the interface, run `npm --prefix web run dev` next to it and open the address it prints.

Ubuntu 24.04 and newer only let builds run without privileges after this, which `plainship install` does on servers:

```sh
sudo install -m 644 src/plainship-builder.apparmor /etc/apparmor.d/plainship-builder
sudo apparmor_parser --replace /etc/apparmor.d/plainship-builder
```

| Command | What it does |
|---|---|
| `plainship serve` | Starts the panel on `127.0.0.1:4600`, with its data in `./data` |
| `plainship serve --addr <host:port> --data <directory>` | Starts it somewhere else |
| `plainship install`, `upgrade`, and `revert` | Manage the service. Only for servers, as root |
| `plainship reset-password` | Gives the administrator a new password |
| `plainship version` | Prints the version |

CI runs these on every push, and builds static Linux binaries for x86-64 and ARM64. The last two need Docker, and the last one also needs Chrome:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo test --locked --test e2e -- --ignored
npm --prefix web run build && cargo build && npm --prefix web test
```

| Path | Contents |
|---|---|
| [`src`](src) | The server: accounts, apps, Docker, and the HTTP API |
| [`web`](web) | The interface, and its browser tests |
| [`tests`](tests) | Tests of the server against a real Docker |
| [`install.sh`](install.sh) | What the install command runs |
| [`docs/GUIDE.md`](docs/GUIDE.md) | How to use Plainship |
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
Yes. It is new, so set up backups first.

**Will there be a paid version?**
No. There is no paid plan and no feature reserved for one.

**What will I need to run it?**
A Linux server with systemd, on x86-64 or ARM64. The panel itself needs little: with 20 apps and metrics on, it used 17 MB of memory. Builds need more, so 2 GB is a comfortable start.

**Will my apps go down if Plainship stops?**
No. Apps and the proxy run in their own containers, separate from the panel. Every release is upgraded while someone visits an app, and no visit may fail.

**Why not Kubernetes?**
Plainship is for people with one server. Plain Docker is enough for that, and much easier to understand when something goes wrong.

## License

[Apache-2.0](LICENSE)
