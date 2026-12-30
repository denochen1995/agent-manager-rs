#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_DIR="$(cd "$ROOT_DIR/.." && pwd)"
DIST_DIR="$REPO_DIR/dist"
PKG_NAME="agent-manager-rs-linux-x86_64"
STAGE_DIR="$DIST_DIR/$PKG_NAME"

cd "$ROOT_DIR"
"${CARGO:-$HOME/.cargo/bin/cargo}" build --release --offline

rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR"

cp "$ROOT_DIR/target/release/agent-manager-rs" "$STAGE_DIR/agent-manager-rs"
chmod +x "$STAGE_DIR/agent-manager-rs"

cat > "$STAGE_DIR/install.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

mkdir -p "$BIN_DIR"
install -m 755 "$SCRIPT_DIR/agent-manager-rs" "$BIN_DIR/agent-manager-rs"
ln -sf "$BIN_DIR/agent-manager-rs" "$BIN_DIR/am"

echo "Installed:"
echo "  $BIN_DIR/agent-manager-rs"
echo "  $BIN_DIR/am -> agent-manager-rs"

if ! command -v tmux >/dev/null 2>&1; then
  echo "Warning: tmux is not installed. Please install tmux before running."
fi

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) echo "Note: add $BIN_DIR to your PATH to run 'am' directly." ;;
esac
EOF
chmod +x "$STAGE_DIR/install.sh"

cat > "$STAGE_DIR/README.txt" <<'EOF'
agent-manager-rs (Rust TUI)
===========================
Install:
  ./install.sh

Run:
  am
  # or
  agent-manager-rs

Keybindings:
  n          Spawn new agent (kimi, mcode, qwen, claude, codex, ...)
  Enter / i  Interactive mode inside Preview (keeps sidebar visible)
  Ctrl+G     Exit interactive Preview focus back to sidebar
  Tab / 1 / 2Switch between Preview and Mira Inbox
  1..9       Trigger Choice Card option in Mira Inbox
  RightClick Session context menu (Rename / Restart / Kill / Remove)
  q          Quit
EOF

tar -C "$DIST_DIR" -czf "$DIST_DIR/$PKG_NAME.tar.gz" "$PKG_NAME"
echo "Created package: $DIST_DIR/$PKG_NAME.tar.gz"
