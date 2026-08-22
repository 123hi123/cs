#!/usr/bin/env bash
# cs 安裝腳本：下載預編譯 binary 到 ~/.local/bin（x86_64 靜態編譯，任何 Linux 皆可用）
set -euo pipefail

REPO="123hi123/cs"
BIN_DIR="${CS_INSTALL_DIR:-$HOME/.local/bin}"
ARCH="$(uname -m)"

mkdir -p "$BIN_DIR"

if [ "$ARCH" = "x86_64" ]; then
    URL="https://github.com/$REPO/releases/latest/download/cs-x86_64-linux"
    echo "下載 $URL ..."
    curl -fsSL "$URL" -o "$BIN_DIR/cs.tmp"
    chmod +x "$BIN_DIR/cs.tmp"
    mv "$BIN_DIR/cs.tmp" "$BIN_DIR/cs"
elif command -v cargo >/dev/null 2>&1; then
    echo "非 x86_64（$ARCH），改用 cargo 從原始碼編譯..."
    cargo install --git "https://github.com/$REPO" --root "${BIN_DIR%/bin}" cs
else
    echo "錯誤：$ARCH 架構沒有預編譯 binary，且找不到 cargo。" >&2
    echo "請先安裝 Rust（https://rustup.rs）後重新執行。" >&2
    exit 1
fi

echo "✔ 已安裝 cs 到 $BIN_DIR/cs"

case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *)
        echo "⚠ $BIN_DIR 不在 PATH 中，請把下面這行加進 shell 設定檔："
        echo "    export PATH=\"$BIN_DIR:\$PATH\""
        ;;
esac

echo "執行 cs 開始使用（第一次會請你確認 settings.json 路徑）"
