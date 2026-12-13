---
title: Machines & Setup
section: Getting Started
order: 20
summary: Add this computer, connect remote machines, and manage their coding tools.
---

# Machines & Setup

A **machine** is the computer and user account where your project and coding tools live. Outpost installs its machine service under that account. It supports local sessions on macOS, Windows, and Linux, including WSL.

## Choosing a connection method

Open [Machines](/) and choose **Add a machine**.

| Method | Best when | How it works |
| --- | --- | --- |
| **Add local machine** | The computer running your local Outpost server. | Outpost starts the machine service under your current account. This option appears when the local machine is missing. |
| **Connect over SSH** | The Outpost server can reach the remote account over SSH (directly or via a bastion/jump host). | Outpost installs `~/.outpost/bin/outpost-terminal` over SSH and opens SSH connections only when managing or attaching to sessions. |
| **Run setup on the machine** (Outbound) | The machine is behind NAT or a firewall and cannot accept inbound SSH, but can make outbound HTTPS requests to Outpost. | Run the one-time command shown for your platform. The machine opens an authenticated connection back to Outpost. |

In local mode, Outpost adds **This computer** on first launch. If you need to add it yourself, setup runs automatically when you click **Add local machine**.

![Adding the local machine and waiting for Software to show Ready](../images/local-machine.gif)

## Software inspection and setup

![Outpost Machines view showing software readiness and sessions on a workstation](../images/workspace.png)

Select a machine to view its **Software** panel:

- Outpost inspects the machine's login `PATH` and marks each supported coding tool (**Claude Code**, **Codex**, **Kimi Code**, **Antigravity CLI**, **DeepSeek Harness**, **Pi**, **omp**, **OpenCode**) as available or missing.
- Click **Set up** next to any missing tool to install it using its official installer (or offline archives if `OUTPOST_TOOL_ASSET_DIR` is configured on the server).
- Open **View setup log** to inspect installation output and diagnostics.

## Proxies

The **Proxies** panel on a machine's page holds proxies for that machine's sessions. Each machine has its own.

- **Add proxy** asks for a name, the type (**HTTP (CONNECT)** or **SOCKS5**), host, port and an optional username and password. An HTTP proxy can be reached over TLS, and **Skip verifying the proxy's certificate** accepts one with a self-signed certificate. **No proxy for** lists hosts, domains (`.example.com`) and IPv4 ranges (`10.0.0.0/8`) that sessions reach directly.
- Proxies are stored on the machine in `~/.outpost/proxies.json`, readable only by its account. Editing leaves the password field empty: leave it empty to keep the stored password.
- **Test** checks the proxy the way a session uses it: Outpost opens a session's CONNECT listener on the machine and runs `curl --proxytunnel` with only the proxy variables a coding tool gets, fetching `http://captive.apple.com/hotspot-detect.html`. It passes when the page says Success and reports how long it took. A proxy that shows its own sign-in page fails. The test needs `curl` on the machine.
- A proxy that a session uses cannot be removed. Change those sessions first.
- In Outpost Desktop, choose **Manage proxies** beside the **Proxy** field of New session or Edit session. It manages the proxies of the form's machine, on the server the form uses, and names both. A proxy you add there is chosen when you go back to the form.

Sessions choose a proxy in their **Proxy** field (see [Sessions](03-sessions.md#launch-settings)).

## Providers

The **Providers** panel on a machine's page holds custom model endpoints (such as an internal LLM gateway or 3rd-party API) for that machine's sessions.

- **Add provider** asks for a name, the wire protocol (**Anthropic (Messages)**, **OpenAI (Responses)**, **OpenAI (Chat Completions)**, or **Google Gemini**), base URL, API token, and an optional default model. Check **Skip TLS certificate verification** for endpoints using internal self-signed certificates.
- API tokens are stored owner-only on the machine (`machine.sqlite`) and are never sent back to browser or desktop clients.
- OpenCode supports all four protocols. For a custom provider, set the model ID on the provider or session. For a native OpenCode provider, use `provider/model` in the session’s **Model** field.
- Each session's **Provider** dropdown filters to protocols compatible with its coding tool, and in Outpost Desktop you can open **Manage providers** directly beside the **Provider** field.

![Adding a Company Gateway provider on Workstation and selecting it for a new Claude Code session](../images/providers.gif)

## Checking status and removing a machine

On the Linux machine itself, inspect the active enrollment with:

```bash
~/.outpost/bin/outpost-terminal status
```

To cleanly move or remove a machine:

1. Run unenrollment as the original Linux execution user:
   ```bash
   # Releases enrollment and stops the outbound connection starting at boot, keeping your sessions and files
   ~/.outpost/bin/outpost-terminal unenroll

   # Or stop all sessions first and remove the binary too
   ~/.outpost/bin/outpost-terminal uninstall
   ```
2. Click **Remove machine** from the machine's **…** menu in [Machines](/). This closes connections and revokes any outbound credentials even if the machine is offline.

> [!IMPORTANT]
> Enrollment automatically creates `~/.outpost/bin/outpost`. To invoke `outpost` from any shell on the machine, see [Installing the Machine CLI](05-machine-cli.md#installing-the-cli).
