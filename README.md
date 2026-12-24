# Plainship

A lightweight, self-hosted panel for deploying apps and databases to your own server.

> **Pre-alpha.** Plainship cannot deploy anything yet. Today the repository contains the server skeleton and the plan. Do not run it on a public server.

## Goals

- **Free, all of it.** Everything is Apache-2.0. No paid tier, no locked features, no project limit.
- **Light.** One small binary, with no separate database server, queue, or runtime to operate.
- **Observable.** Metrics with history, searchable logs, and alerts are built in, and that data stays on your server.
- **Secure by design.** User input never becomes part of a shell command.

The scope, architecture, and milestones are in [docs/PLAN.md](docs/PLAN.md).

## Development

Requires [rustup](https://rustup.rs), which installs the pinned Rust version.

```sh
cargo run -- serve
curl http://127.0.0.1:4600/healthz
```

Run the checks:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

[Apache-2.0](LICENSE)
