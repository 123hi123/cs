#!/usr/bin/env bash
# cs 安裝腳本：下載預編譯 binary 到 ~/.local/bin（x86_64 靜態編譯，任何 Linux 皆可用）
# 安裝前會偵測 'cs' 名稱衝突（PATH 執行檔、shell alias/function），並詢問處理方式。
# 非互動環境可用 CS_ON_CONFLICT=overwrite|agent|abort 指定。
set -euo pipefail

REPO="123hi123/cs"
BIN_DIR="${CS_INSTALL_DIR:-$HOME/.local/bin}"
TARGET="$BIN_DIR/cs"
ARCH="$(uname -m)"

# ── 衝突偵測 ──────────────────────────────────────────────
conflicts=()   # 人類可讀描述
rc_hits=()     # 含 cs 定義的 rc 檔（供自動改名）
fish_fn=""     # fish 的 functions/cs.fish（檔名即函式名，需搬移）
path_hits=()   # PATH 上其他 cs 執行檔

# 判斷某個執行檔是不是本工具（舊版/其他位置的安裝不算衝突）
is_our_cs() {
    if command -v timeout >/dev/null 2>&1; then
        timeout 3 "$1" --version 2>/dev/null | grep -q '^cs '
    else
        "$1" --version 2>/dev/null | grep -q '^cs '
    fi
}

seen_paths=""
while IFS= read -r p; do
    [ -z "$p" ] && continue
    case "$seen_paths" in *"|$p|"*) continue ;; esac
    seen_paths="$seen_paths|$p|"
    if is_our_cs "$p"; then
        continue    # 本工具（升級或其他位置的舊安裝），不算衝突
    fi
    if [ "$p" = "$TARGET" ]; then
        conflicts+=("目標路徑已有別的程式: $p")
    else
        conflicts+=("PATH 上的其他執行檔: $p")
        path_hits+=("$p")
    fi
done < <(type -aP cs 2>/dev/null || true)

rc_files=(
    "$HOME/.bashrc" "$HOME/.bash_aliases" "$HOME/.bash_profile" "$HOME/.profile"
    "$HOME/.zshrc" "$HOME/.zprofile"
    "$HOME/.config/fish/config.fish"
)
pattern='^[[:space:]]*(alias[[:space:]]+cs=|(function[[:space:]]+)?cs[[:space:]]*\(\)|function[[:space:]]+cs([[:space:]]|$))'
for f in "${rc_files[@]}"; do
    [ -f "$f" ] || continue
    while IFS= read -r hit; do
        conflicts+=("shell 定義: $f:$hit")
        rc_hits+=("$f")
    done < <(grep -nE "$pattern" "$f" | cut -c1-160 || true)
done
if [ -f "$HOME/.config/fish/functions/cs.fish" ]; then
    fish_fn="$HOME/.config/fish/functions/cs.fish"
    conflicts+=("fish 函式檔: $fish_fn")
fi

