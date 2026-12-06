#!/bin/bash
# Create a disposable keychain on the hosted macOS runner. Secrets are supplied only to this step.
set -euo pipefail
umask 077
: "${MAC_TEAM_ID:?Missing Mac signing team}" "${MAC_NOTARY_APPLE_ID:?Missing Apple ID}" "${MAC_NOTARY_APP_PASSWORD:?Missing notarization password}"
keychain="$RUNNER_TEMP/outpost-release.keychain-db"
pass=$(openssl rand -hex 32)
security create-keychain -p "$pass" "$keychain"
security set-keychain-settings -lut 3600 "$keychain"
security unlock-keychain -p "$pass" "$keychain"
if [[ "$1" == sign ]]; then
  : "${MAC_CERTIFICATE_P12:?Missing Developer ID certificate}" "${MAC_CERTIFICATE_PASSWORD:?Missing certificate password}"
  certificate="$RUNNER_TEMP/outpost-identity.p12"
  trap 'rm -f "$certificate"' EXIT
  printf '%s' "$MAC_CERTIFICATE_P12" | /usr/bin/base64 -D > "$certificate"
  security import "$certificate" -k "$keychain" -P "$MAC_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
  # Apple PKI's public intermediate chains to the system Apple root.
  security import desktop/packaging/apple-developer-id-g2.pem -k "$keychain"
  security set-key-partition-list -S apple-tool:,apple: -s -k "$pass" "$keychain" >/dev/null
  security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"
  identity=$(security find-identity -v -p codesigning "$keychain" | awk -v team="($MAC_TEAM_ID)\"" '/"Developer ID Application: / && index($0, team) {print $2}')
  [[ "$identity" =~ ^[0-9A-Fa-f]{40}$ ]] || { echo 'Expected one valid Developer ID Application identity for the selected team'; exit 1; }
  echo "MAC_SIGN_IDENTITY=$identity" >> "$GITHUB_ENV"
fi
xcrun notarytool store-credentials outpost-ci --keychain "$keychain" --apple-id "$MAC_NOTARY_APPLE_ID" \
  --team-id "$MAC_TEAM_ID" --password "$MAC_NOTARY_APP_PASSWORD" --validate
echo "NOTARY_KEYCHAIN=$keychain" >> "$GITHUB_ENV"
echo 'NOTARY_PROFILE=outpost-ci' >> "$GITHUB_ENV"
