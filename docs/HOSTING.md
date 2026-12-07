# Run an Outpost server

The bundled app starts a local server on port 6620. To run the server separately, use a checkout with Node.js 24+, npm, and OpenSSH if you plan to connect to machines over SSH.

## From a checkout

```sh
ONNXRUNTIME_NODE_INSTALL=skip npm ci
npm run build
npm start
```

Open **http://127.0.0.1:3000**. Local mode uses the current user’s OpenSSH configuration and stores data in `~/.outpost`. Set `OUTPOST_DATA_DIR` to choose a different directory. To open a local instance on another computer, forward its loopback port to the same port on yours, for example with `ssh -L 3000:127.0.0.1:3000 that-machine`.

## Hosted mode

Use a separate data directory for the hosted instance. Each verified account has its own workspace and SSH key. For machines behind NAT, choose **Run setup on the machine** to connect out to the hosted server. [Machine setup](guide/02-machines.md)

```dotenv
OUTPOST_MODE=hosted
NODE_ENV=production
PUBLIC_APP_URL=https://outpost.example.com
OUTPOST_DATA_DIR=/var/lib/outpost
ENGAGE_LAB_USERNAME=your-username
ENGAGE_LAB_API_KEY=your-api-key
ENGAGE_LAB_FROM_EMAIL="Outpost <no-reply@example.com>"
OUTPOST_TRUST_PROXY=127.0.0.1,::1
```

Configure email delivery and put the server behind HTTPS. Set `OUTPOST_TRUST_PROXY` to the addresses of your actual reverse proxies. Preserve the original Host header and forward WebSocket upgrades for terminal clients and outbound machines. For example, add these directives to your nginx proxy location.

```nginx
proxy_http_version 1.1;
proxy_set_header Host $http_host;
proxy_set_header Upgrade $http_upgrade;
proxy_set_header Connection "upgrade";
proxy_read_timeout 75s;
```

For a container deployment, use the published image as described in [Get Outpost](GET-OUTPOST.md#host-a-server-for-machines-anywhere), or build it with `docker build -t outpost .`. It serves on port 3000 as user 1000. Mount a writable persistent volume at `/state`, run one instance per data directory, and back up the whole directory, including accounts, workspace data, SSH keys, and the server secret. [Configuration example](../.env.example) · [Security](../SECURITY.md)