# ── 有衝突時詢問處理方式 ──────────────────────────────────
refresh_shell=0   # 互動選「覆蓋」後，結尾自動把目前終端換成新的互動 shell
if [ ${#conflicts[@]} -gt 0 ]; then
    echo "⚠ 偵測到 'cs' 名稱衝突："
    printf '   - %s\n' "${conflicts[@]}"
    echo
    choice=""
    asked_tty=0
    case "${CS_ON_CONFLICT:-ask}" in
        overwrite) choice=1 ;;
        agent)     choice=2 ;;
        abort)     choice=3 ;;
        *)
            if [ -r /dev/tty ] && [ -w /dev/tty ]; then
                asked_tty=1
                {
                    echo "請選擇處理方式："
                    echo "  [1] 覆蓋：繼續安裝，rc 檔中的 cs alias/function 自動改名為 cs_old（原檔備份為 *.bak-cs-install），完成後自動重新載入目前的 shell"
                    echo "  [2] 複製衝突報告給 AI agent 處理（先不安裝）"
                    echo "  [3] 取消安裝"
                    printf "> "
                } > /dev/tty
                read -r choice < /dev/tty
            else
                echo "非互動環境無法詢問；請設定 CS_ON_CONFLICT=overwrite|agent|abort 後重試。" >&2
                exit 1
            fi
            ;;
    esac

    case "$choice" in
        1)
            # 只在互動選擇時自動刷新 shell；CS_ON_CONFLICT=overwrite 的腳本／CI
            # 情境不能被 exec 成互動 shell 卡住
            if [ "$asked_tty" = 1 ]; then
                refresh_shell=1
            fi
            if [ ${#rc_hits[@]} -gt 0 ]; then
                for f in $(printf '%s\n' "${rc_hits[@]}" | sort -u); do
                    cp "$f" "$f.bak-cs-install"
                    sed -i \
                        -e 's/^\([[:space:]]*\)alias[[:space:]]\{1,\}cs=/\1alias cs_old=/' \
                        -e 's/^\([[:space:]]*\)cs[[:space:]]*()/\1cs_old()/' \
                        -e 's/^\([[:space:]]*\)function[[:space:]]\{1,\}cs[[:space:]]*()/\1function cs_old()/' \
                        -e 's/^\([[:space:]]*\)function[[:space:]]\{1,\}cs\([[:space:]]*\)$/\1function cs_old\2/' \
                        "$f"
                    echo "✔ 已把 $f 裡的 cs 改名為 cs_old（備份：$f.bak-cs-install）"
                done
                if [ "$refresh_shell" != 1 ]; then
                    echo "  （已開啟的終端請執行 unalias cs 或 unset -f cs，或開新終端）"
                fi
            fi
            if [ -n "$fish_fn" ]; then
                sed 's/function[[:space:]]\{1,\}cs\b/function cs_old/' "$fish_fn" \
                    > "${fish_fn%/*}/cs_old.fish"
                mv "$fish_fn" "$fish_fn.bak-cs-install"
                echo "✔ 已把 fish 函式改名為 cs_old（原檔備份：$fish_fn.bak-cs-install）"
            fi
            ;;
        2)
            report="我正在安裝 cs（Claude Code settings.json profile 切換器，https://github.com/$REPO），目標路徑 $TARGET，但偵測到既有的 'cs' 名稱衝突：
$(printf ' - %s\n' "${conflicts[@]}")
請幫我處理這些衝突：把既有的 alias / shell function / 執行檔改名（保留原功能）或移除，讓 'cs' 指向新工具，處理完後重新執行：
curl -fsSL https://raw.githubusercontent.com/$REPO/main/install.sh | bash"
            echo
            echo "──── 衝突報告（貼給 AI agent）────"
            echo "$report"
            echo "──────────────────────────────────"
            copied=""
            if command -v wl-copy >/dev/null 2>&1; then
                printf '%s' "$report" | wl-copy && copied="wl-copy"
            elif command -v xclip >/dev/null 2>&1; then
                printf '%s' "$report" | xclip -selection clipboard && copied="xclip"
            elif command -v xsel >/dev/null 2>&1; then
                printf '%s' "$report" | xsel -ib && copied="xsel"
            elif command -v pbcopy >/dev/null 2>&1; then
                printf '%s' "$report" | pbcopy && copied="pbcopy"
            fi
            if [ -n "$copied" ]; then
                echo "✔ 報告已複製到剪貼簿（$copied），直接貼給 AI agent 即可。"
            else
                echo "$report" > /tmp/cs-conflict-report.txt
                echo "✔ 報告已存到 /tmp/cs-conflict-report.txt（找不到剪貼簿工具）。"
            fi
            echo "本次不安裝。處理完衝突後請重新執行安裝指令。"
            exit 0
            ;;
        *)
            echo "已取消安裝。"
            exit 1
            ;;
    esac
    echo
fi

# ── 下載安裝 ──────────────────────────────────────────────
mkdir -p "$BIN_DIR"

if [ "$ARCH" = "x86_64" ]; then
    URL="https://github.com/$REPO/releases/latest/download/cs-x86_64-linux"
    echo "下載 $URL ..."
    curl -fsSL "$URL" -o "$BIN_DIR/cs.tmp"
    chmod +x "$BIN_DIR/cs.tmp"
    mv "$BIN_DIR/cs.tmp" "$TARGET"
elif command -v cargo >/dev/null 2>&1; then
    echo "非 x86_64（$ARCH），改用 cargo 從原始碼編譯..."
    cargo install --git "https://github.com/$REPO" --root "${BIN_DIR%/bin}" cs
else
    echo "錯誤：$ARCH 架構沒有預編譯 binary，且找不到 cargo。" >&2
    echo "請先安裝 Rust（https://rustup.rs）後重新執行。" >&2
    exit 1
fi

echo "✔ 已安裝 cs 到 $TARGET"

case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *)
        echo "⚠ $BIN_DIR 不在 PATH 中，請把下面這行加進 shell 設定檔："
        echo "    export PATH=\"$BIN_DIR:\$PATH\""
        ;;
esac

