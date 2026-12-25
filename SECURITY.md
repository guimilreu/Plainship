# Security policy

## Report a problem

Please do not open a public issue for a vulnerability. Use [**Report a vulnerability**](https://github.com/guimilreu/Plainship/security/advisories/new) instead, which only the maintainer can read. Say which version it is, what someone could do with it, and how to reproduce it.

You can expect a first answer within a week. Once there is a fix, it is released together with an advisory that credits you, unless you prefer otherwise.

## Supported versions

Only the latest release gets fixes. `sudo plainship upgrade` installs it, and `sudo plainship revert` goes back.

## What to expect

Whoever controls the panel controls Docker, and with it the server. These are the limits that Plainship keeps, and a way around any of them is a vulnerability:

- Nobody gets into the panel without the password. Before there is one, only root and Plainship itself can read the link that sets it.
- With two-factor sign-in on, the password alone is not enough.
- The assistant and MCP clients do nothing that deletes, replaces, runs, or exposes something until a signed-in person confirms exactly that request.
- The backup of the panel cannot be read without the recovery code.
- An app cannot reach the panel, the proxy's controls, or the secrets of another app.
- Building a repository cannot read or change the server, the secrets of another app, or anything that runs. Builds have no privileges, and their root is nobody on the server.
- Backups and alerts are encrypted on their way, except on your own network. Email is encrypted when its server can.
- Passwords are hashed, and other secrets are encrypted on disk. They are not written to logs. The panel does not send the keys of the storage, the email, GitHub, a webhook or the assistant back to the browser. It does show the variables of an app and the password of a database, to whoever is signed in.

These are not vulnerabilities:

- The administrator, or someone with root or in the `docker` group, can do anything on the server.
- What the assistant reads goes to the provider that you chose. Plainship removes the secrets that it knows, but an app can print one that it does not.
- Apps on the same server can open connections to each other, and share its kernel. Builds share one builder, which keeps the caches of each app apart, but a Dockerfile that chooses its own `# syntax` can get around that. Do not run code from people you do not trust next to things that matter.
