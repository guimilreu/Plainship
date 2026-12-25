# Guide

How to install Plainship, run things on it, and get out of trouble.

- [Install](#install)
- [Open the panel](#open-the-panel)
- [Run an app](#run-an-app)
- [Ready-made apps](#ready-made-apps)
- [Ask the assistant](#ask-the-assistant)
- [Look inside an app](#look-inside-an-app)
- [Scheduled tasks](#scheduled-tasks)
- [Find out what happened](#find-out-what-happened)
- [Domains](#domains)
- [GitHub](#github)
- [Databases](#databases)
- [Folders](#folders)
- [Backups](#backups)
- [Alerts](#alerts)
- [Protect the panel](#protect-the-panel)
- [Upgrade, and go back](#upgrade-and-go-back)
- [Bring back a server](#bring-back-a-server)
- [Free up the disk](#free-up-the-disk)
- [When something is wrong](#when-something-is-wrong)
- [Uninstall](#uninstall)

## Install

You need a Linux server with systemd, on x86-64 or ARM64, and root access. A new one with Debian or Ubuntu is ideal. Ports 80 and 443 have to be free, and open in the firewall, for domains to work.

```sh
curl -fsSL https://github.com/guimilreu/Plainship/releases/latest/download/install.sh | sudo sh
```

The script installs Docker if it is missing, checks the download against its checksum, and starts Plainship as a service. You can [read it](../install.sh) first.

| What | Where |
|---|---|
| Program | `/usr/local/bin/plainship` |
| Everything it knows | `/var/lib/plainship` |
| Service | `systemctl status plainship` |
| Its own log | `journalctl -u plainship` |

## Open the panel

At first the panel only listens on the server itself, so that nobody else can create the account. The installer prints a command that brings it to your computer, and a link:

```sh
ssh -L 4600:127.0.0.1:4600 you@your-server
```

Use the name that you sign in to the server with, which is often `root`, `ubuntu`, or `debian`. Open the link while that is running and create your account. Then give the panel its own domain in **Settings**, and you no longer need the tunnel.

## Run an app

Choose **+**, then a GitHub repository or a Docker image. A repository with a `Dockerfile` is built with it. Without one, [Railpack](https://railpack.com) finds out how to build it.

Your app should listen on `0.0.0.0`, on the port in the `PORT` variable. If the image declares another port, Plainship finds it, and you can always set one in the settings of the app.

- **Limits.** An app that needs more memory than its limit is stopped by Linux and started again by Plainship. The history says so.
- **Health check.** With a path like `/health`, a new version only gets visitors once that path answers with success.
- **Between apps.** Apps reach each other by name inside the server, as in `http://api:3000`, only if they have a folder or are a database. Others can have two versions at once, so use their domain.
- **Variables.** Under **Environment** in the app, one by one or by pasting a whole `.env` file. They are encrypted on disk, and saving them restarts the app.
- **Visitors.** An app has no address until you give it a [domain](#domains).
- **Go back.** **Deploys** has the versions from before. The last 5 come back in seconds, and older ones are built again.

## Ready-made apps

Choose **+**, then **Or choose a ready-made app**. WordPress, n8n, Nextcloud, and others install with the database that they need, generated passwords, and the folders that must stay.

- **What to do now**, on the page of the app, says how to get in for the first time. Generated passwords are there and under **Environment**.
- Some apps let the first visitor create the administrator, so open them right away.
- The database is an app of its own, called `<name>-db`, with its own backups.
- If you change the domain later, update the variables that have the old address too.

## Ask the assistant

The assistant does in the panel what you ask for in your own words, such as "put WordPress on blog.example.com" or "why did shop stop last night?". It works with a key of yours from Anthropic, OpenAI, Google, xAI, Groq, OpenRouter, Meta, Mistral, DeepSeek, or anything compatible with OpenAI. Enter the key and choose a model in **Settings**, then choose **Ask**, or press Cmd+I or Ctrl+I.

- **It asks first** before it creates or deletes an app, restores data, runs a command, opens a file, or changes a domain or a variable. The panel enforces that, not the model, and shows you exactly what will run.
- **What it reads goes to the provider**, such as logs, and the commands and output of tasks. Plainship takes out the values of variables, the passwords, and the keys that it knows. It cannot know every secret that an app prints.
- **Spending.** Set a limit for the month, and it stops there. The cost is an estimate from the prices that providers publish, so set a limit with the provider as well.

Other assistants can use the same tools, with the same questions, through MCP. Create a token under **Access for other assistants** in **Settings**. For Claude Code:

```sh
claude mcp add --transport http plainship https://panel.example.com/mcp --header "Authorization: Bearer <token>"
```

What needs a confirmation waits in the panel for 15 minutes.

## Look inside an app

- **Terminal** opens a shell in the running container. What you change outside of the folders of the app is gone after the next deploy. An image without a shell has no terminal, commands, or tasks.
- **Files** shows the folders that the app keeps, to look at and download. Nothing can be changed there.

## Scheduled tasks

Under **Tasks** in an app, add a command and when it runs: every few minutes, every day at 3:00, or a cron expression. Each task keeps its last runs with their output, and a failure reaches your [alerts](#alerts).

Times are stored in UTC, so they move by an hour when your clock changes for the summer. A task never runs twice at once, does not run while the app is stopped, and takes with it whatever it left in the background.

## Find out what happened

- **Logs** follow the app live. Search looks through everything that is kept: 14 days or 500 MB, unless you change it in **Settings**.
- **History** has every crash and every deploy, with the reason.
- **Find out what happened** appears next to a crash or a failed deploy, once the [assistant](#ask-the-assistant) has a key. It looks for the cause and suggests what to do.
- **Rewind.** Click or drag the chart, and the whole panel shows that moment: states, usage, logs, and deploys. **Back to now** returns.

## Domains

Create a DNS record of type A (or AAAA) that points the domain to your server, then add the domain to the app. The certificate arrives in about a minute, and is renewed for you.

For `www`, create a record for it too, and add it as a redirect: the panel offers it after you add the main domain. Any domain of an app can lead to another one of the same app.

If it does not arrive, check that the record points to this server and that ports 80 and 443 are open. With Cloudflare, use "DNS only" until the certificate is there.

## GitHub

Public repositories work right away. For private ones, and to deploy on every push, give the panel a domain and choose **Connect GitHub** in the settings. GitHub creates an app that belongs to you and can only read the repositories that you choose.

## Databases

Choose **+**, then **Database**. On the page of the database, **Connect an app** writes its address into the variables of the app, as `DATABASE_URL`, `REDIS_URL`, or `MONGODB_URI`.

| Database | Versions | Least memory |
|---|---|---|
| PostgreSQL | 18, 17, 16, 15, 14 | 256 MB |
| MySQL | 9.7, 8.4 | 512 MB |
| MariaDB | 12.3, 11.8, 11.4, 10.11 | 256 MB |
| MongoDB | 9.0, 8.0, 7.0 | 512 MB |
| Redis | 8, 7 | 64 MB |

MongoDB needs a processor with AVX on x86-64, or ARMv8.2. The panel says so if yours does not have it.

A database is not open to the internet. To use it from your computer, run a client on the server:

```sh
docker exec -it $(docker ps -q --filter 'name=^plainship-orders-[0-9]+$') psql -U postgres app
```

To move to a newer version of PostgreSQL:

1. Stop the apps that use the old database, so that nothing is written after the backup, and choose **Back up now** on its page.
2. Create a database with the newer version. On its **Backups** page, choose **Look for them** under "Backups from somewhere else", and restore that backup.
3. Connect the apps to the new database, and start them. Delete the old one when you are sure.

## Folders

A new version of an app starts from its image, so whatever the app wrote is gone. In the settings of the app, add the folders that must stay, such as `/app/uploads`. What the running version already has there is copied.

An app with folders stops for a moment on every deploy, because two versions must not write to the same files. If the new version does not start, the old one comes back.

## Backups

Backups go to a storage outside of your server. Create a bucket at any S3-compatible provider with a key that can only use that bucket, and enter both in **Settings**. Plainship writes, reads, and deletes a file to check them. A bucket with Object Lock does not work. The address must use HTTPS, unless the storage is on your own network.

From then on, databases and folders are backed up every day, and the last 14 are kept. Change that on the **Backups** page of each one.

- **Tested.** The backup of a database is loaded into an empty copy, at least once a day, and what is in there is counted. The backup of a folder is read to its end, and its files are counted.
- **Pause.** An app with folders is paused while they are copied, so that no file changes halfway. With a lot of files, that can take minutes. Choose a quiet hour, or turn the pause off, on its **Backups** page.
- **Restore.** The backup is loaded next to the current data, and only then takes its place. A backup that does not fit on the disk is refused before anything changes. The replaced data stays for 3 days, and one button switches back. A folder that you added after the backup stays as it is.
- **Without Plainship.** The files are a compressed `pg_dumpall`, `mysqldump`, or `mongodump` archive, a Redis snapshot, or a tar. For example: `gunzip -c file.postgres.sql.gz | psql -U postgres`.

## Alerts

In **Settings**, enter an email server or a webhook, which must use HTTPS unless it is on your own network. Slack and Discord addresses work as they are, and any other address receives JSON:

```json
{
  "status": "problem",
  "kind": "crash",
  "app": "shop",
  "title": "shop crashed",
  "text": "It ran out of memory.",
  "at": 1798101442,
  "url": "https://panel.example.com/apps/shop"
}
```

`status` is `problem` or `resolved`, and `kind` is `crash`, `deploy`, `usage`, `backup`, or `task`. `app` and `url` can be `null`.

## Protect the panel

- **Two-factor sign-in**, in **Settings**, asks for a code from an authenticator app after the password. Keep the recovery codes somewhere else than your phone: each one works once.
- **Activity** says what was done in the last 90 days, by whom, and from where: you, the assistant, an MCP client, or Plainship itself. It never has the values that were sent.
- If you lose the phone and the codes, `sudo plainship reset-password` on the server gives you a new password and turns two-factor sign-in off.

A new password signs out everyone else, and removes the MCP tokens.

## Upgrade, and go back

**Settings** says when there is a new version and what changed, and installs it with one button. Plainship asks GitHub once a day, sends nothing about your server, and you can turn that off. On the server, the same is:

```sh
sudo plainship upgrade
```

Your apps keep running, because they do not depend on the panel. If the new version does not start, the one before comes back on its own. If it starts and you do not like it, go back in **Settings**, or with:

```sh
sudo plainship revert
```

If the new version changed how the panel stores things, going back also brings back the apps and settings of the panel as they were before the upgrade. Databases, folders, and logs are not touched.

## Bring back a server

Turn on **Backup of the panel** in **Settings**. Every day, what the panel knows goes to the same storage as your [backups](#backups): apps, variables, domains, schedules, and settings. It is encrypted with a recovery code that you see only once. **Keep the code outside of the server.** Without it, nobody can open the backup, not even you. Conversations with the assistant are not in it.

When the server is lost, or to move to another one:

1. If the old server still works, stop its apps, choose **Back up now** on the page of each database and app with folders, and then **Back up the panel now**. Turn it off after that, so that two servers do not do the same work.
2. Install Plainship on the new server and open its setup link.
3. Choose **Bring back a server**, and enter the storage and the recovery code. Check what it found, and choose **Bring it back**.
4. Sign in with your old account. The apps come back one by one, each with the data of its last good backup, and the panel says what did not work.
5. Point your domains to the new server.

MCP tokens do not come back, so create new ones.

## Free up the disk

**Disk**, in **Settings**, says what uses it. **Free up** removes earlier versions of your apps that are not needed to go back once, and what builds left behind. It never touches your data, or anything that Plainship did not make.

## When something is wrong

| What you see | What to do |
|---|---|
| An app crashed | Its page says why. Choose the crash in **History** to see the logs and the usage of that moment. |
| A deploy failed | The version from before is still running. **Deploys** has the log. |
| "Docker is not answering" | `systemctl status docker`, then `sudo systemctl restart docker` |
| The panel does not open | `systemctl status plainship` and `journalctl -u plainship -n 50` |
| You forgot your password, or lost your codes | `sudo plainship reset-password` prints a new password, and turns two-factor sign-in off |
| The disk is full | **Disk** in **Settings** shows what uses it, and cleans what nobody needs. |
| The setup link expired | `sudo systemctl restart plainship`, then `sudo cat /var/lib/plainship/setup-link` |

To change how the service starts, such as its ports, use `sudo systemctl edit plainship`:

```ini
[Service]
ExecStart=
ExecStart=/usr/local/bin/plainship serve --data /var/lib/plainship --http-port 8080 --https-port 8443
```

Certificates still need ports 80 and 443 of the public address to arrive at these two.

If none of this helps, open an [issue](https://github.com/guimilreu/Plainship/issues) with the version, which is in the settings, and what the journal says. Remove names and addresses that you do not want to share.

## Uninstall

First, the panel. Your apps keep running without it:

```sh
sudo systemctl disable --now plainship
sudo systemctl disable --now plainship-upgrade.path
sudo rm -rf /etc/systemd/system/plainship.service /etc/systemd/system/plainship.service.d /etc/systemd/system/plainship-upgrade.path /etc/systemd/system/plainship-upgrade.service /usr/local/bin/plainship /usr/local/lib/plainship
sudo systemctl daemon-reload
```

Then, only if you want to delete your apps **and their data** too:

```sh
docker rm -f $(docker ps -aq --filter label=plainship.instance)
docker volume rm $(docker volume ls -q --filter name=plainship-)
docker network rm plainship
sudo rm -r /var/lib/plainship
sudo userdel plainship
```