# 安裝後確認 PATH 上會執行到的是新工具
if [ ${#path_hits[@]} -gt 0 ]; then
    winner="$(type -aP cs 2>/dev/null | head -1 || true)"
    if [ -n "$winner" ] && [ "$winner" != "$TARGET" ]; then
        echo "⚠ PATH 中 $winner 仍會優先於 $TARGET，請調整 PATH 順序或移除該檔案。"
    fi
fi

# ── shell 整合：cs t（終端限定切換）、cs token 需要 wrapper 才能改目前 shell 的環境 ──
# rc 檔不存在時直接建立（錯誤訊息與 README 都承諾「重跑 install.sh 會自動加入」）
init_added=()
if [ -f "$HOME/.bashrc" ] || command -v bash >/dev/null 2>&1; then
    if [ ! -f "$HOME/.bashrc" ] || ! grep -q 'cs shell-init' "$HOME/.bashrc"; then
        printf '\n# cs shell integration（cs t 終端限定切換、cs token）\ncommand -v cs >/dev/null 2>&1 && eval "$(cs shell-init bash)"\n' >> "$HOME/.bashrc"
        init_added+=("~/.bashrc")
    fi
fi
if [ -f "$HOME/.zshrc" ] || command -v zsh >/dev/null 2>&1; then
    if [ ! -f "$HOME/.zshrc" ] || ! grep -q 'cs shell-init' "$HOME/.zshrc"; then
        printf '\n# cs shell integration（cs t 終端限定切換、cs token）\ncommand -v cs >/dev/null 2>&1 && eval "$(cs shell-init zsh)"\n' >> "$HOME/.zshrc"
        init_added+=("~/.zshrc")
    fi
fi
if [ -d "$HOME/.config/fish" ] || command -v fish >/dev/null 2>&1; then
    mkdir -p "$HOME/.config/fish"
    fish_conf="$HOME/.config/fish/config.fish"
    if [ ! -f "$fish_conf" ] || ! grep -q 'cs shell-init' "$fish_conf"; then
        printf '\n# cs shell integration（cs t 終端限定切換、cs token）\ncommand -q cs; and cs shell-init fish | source\n' >> "$fish_conf"
        init_added+=("~/.config/fish/config.fish")
    fi
fi
if [ ${#init_added[@]} -gt 0 ]; then
    echo "✔ 已把 shell 整合加進：${init_added[*]}（cs t 終端限定切換、cs token 需要；含 claude wrapper）"
fi

echo "執行 cs 開始使用（第一次會請你確認 settings.json 路徑）"

# ── 覆蓋後自動刷新目前的終端 ──────────────────────────────
# 互動選「覆蓋」時，目前終端的 shell 記憶體裡仍載著改名前的 cs alias/function
# （或舊的 command hash）。啟動一個接在 /dev/tty 上的新互動 shell，使用者不用
# 開新終端就能用 cs。只在下列條件全部成立時才做，否則退回手動提示：
#   1. 新 shell 裡 cs 真的會解析到剛裝的 binary（BIN_DIR 在 PATH、沒有其他 cs 優先）
#   2. 父行程就是這個終端的互動 shell 本人（session leader 且是已知 shell）——
#      從 wrapper 腳本、sudo、自動化工具呼叫時刷新只會擋住後續流程或開錯身分的 shell
if [ "$refresh_shell" = 1 ] && [ -r /dev/tty ] && [ -w /dev/tty ]; then
    can_refresh=1
    case ":$PATH:" in
        *":$BIN_DIR:"*) ;;
        *) can_refresh=0 ;;
    esac
    if [ "$(type -aP cs 2>/dev/null | head -1 || true)" != "$TARGET" ]; then
        can_refresh=0
    fi
    parent_comm="$(ps -o comm= -p "$PPID" 2>/dev/null | sed 's/^-//' || true)"
    parent_stat="$(ps -o stat= -p "$PPID" 2>/dev/null || true)"
    sh_bin=""
    case "$parent_comm" in
        bash|zsh|fish|ksh) sh_bin="$(command -v "$parent_comm" 2>/dev/null || true)" ;;
    esac
    case "$parent_stat" in
        *s*) ;;    # 小寫 s = session leader（終端的互動 shell）
        *) can_refresh=0 ;;
    esac
    if [ -z "$sh_bin" ] || [ ! -x "$sh_bin" ]; then
        can_refresh=0
    fi
    if [ "$can_refresh" = 1 ]; then
        echo "→ 重新載入 shell（$sh_bin）中，這個終端可直接使用 cs；exit 會回到原本的位置"
        rc=0
        "$sh_bin" -i < /dev/tty > /dev/tty 2> /dev/tty || rc=$?
        # 只有啟動失敗（126/127）才提示；使用者在新 shell 裡的退出碼不代表安裝失敗
        if [ "$rc" = 126 ] || [ "$rc" = 127 ]; then
            echo "⚠ 無法啟動 $sh_bin，請開新終端後使用 cs"
        fi
        exit 0
    fi
    echo "（已開啟的終端請執行 unalias cs 或 unset -f cs，或開新終端後使用 cs）"
fi
