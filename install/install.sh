#!/usr/bin/env sh
# Zero-Rust-install macOS/Linux installer for LACA MCP
# Usage: curl -fsSL https://raw.githubusercontent.com/<owner>/<repo>/main/install/install.sh | sh
set -eu

REPO="${LACA_REPO:-local-agentic-coding-assistant-mcp}"
VERSION="${LACA_VERSION:-latest}"
INSTALL_DIR="${LACA_INSTALL_DIR:-$HOME/.local/bin}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Darwin)
    case "$ARCH" in
      arm64|aarch64) TARGET="aarch64-apple-darwin" ;;
      x86_64)        TARGET="x86_64-apple-darwin" ;;
      *) echo "Unsupported macOS arch: $ARCH" >&2; exit 1 ;;
    esac
    ;;
  Linux)
    case "$ARCH" in
      aarch64|arm64) TARGET="aarch64-unknown-linux-musl" ;;
      x86_64)        TARGET="x86_64-unknown-linux-musl" ;;
      *) echo "Unsupported Linux arch: $ARCH" >&2; exit 1 ;;
    esac
    ;;
  *) echo "Unsupported OS: $OS" >&2; exit 1 ;;
esac

ASSET="laca-${TARGET}.tar.gz"
if [ "$VERSION" = "latest" ]; then
  URL="https://github.com/${REPO}/releases/latest/download/${ASSET}"
else
  URL="https://github.com/${REPO}/releases/download/${VERSION}/${ASSET}"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Downloading ${URL} ..."
curl -fsSL "$URL" -o "${TMP_DIR}/${ASSET}"
tar -xzf "${TMP_DIR}/${ASSET}" -C "$TMP_DIR"

mkdir -p "$INSTALL_DIR"
mv "${TMP_DIR}/laca" "${INSTALL_DIR}/laca"
chmod +x "${INSTALL_DIR}/laca"

echo ""
echo "Installed laca to ${INSTALL_DIR}/laca"
echo "Ensure ${INSTALL_DIR} is on your PATH, then run: laca setup"
