# Get Outpost

The [releases page](https://github.com/KevinWang15/outpost/releases/latest) has two apps and the machine service. Most people want the first one.

| Download | Size | What's inside | Choose it when |
| --- | --- | --- | --- |
| **Outpost**: `Outpost-VERSION-…` as a DMG or ZIP for macOS, an EXE for Windows, or a `.run` or `.deb` for Ubuntu Desktop | about 70–85 MB | Outpost Desktop, a local Outpost server, and the machine service | You're trying Outpost for the first time, or your machines are this computer and hosts it reaches over SSH. |
| **Outpost Desktop**: `Outpost-Desktop-VERSION-…` as a DMG or ZIP for macOS, or an EXE for Windows | about 12 MB | Only the native terminal | You already have an Outpost server, such as one you host for machines behind NAT. |
| `outpost-terminal-…` | 13–18 MB each | The machine service for each platform | Usually never. Machine setup installs it for you. A server without internet access can serve these files itself. |

`SHA256SUMS` lists a checksum for every download.

## Start with the all-in-one app

The all-in-one **Outpost** app is the recommended start. It runs an Outpost server on your computer at **http://127.0.0.1:6620**, with no accounts, and it keeps running after you close the window. Your data stays in `~/.outpost` on your computer.

From that server you can add:

- **This computer.** Outpost sets up the machine service under your account.
- **Machines your computer reaches over SSH.** The server uses your own OpenSSH setup: keys, aliases, jump hosts, and any VPN your computer is on.

The local server only accepts connections from your own computer. A phone, or a machine behind another router, can't reach it. For those, host a server as described next. Outpost Desktop can sign in to both servers at once. [Install steps for each platform](../desktop/all-in-one/README.md)

## Host a server for machines anywhere

Power users can run an Outpost server on a cloud machine with a public address. Every machine connects out to it, so machines behind different routers and NAT need no open ports or VPN. You reach all of them from Desktop, a browser, or your phone, and agents on one machine can message sessions and search history on the others.

This setup has three parts:

- **The server** runs the Outpost container on the cloud machine, behind HTTPS. It isn't on the releases page.
- **Your machines** run the machine service. **Run setup on the machine** installs it with a one-time command.
- **Your computers** need only the small **Outpost Desktop**, or a browser.

### Before you host one

**Check your company's rules first.** A hosted server carries your terminals, files, and agent conversations outside your network. If your machines belong to an employer, make sure that's allowed. One option is to run the server inside the company network, at an internal address. Another is to keep work machines on the all-in-one local server and personal machines on the hosted one. Desktop signs in to both and keeps them apart.

**Agent history is copied to the server.** Outpost indexes the conversations of every coding tool on every machine you add, including the ones you started outside Outpost. It stores their text and embeddings on the server, in each account's own index, so agents can search them. There's currently no setting to turn this off. Protect the server and its backups like the conversations themselves. Anyone can sign up at your address. If you share the server with friends or leave it open to the public, tell users that their agent history will be uploaded to the server, and make sure they agree to it. Whoever runs the server can read the data in its volume.

**The machine service runs on every machine.** `outpost-terminal` is a single program with its runtime built in, installed at `~/.outpost/bin/outpost-terminal` in the machine account. It keeps each session's terminal and coding tool running while nobody is connected. It also reports what each agent is doing, reads the coding tools' history files for the index, moves files, and keeps the connection to your server. Setup installs it as part of adding a machine, without `sudo`, so you rarely need to think about it. The server fetches the version that matches it from the releases page and checks its checksum, then hands it to the machine. On a server without internet access, put the `outpost-terminal-…` files and `SHA256SUMS` from the same release in a folder, mount it into the container, and set `OUTPOST_TERMINAL_ASSET_DIR` to its path. To stop it and remove a machine, see [Checking status and removing a machine](guide/02-machines.md#checking-status-and-removing-a-machine).

### 1. Run the container

The image is published as `ghcr.io/kevinwang15/outpost:latest` (and `:v1` / `:v1.0.0`) for `linux/amd64` and `linux/arm64`. It runs in hosted mode, where every user signs in with an email address and a password. Hosted mode requires HTTPS and a way to send verification and password reset emails: an SMTP server, a webhook to your own service, or EngageLab. For a trial only you use, Outpost can write the links to its log instead. [Account email](HOSTING.md#account-email)

Put the settings in a file, for example `outpost.env`:

```dotenv
PUBLIC_APP_URL=https://outpost.example.com
OUTPOST_TRUST_PROXY=172.17.0.1
OUTPOST_EMAIL=smtp
OUTPOST_EMAIL_FROM=Outpost <no-reply@example.com>
OUTPOST_SMTP_HOST=smtp.example.com
OUTPOST_SMTP_USERNAME=outpost
OUTPOST_SMTP_PASSWORD=your-smtp-password
```

`OUTPOST_TRUST_PROXY` is the address your HTTPS proxy connects from, as the container sees it. With the proxy on the same host and Docker's default network, that's usually `172.17.0.1`.

Start the container, published only on the host's loopback address:

```sh
docker run -d --name outpost --restart unless-stopped \
  --env-file outpost.env \
  -p 127.0.0.1:3000:3000 \
  -v outpost-state:/state \
  ghcr.io/kevinwang15/outpost:latest
```

The `outpost-state` volume holds accounts, machine registrations, SSH keys, history indexes, and the server secret. Back it up, and run only one container with it. To upgrade, pull the image, remove the container, and run the same command again.

### 2. Add HTTPS

Point a domain at the machine and put an HTTPS proxy in front of port 3000. With [Caddy](https://caddyserver.com/), which gets a certificate for you, the whole configuration is:

```caddyfile
outpost.example.com {
	reverse_proxy 127.0.0.1:3000
}
```

Any other proxy needs to keep the original `Host` header and forward WebSocket upgrades. [Settings for nginx](HOSTING.md#hosted-mode)

### 3. Connect machines and computers

1. Open your address, sign up, and verify your email.
2. In the web app, choose **Add a machine → Run setup on the machine**, and run the command it shows on the machine. The machine connects out over HTTPS and sets itself up to reconnect after a restart.
3. On your laptop or desktop, install **Outpost Desktop**. Open the Outpost logo menu, enter your address under **Add a server**, and choose **Sign in with browser**. On a phone, open the address in the browser.

[Run a server from source](HOSTING.md) · [Security](../SECURITY.md)
