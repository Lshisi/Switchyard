#!/bin/sh
set -eu

REPO="Lshisi/Switchyard"
APP_NAME="Switchyard.app"
INSTALL_DIR="/Applications"

if [ "$(uname -s)" != "Darwin" ]; then
  echo "This install script is for macOS. For Windows, download the installer from:"
  echo "https://github.com/${REPO}/releases/latest"
  exit 1
fi

ARCH="$(uname -m)"
case "$ARCH" in
  arm64|aarch64) ARCH_KEY="aarch64" ;;
  x86_64)        ARCH_KEY="x64" ;;
  *)
    echo "Unsupported macOS architecture: $ARCH"
    exit 1
    ;;
esac

echo "Fetching latest Switchyard release for macOS (${ARCH_KEY})..."
RELEASE_JSON="$(curl -fsSL -H "Accept: application/vnd.github+json" "https://api.github.com/repos/${REPO}/releases/latest")"

TAR_URL="$(printf '%s' "$RELEASE_JSON" | grep -oE '"browser_download_url":[[:space:]]*"[^"]+'"${ARCH_KEY}"'\.app\.tar\.gz"' | head -n 1 | sed -E 's/.*"([^"]+)"/\1/')"
SUMS_URL="$(printf '%s' "$RELEASE_JSON" | grep -oE '"browser_download_url":[[:space:]]*"[^"]+SHA256SUMS\.txt"' | head -n 1 | sed -E 's/.*"([^"]+)"/\1/' || true)"

if [ -z "$TAR_URL" ]; then
  echo "Could not find a macOS (${ARCH_KEY}) .app.tar.gz asset in the latest release."
  echo "Please check https://github.com/${REPO}/releases/latest"
  exit 1
fi

ASSET_NAME="$(basename "$TAR_URL")"
TMP_DIR="$(mktemp -d /tmp/switchyard-install.XXXXXX)"
cleanup() { rm -rf "$TMP_DIR"; }
trap cleanup EXIT

echo "Downloading ${ASSET_NAME}..."
curl -fL --progress-bar -o "${TMP_DIR}/${ASSET_NAME}" "$TAR_URL"

if [ -n "$SUMS_URL" ]; then
  echo "Verifying SHA-256 checksum..."
  curl -fsSL -o "${TMP_DIR}/SHA256SUMS.txt" "$SUMS_URL"
  EXPECTED="$(grep -i "${ASSET_NAME}" "${TMP_DIR}/SHA256SUMS.txt" | awk '{print tolower($1)}' | head -n 1 || true)"
  ACTUAL="$(shasum -a 256 "${TMP_DIR}/${ASSET_NAME}" | awk '{print tolower($1)}')"
  if [ -n "$EXPECTED" ] && [ "$EXPECTED" != "$ACTUAL" ]; then
    echo "SHA-256 verification failed! Expected ${EXPECTED}, got ${ACTUAL}"
    exit 1
  fi
fi

echo "Extracting to ${INSTALL_DIR}/${APP_NAME}..."
tar -xzf "${TMP_DIR}/${ASSET_NAME}" -C "${TMP_DIR}"
rm -rf "${INSTALL_DIR}/${APP_NAME}"
mv "${TMP_DIR}/${APP_NAME}" "${INSTALL_DIR}/${APP_NAME}"
xattr -cr "${INSTALL_DIR}/${APP_NAME}" 2>/dev/null || true

echo "Switchyard installed successfully! Launching..."
open -a "${INSTALL_DIR}/${APP_NAME}"
