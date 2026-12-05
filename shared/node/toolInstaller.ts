import type { SoftwareId } from '../model'
import { harnesses } from '../harnesses'
import chatAgents from '../chatAgents.json' with { type: 'json' }

// Outpost never uses administrator rights on a machine. A system command it
// needs and cannot install as the execution account stops setup, naming what an
// administrator would install.
const requirements = `require_command() {
  command -v "$1" >/dev/null 2>&1 && return
  echo "$1 is missing on this machine. Outpost installs nothing with administrator rights: ask an administrator to install $2, then set up again." >&2
  exit 1
}`

export function toolInstaller(id: SoftwareId): string {
  if (id === 'claude-agent-acp')
    return `#!/bin/sh
set -eu
# Install the official Claude Code ACP adapter ${chatAgents.claude.version} (${chatAgents.claude.license}) for Outpost Chat.
# Outpost runs it with this machine's own claude, so its bundled copy is removed.
${requirements}
require_command curl curl
case "$(uname -m)" in
  x86_64) arch=x64 ;;
  aarch64|arm64) arch=arm64 ;;
  *) echo 'The adapter requires x86_64 or arm64.' >&2; exit 1 ;;
esac
case "$(uname -s)" in
  Darwin)
    require_command unzip unzip
    asset="claude-agent-acp-darwin-$arch.zip" ;;
  Linux)
    require_command tar tar
    suffix=''
    if ldd --version 2>&1 | grep -qi musl; then
      suffix=-musl
      [ -e /usr/lib/libstdc++.so.6 ] || {
        echo 'The adapter needs libstdc++, which is missing on this machine. Outpost installs nothing with administrator rights: ask an administrator to install libstdc++ and libgcc, then set up again.' >&2
        exit 1
      }
    fi
    asset="claude-agent-acp-linux-$arch$suffix.tar.gz" ;;
  *) echo 'The adapter requires macOS or Linux.' >&2; exit 1 ;;
esac
version='${chatAgents.claude.version}'
umask 077
mkdir -p "$HOME/.outpost/bin" "$HOME/.outpost/agents"
work=$(mktemp -d "$HOME/.outpost/agents/.install.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM
echo "Downloading the Claude Code ACP adapter $version ($asset)..."
curl --proto '=https' --tlsv1.2 -fSL --connect-timeout 15 --max-time 900 \
  "https://github.com/${chatAgents.claude.repository}/releases/download/v$version/$asset" -o "$work/$asset"
mkdir "$work/unpacked"
case "$asset" in
  *.zip) unzip -q "$work/$asset" -d "$work/unpacked" ;;
  *) tar -xzf "$work/$asset" -C "$work/unpacked" ;;
esac
rm -f "$work/$asset" "$work/unpacked/claude"
chmod 700 "$work/unpacked/claude-agent-acp"
[ "$("$work/unpacked/claude-agent-acp" --version)" = "$version" ] || { echo 'Unexpected adapter version.' >&2; exit 1; }
rm -rf "$HOME/.outpost/agents/claude-agent-acp-$version"
mv "$work/unpacked" "$HOME/.outpost/agents/claude-agent-acp-$version"
ln -sfn "../agents/claude-agent-acp-$version/claude-agent-acp" "$HOME/.outpost/bin/.claude-agent-acp.new"
mv -f "$HOME/.outpost/bin/.claude-agent-acp.new" "$HOME/.outpost/bin/claude-agent-acp"
echo "Claude Code ACP adapter $version installed."
`
  const harness = harnesses.find(harness => harness.id === id)
  if (harness && harness.installer === null)
    return `#!/bin/sh
# ${harness.label} has no installer Outpost can run: it is installed on the machine beforehand.
echo '${harness.label} is not installed for this account, or \`${harness.command}\` is not on its login PATH. Outpost does not install ${harness.label}: install it on this machine, then check software again.' >&2
exit 1
`
  if (harness && 'npm' in harness.installer) {
    const [major, minor] = harness.installer.node.split('.').map(Number)
    return `#!/bin/sh
set -eu
# Install the official ${harness.label} package from npm as the execution user.
command -v node >/dev/null 2>&1 && command -v npm >/dev/null 2>&1 || { echo 'Install Node.js ${harness.installer.node} or newer and npm first.' >&2; exit 1; }
node -e 'const [major,minor]=process.versions.node.split(".").map(Number);if(major<${major}||(major===${major}&&minor<${minor}))process.exit(1)' || { echo 'Node.js ${harness.installer.node} or newer is required.' >&2; exit 1; }
npm install --global --prefix "$HOME/.local" '${harness.installer.npm}'
echo '${harness.label} installed. Configure its model provider before starting a session.'
`
  }
  if (harness && 'url' in harness.installer)
    return `#!/bin/sh
set -eu
# Install ${harness.label} using its official installer, as the execution user.
${requirements}
require_command curl curl
${harness.installer.shell === 'bash' ? 'require_command bash Bash\n' : ''}work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM
curl -fsSL --connect-timeout 15 --max-time 120 '${harness.installer.url}' -o "$work/install.sh"
${harness.installer.shell} "$work/install.sh"
echo '${harness.label} installer finished.'
`
  if (id !== 'bash') throw new Error('Unknown software requirement.')
  // Bash is part of the machine, not something its account can install.
  return `#!/bin/sh
set -eu
${requirements}
require_command bash Bash
`
}
