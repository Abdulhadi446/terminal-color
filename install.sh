#!/usr/bin/env bash
# install.sh - build terminal-color and make it runnable from any shell
# Usage: ./install.sh [--user|--system|--prefix DIR] [--offline]

set -euo pipefail

REPO_URL="${REPO_URL:-https://github.com/Abdulhadi446/terminal-color.git}"
BIN_NAME="terminal-color"

USER_LEVEL=1
PREFIX=""
OFFLINE=0

while (( $# > 0 )); do
  case "$1" in
    --system|-s) USER_LEVEL=0;;
    --user|-u) USER_LEVEL=1;;
    --prefix) shift; PREFIX="${1:?--prefix needs a directory}";;
    --offline) OFFLINE=1;;
    --help|-h)
      cat <<'HELP'
Usage: ./install.sh [--user|--system|--prefix DIR] [--offline]

  --user     install under ~/.local (default)
  --system   install under /usr/local (needs root or sudo)
  --prefix   custom install prefix
  --offline  do not touch the network; use the local cargo registry cache

The installer builds the release binary with cargo. Rust must be installed:
https://rustup.rs

After installing, run:  terminal-color
HELP
      exit 0
      ;;
    *) echo "unknown argument: $1" >&2; exit 2;;
  esac
  shift
done

log() { printf 'install: %s\n' "$*"; }
fail() { printf 'install: error: %s\n' "$*" >&2; exit 1; }

CARGO_BIN="$(command -v cargo || true)"
[[ -z "$CARGO_BIN" ]] && fail "cargo is not installed. Install Rust from https://rustup.rs and re-run."
if ! "$CARGO_BIN" --version >/dev/null 2>&1; then
  fail "cargo is installed but does not run; check your Rust toolchain."
fi
log "using $("$CARGO_BIN" --version)"

if [[ -n "$PREFIX" ]]; then
  BASE_DIR="$PREFIX"
  BIN_DIR="$PREFIX/bin"
else
  if (( USER_LEVEL == 0 )); then
    BASE_DIR="/usr/local"
    BIN_DIR="/usr/local/bin"
  else
    BASE_DIR="$HOME/.local"
    BIN_DIR="$HOME/.local/bin"
  fi
fi

mkdir -p "$BIN_DIR"
if [[ ! -w "$BIN_DIR" ]]; then
  fail "cannot write to $BIN_DIR (try sudo ./install.sh --system, or ./install.sh --user)"
fi

# Prefer the checkout this script sits in; otherwise fetch the repository.
SCRIPT_DIR=""
if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
  SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)" || true
fi

SOURCE_ARGS=()
SOURCE_NAME=""
for candidate in "$SCRIPT_DIR" "$PWD"; do
  if [[ -n "$candidate" && -f "$candidate/Cargo.toml" ]] &&
     grep -q '^name *= *"terminal-color"' "$candidate/Cargo.toml" 2>/dev/null; then
    SOURCE_ARGS=(--path "$candidate")
    SOURCE_NAME="$candidate"
    break
  fi
done

if [[ -n "$SOURCE_NAME" ]]; then
  log "building from $SOURCE_NAME"
else
  log "no local checkout found; building from $REPO_URL"
  SOURCE_ARGS=(--git "$REPO_URL")
fi

CARGO_FLAGS=(--locked --bin "$BIN_NAME" --root "$BASE_DIR")
(( OFFLINE == 1 )) && CARGO_FLAGS+=(--offline)

log "cargo install ${CARGO_FLAGS[*]} ${SOURCE_ARGS[*]}"
if ! "$CARGO_BIN" install "${CARGO_FLAGS[@]}" "${SOURCE_ARGS[@]}"; then
  if (( OFFLINE == 0 )); then
    log "install failed; retrying from the local cargo cache (--offline)"
    if ! "$CARGO_BIN" install "${CARGO_FLAGS[@]}" --offline "${SOURCE_ARGS[@]}"; then
      fail "cargo install failed (see the cargo output above)."
    fi
  else
    fail "cargo install failed (see the cargo output above)."
  fi
fi

if [[ ! -x "$BIN_DIR/$BIN_NAME" ]]; then
  fail "install step did not place $BIN_NAME in $BIN_DIR"
fi

# optional desktop entry (Linux/BSD): launches the app inside a terminal
# (skipped for custom prefixes, which are usually throwaway/portable installs)
if [[ -z "$PREFIX" && -d "$HOME/.local" ]]; then
  DESK_DIR="$HOME/.local/share/applications"
  mkdir -p "$DESK_DIR"
  cat > "$DESK_DIR/terminal-color.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Terminal Color
Comment=Fluid simulation rendered in the terminal with half blocks
Exec=$BIN_DIR/$BIN_NAME
Terminal=true
Categories=Graphics;
DESKTOP
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$DESK_DIR" >/dev/null 2>&1 || true
fi

# PATH help for user installs
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *)
    if [[ -n "$PREFIX" ]]; then
      log "$BIN_DIR is not on your PATH; add it to run $BIN_NAME from anywhere"
    else
      for rc in "$HOME/.bashrc" "$HOME/.zshrc" "$HOME/.profile"; do
        if [[ -f "$rc" ]]; then
          if ! grep -qF "$BIN_DIR" "$rc"; then
            printf '\n# terminal-color\nexport PATH="%s:$PATH"\n' "$BIN_DIR" >> "$rc"
            log "added $BIN_DIR to $rc (restart your shell)"
          fi
        fi
      done
    fi
    ;;
esac

cat <<EOF

terminal-color is installed.

Run it from any directory with:
    $BIN_NAME            # swirl ink with the mouse
    $BIN_NAME --demo     # self-driving pen, screen fills on its own

If your shell doesn't find it yet, either restart your shell or run:
    export PATH="$BIN_DIR:\$PATH"

EOF
