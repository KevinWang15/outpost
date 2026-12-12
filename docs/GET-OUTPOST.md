# Get Outpost

Run the Outpost installer for your platform as your regular user. On Windows, open **Outpost** from Start. You can also connect to a hosted server from a browser.

## Start with the all-in-one app

The all-in-one **Outpost** app is the recommended start. It runs an Outpost server on your computer at **http://127.0.0.1:6620**, with no accounts, and it keeps running after you close the window. Your data stays in `~/.outpost` on your computer.

From that server you can add:

- **This computer.** Outpost sets up the machine service under your account.
- **Machines your computer reaches over SSH.** The server uses your own OpenSSH setup: keys, aliases, jump hosts, and any VPN your computer is on.

The local server only accepts connections from your own computer. To share a server with your team, host one as described next. Outpost Desktop can sign in to both servers at once. [Install steps for each platform](../desktop/all-in-one/README.md)

## Host a server for your team

A team can run one Outpost server at an address everyone on the team can reach. Each person signs in with their own account and adds their own machines, then reaches them from Desktop or a browser. Agents on one of your machines can message your sessions and search your history on the others.

This setup has three parts:

- **The server** runs the Outpost container on a Linux host, behind HTTPS.
- **Your machines** run the machine service. **Run setup on the machine** installs it with a one-time command.
- **Your computers** need only the small **Outpost Desktop**, or a browser.

### Before you host one

**Run it where your data may go.** A hosted server carries your terminals, files, and agent conversations. Run it on a host your organization approves, such as one inside its network at an internal address.

**Agent history is copied to the server.** Outpost indexes the conversations of every coding tool on every machine you add, including the ones you started outside Outpost. It stores their text and embeddings on the server, in each account's own index, so agents can search them. There's currently no setting to turn this off. Protect the server and its backups like the conversations themselves. Anyone can sign up at your address. Tell everyone who signs in that their agent history will be uploaded to the server, and make sure they agree to it. Whoever runs the server can read the data in its volume.

**The machine service runs on every machine.** `outpost-terminal` is a single program with its runtime built in, installed at `~/.outpost/bin/outpost-terminal` in the machine account. It keeps each session's terminal and coding tool running while nobody is connected. It also reports what each agent is doing, reads the coding tools' history files for the index, moves files, and keeps the connection to your server. Setup installs it as part of adding a machine, without `sudo`, so you rarely need to think about it. The bundled app includes all six machine binaries. For a hosted server, mount the matching binaries and their `SHA256SUMS` manifest in `OUTPOST_TERMINAL_ASSET_DIR`. The server verifies the checksum before installing the machine service. To stop it and remove a machine, see [Checking status and removing a machine](guide/02-machines.md#checking-status-and-removing-a-machine).

### 1. Run the container

Build the image from the project root with `docker build -t outpost:local .`. It runs in hosted mode, where every user signs in with an email address and a password. Hosted mode requires HTTPS and a way to send verification and password reset emails: an SMTP server, a webhook to your own service, or EngageLab. For a trial only you use, Outpost can write the links to its log instead. [Account email](HOSTING.md#account-email)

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

Copy the matching machine binaries and manifest to `./machine-assets`. Start the container on the host's loopback address.

```sh
docker run -d --name outpost --restart unless-stopped \
  --env-file outpost.env \
  -p 127.0.0.1:3000:3000 \
  -v outpost-state:/state \
  -v "$PWD/machine-assets:/app/machine-assets:ro" \
  -e OUTPOST_TERMINAL_ASSET_DIR=/app/machine-assets \
  outpost:local
```

The `outpost-state` volume holds accounts, machine registrations, SSH keys, history indexes, and the server secret. Back it up and run only one container with it. To upgrade, rebuild the image, replace the machine binaries and their `SHA256SUMS` manifest, then recreate the container with the same command.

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
2. In the web app, choose **Add a machine → Run setup on the machine**, and run the command it shows on the machine. The machine connects to the server over HTTPS and sets itself up to reconnect after a restart.
3. On your laptop or desktop, install **Outpost Desktop**. Open the Outpost logo menu, enter your address under **Add a server**, and choose **Sign in with browser**. Or open the address in any browser.

[Run a server from source](HOSTING.md) · [Security](../SECURITY.md)
