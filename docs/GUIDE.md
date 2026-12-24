# Guide

How to install Plainship, run things on it, and get out of trouble.

- [Install](#install)
- [Open the panel](#open-the-panel)
- [Run an app](#run-an-app)
- [Find out what happened](#find-out-what-happened)
- [Domains](#domains)
- [GitHub](#github)
- [Databases](#databases)
- [Folders](#folders)
- [Backups](#backups)
- [Alerts](#alerts)
- [Upgrade, and go back](#upgrade-and-go-back)
- [Move to another server](#move-to-another-server)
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

## Find out what happened

- **Logs** follow the app live. Search looks through everything that is kept: 14 days or 500 MB, unless you change it in **Settings**.
- **History** has every crash and every deploy, with the reason.
- **Rewind.** Click or drag the chart, and the whole panel shows that moment: states, usage, logs, and deploys. **Back to now** returns.

## Domains

Create a DNS record of type A (or AAAA) that points the domain to your server, then add the domain to the app. The certificate arrives in about a minute, and is renewed for you.

If it does not arrive, check that the record points to this server and that ports 80 and 443 are open. With Cloudflare, use "DNS only" until the certificate is there.

## GitHub

Public repositories work right away. For private ones, and to deploy on every push, give the panel a domain and choose **Connect GitHub** in the settings. GitHub creates an app that belongs to you and can only read the repositories that you choose.

## Databases

Choose **+**, then **Database**. On the page of the database, **Connect an app** writes its address into the variables of the app, as `DATABASE_URL` or `REDIS_URL`.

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
- **Restore.** The backup is loaded next to the current data, and only then takes its place. The replaced data stays for 3 days, and one button switches back. A folder that you added after the backup stays as it is.
- **Without Plainship.** The files are a compressed `pg_dumpall`, a Redis snapshot, or a tar. For example: `gunzip -c file.postgres.sql.gz | psql -U postgres`.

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

`status` is `problem` or `resolved`, and `kind` is `crash`, `deploy`, `usage`, or `backup`. `app` and `url` can be `null`.

## Upgrade, and go back

```sh
sudo plainship upgrade
```

Your apps keep running, because they do not depend on the panel. If the new version does not start, the one before comes back on its own. If it starts and you do not like it:

```sh
sudo plainship revert
```

If the new version changed how the panel stores things, going back also brings back the apps and settings of the panel as they were before the upgrade. Databases, folders, and logs are not touched.

## Move to another server

Backups have what is in your databases and folders. Apps, their variables, domains, and limits are not in them, so you enter those again.

1. On the new server, install Plainship and enter the same storage in **Settings**.
2. Create the databases, and the apps with their variables and folders.
3. On the old server, stop the apps, so that nothing is written after the last backup. Then choose **Back up now** on the page of each database, and of each app with folders.
4. On the new server, open the **Backups** page of each one, choose **Look for them** under "Backups from somewhere else", and restore that backup.
5. Point your domains to the new server.

## When something is wrong

| What you see | What to do |
|---|---|
| An app crashed | Its page says why. Choose the crash in **History** to see the logs and the usage of that moment. |
| A deploy failed | The version from before is still running. **Deploys** has the log. |
| "Docker is not answering" | `systemctl status docker`, then `sudo systemctl restart docker` |
| The panel does not open | `systemctl status plainship` and `journalctl -u plainship -n 50` |
| You forgot your password | `sudo plainship reset-password` prints a new one |
| The disk is full | `docker system df` shows what uses it. `docker image prune -a` removes images that nothing uses. That includes earlier versions of your apps, which are then built again if you go back to them. |
| The setup link expired | `sudo systemctl restart plainship`, then `sudo cat /var/lib/plainship/setup-link` |

To change how the service starts, such as its ports, use `sudo systemctl edit plainship`:

```ini
[Service]
ExecStart=
ExecStart=/usr/local/bin/plainship serve --data /var/lib/plainship --http-port 8080 --https-port 8443
```

Certificates still need ports 80 and 443 of the public address to arrive at these two.

If none of this helps, open an [issue](https://github.com/guimilreu/Plainship/issues) with the version, which is at the end of the settings, and what the journal says. Remove names and addresses that you do not want to share.

## Uninstall

First, the panel. Your apps keep running without it:

```sh
sudo systemctl disable --now plainship
sudo rm -rf /etc/systemd/system/plainship.service /etc/systemd/system/plainship.service.d /usr/local/bin/plainship /usr/local/lib/plainship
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
