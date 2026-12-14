# Run an Outpost server

The bundled app starts a local server on port 6620. To build and run the server separately from source, use a checkout with Rust (edition 2024), Node.js 24+ (for building the React frontend bundle only), and OpenSSH if you plan to connect to machines over SSH.

## From a checkout

```sh
npm ci
npm run build
./target/release/outpost-server
```

Open **http://127.0.0.1:3000**. Local mode uses the current user’s OpenSSH configuration and stores data in `~/.outpost`. Set `OUTPOST_DATA_DIR` to choose a different directory. To open a local instance on another computer, forward its loopback port to the same port on yours, for example with `ssh -L 3000:127.0.0.1:3000 that-machine`.

## Hosted mode

Use a separate data directory for the hosted instance. Each verified account has its own machine list, session history and SSH key. For machines behind NAT, choose **Run setup on the machine** to connect out to the hosted server. [Machine setup](guide/02-machines.md)

```dotenv
OUTPOST_MODE=hosted
PUBLIC_APP_URL=https://outpost.example.com
OUTPOST_DATA_DIR=/var/lib/outpost
OUTPOST_EMAIL=smtp
OUTPOST_EMAIL_FROM="Outpost <no-reply@example.com>"
OUTPOST_SMTP_HOST=smtp.example.com
OUTPOST_SMTP_USERNAME=outpost
OUTPOST_SMTP_PASSWORD=your-smtp-password
OUTPOST_TRUST_PROXY=127.0.0.1,::1
```

Choose how Outpost sends account email, as described below, and put the server behind HTTPS. Set `OUTPOST_TRUST_PROXY` to the addresses of your actual reverse proxies. Preserve the original Host header and forward WebSocket upgrades for terminal clients and outbound machines. For example, add these directives to your nginx proxy location.

```nginx
proxy_http_version 1.1;
proxy_set_header Host $http_host;
proxy_set_header Upgrade $http_upgrade;
proxy_set_header Connection "upgrade";
proxy_read_timeout 75s;
```

### Account email

Hosted accounts confirm their email address, and a forgotten password is reset by email. Set `OUTPOST_EMAIL` to one of these providers. A server on a public address doesn't start without one, and it stops at startup if the provider's settings are incomplete. On a loopback address with no provider, the sign-up page shows the link itself, for local testing.

| `OUTPOST_EMAIL` | Sends email through | Settings |
| --- | --- | --- |
| `smtp` | Any SMTP server, such as your mail provider's or a relay you run | `OUTPOST_SMTP_HOST` and `OUTPOST_EMAIL_FROM`. Optional: `OUTPOST_SMTP_PORT`, `OUTPOST_SMTP_SECURITY`, and `OUTPOST_SMTP_USERNAME` with `OUTPOST_SMTP_PASSWORD`. |
| `webhook` | Your own service, which can send the email any way it likes | `OUTPOST_EMAIL_WEBHOOK_URL`. Optional: `OUTPOST_EMAIL_WEBHOOK_SECRET` and `OUTPOST_EMAIL_FROM`. |
| `engagelab` | [EngageLab](https://www.engagelab.com/)'s email API | `ENGAGE_LAB_USERNAME`, `ENGAGE_LAB_API_KEY`, and `OUTPOST_EMAIL_FROM` |
| `log` | Nothing. Each link is written to the server log. | None |

`OUTPOST_EMAIL_FROM` is the sender, such as `Outpost <no-reply@example.com>`.

**SMTP.** `OUTPOST_SMTP_SECURITY` is `tls` (TLS from the start, usually port 465), `starttls` (a plain connection that must switch to TLS before anything is sent, usually port 587), or `none`. It defaults to `tls` on port 465 and to `starttls` otherwise, and the port defaults to 465, 587, or 25 to match. Use `none` only for a relay on the same host or a network you trust, because the links in these emails let someone verify an account or reset its password.

**Webhook.** Outpost sends a `POST` with a JSON body for each email, and treats any answer other than 2xx as a failed delivery:

```json
{
  "from": "Outpost <no-reply@example.com>",
  "to": "ada@example.com",
  "subject": "Verify your Outpost email",
  "text": "Hello Ada, …",
  "html": "<div>…</div>",
  "purpose": "verify",
  "link": "https://outpost.example.com/verify-email?token=…"
}
```

`purpose` is `verify` or `reset`, and `from` is present only when `OUTPOST_EMAIL_FROM` is set. With `OUTPOST_EMAIL_WEBHOOK_SECRET`, the request has an `Authorization: Bearer <secret>` header for your service to check. The URL must use HTTPS, or plain HTTP to the same host.

**Log.** For a trial or a server only you use. The server writes a warning at startup, and then each email's address, subject, and link. Anyone who can read the server log can verify any account and reset any password, so don't use it on a server other people can sign up to.

When a delivery fails, the person sees a short message and can resend the link, and the server log records the provider's own error.

For a container deployment, use the published image as described in [Get Outpost](GET-OUTPOST.md#host-a-server-for-machines-anywhere), or build it with `docker build -t outpost .`. It serves on port 3000 as user 1000. Mount a writable persistent volume at `/state`, run one instance per data directory, and back up the whole directory, including accounts, machine registrations, history indexes, SSH keys, and the server secret. [Configuration example](../.env.example) · [Security](../SECURITY.md)
