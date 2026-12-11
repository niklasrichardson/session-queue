#!/usr/bin/env bash
#
# Install cq and cq-top from this checkout, point them at a queue root, and set up
# Claude Code to use them. For macOS and Linux. The Windows steps are in
# docs/SETUP.md.
#
# It prints a plan and changes nothing unless you pass --apply. It is safe to run
# again: a step that is already done is reported as [ok] and skipped. The install
# step is the exception: it rebuilds every time, so a pulled change is picked up.
#
# It never edits your shell profile or ~/.claude/CLAUDE.md. Run it with --help.
#
# Written for bash 3.2, the bash that macOS ships.

set -euo pipefail

APPLY=0
ROOT=""
LINK_DIR=""
DO_INSTALL=1
DO_CLAUDE=1
TODOS=0
FAILS=0
CONFIG_OK=1
CLAUDE_CHANGED=0

usage() {
  cat <<'EOF'
Usage: tools/setup.sh [options]

Installs cq and cq-top from this checkout and sets up Claude Code to use them.
Prints a plan and changes nothing unless you pass --apply. Safe to run again;
the install step rebuilds each time.

Options:
  --apply          Make the changes. Without it, only print the plan.
  --root DIR       Absolute path of the queue root. It is written to
                   .cargo/config.toml as CQ_DEFAULT_ROOT, so the installed
                   programs use it without an environment variable. Without
                   --root, they use CQ_ROOT if set, else the per-user default.
  --link-dir DIR   Also link cq and cq-top into DIR, for an app that does not
                   read your shell profile. DIR must already be on that app's
                   PATH. Off by default.
  --skip-install   Do not build or install the programs.
  --skip-claude    Do not touch ~/.claude.
  -h, --help       Show this help.

Never edited: your shell profile (~/.zshrc and others) and ~/.claude/CLAUDE.md.
EOF
}

# Output helpers.
section() { printf '\n%s\n' "$*"; }
ok()      { printf '[ok]    %s\n' "$*"; }
note()    { printf '        %s\n' "$*"; }
warn()    { printf '[warn]  %s\n' "$*" >&2; }
fail()    { printf '[fail]  %s\n' "$*" >&2; FAILS=$((FAILS + 1)); }
die()     { printf 'setup.sh: %s\n' "$*" >&2; exit 2; }
manual()  { printf '[todo]  (by hand) %s\n' "$*"; }

# A change this script makes. Counts it, and says so in the plan or as it runs.
plan() {
  TODOS=$((TODOS + 1))
  if [ "$APPLY" -eq 1 ]; then
    printf '[apply] %s\n' "$*"
  else
    printf '[todo]  %s\n' "$*"
  fi
}

# Run a command only with --apply.
run() {
  if [ "$APPLY" -eq 1 ]; then
    "$@"
  fi
}

while [ $# -gt 0 ]; do
  case "$1" in
    --apply) APPLY=1 ;;
    --root)
      [ $# -ge 2 ] || die "--root needs a value"
      ROOT="$2"
      shift
      ;;
    --root=*) ROOT="${1#--root=}" ;;
    --link-dir)
      [ $# -ge 2 ] || die "--link-dir needs a value"
      LINK_DIR="$2"
      shift
      ;;
    --link-dir=*) LINK_DIR="${1#--link-dir=}" ;;
    --skip-install) DO_INSTALL=0 ;;
    --skip-claude) DO_CLAUDE=0 ;;
    -h | --help)
      usage
      exit 0
      ;;
    *) die "unknown option: $1 (see --help)" ;;
  esac
  shift
done

case "$(uname -s)" in
  Darwin | Linux) ;;
  *) die "this script is for macOS and Linux. For Windows, follow docs/SETUP.md." ;;
esac

if [ -n "$ROOT" ]; then
  case "$ROOT" in
    /*) ;;
    *) die "--root must be an absolute path, not: $ROOT" ;;
  esac
  case "$ROOT" in
    *"'"*) die "--root must not contain a single quote" ;;
  esac
  while [ "${#ROOT}" -gt 1 ] && [ "${ROOT%/}" != "$ROOT" ]; do
    ROOT="${ROOT%/}"
  done
fi
if [ -n "$LINK_DIR" ]; then
  case "$LINK_DIR" in
    /*) ;;
    *) die "--link-dir must be an absolute path, not: $LINK_DIR" ;;
  esac
fi

REPO="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_BIN="${CARGO_HOME:-$HOME/.cargo}/bin"
CLAUDE_DIR="$HOME/.claude"
SETTINGS="$CLAUDE_DIR/settings.json"
CONFIG="$REPO/.cargo/config.toml"

[ -f "$REPO/Cargo.toml" ] && [ -d "$REPO/tools/cq-top" ] || die "run this from the cq repo: $REPO is not it"

default_root() {
  if [ "$(uname -s)" = Darwin ]; then
    printf '%s\n' "$HOME/Library/Application Support/cq"
  else
    printf '%s\n' "${XDG_DATA_HOME:-$HOME/.local/share}/cq"
  fi
}
EFFECTIVE_ROOT="${CQ_ROOT:-${ROOT:-$(default_root)}}"

# Print the path of a cargo to use. A Homebrew rustup does not put cargo on PATH.
find_cargo() {
  local c
  if command -v cargo >/dev/null 2>&1; then
    command -v cargo
    return 0
  fi
  for c in /opt/homebrew/opt/rustup/bin/cargo /usr/local/opt/rustup/bin/cargo "$CARGO_BIN/cargo"; do
    if [ -x "$c" ]; then
      printf '%s\n' "$c"
      return 0
    fi
  done
  if command -v rustup >/dev/null 2>&1; then
    c="$(cd "$REPO" && rustup which cargo 2>/dev/null || true)"
    if [ -n "$c" ] && [ -x "$c" ]; then
      printf '%s\n' "$c"
      return 0
    fi
  fi
  return 1
}

step_config() {
  section "Queue root"
  if [ -z "$ROOT" ]; then
    note "no --root: the programs use CQ_ROOT if it is set, else the per-user default"
    note "that means: $EFFECTIVE_ROOT"
    return 0
  fi
  local anc="$ROOT"
  while [ ! -d "$anc" ] && [ "$anc" != "/" ]; do
    anc="$(dirname "$anc")"
  done
  if git -C "$anc" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    warn "$ROOT is inside a git work tree. Keep the queue root outside every repo, so git clean or a fresh clone cannot touch it."
  fi
  if [ -n "${CQ_ROOT:-}" ] && [ "$CQ_ROOT" != "$ROOT" ]; then
    warn "CQ_ROOT is set to $CQ_ROOT in this shell. At run time it overrides the root built into the programs."
  fi
  local line="CQ_DEFAULT_ROOT = '$ROOT'"
  if [ -f "$CONFIG" ]; then
    local cur key="^[[:space:]]*CQ_DEFAULT_ROOT[[:space:]]*=[[:space:]]*"
    # TOML allows both quote styles. A double-quoted value is compared as
    # written, so one with backslash escapes is reported, not decoded.
    cur="$(sed -n -e "s/$key'\\(.*\\)'[[:space:]]*\$/\\1/p" \
      -e "s/$key\"\\(.*\\)\"[[:space:]]*\$/\\1/p" "$CONFIG" | head -n 1)"
    if [ "$cur" = "$ROOT" ]; then
      ok ".cargo/config.toml sets CQ_DEFAULT_ROOT to $ROOT"
      return 0
    fi
    CONFIG_OK=0
    if [ -n "$cur" ]; then
      fail ".cargo/config.toml already sets CQ_DEFAULT_ROOT to $cur. Change it by hand if you mean to move the root."
    else
      fail ".cargo/config.toml exists without CQ_DEFAULT_ROOT. Add this under [env] by hand: $line"
    fi
    return 0
  fi
  plan "write .cargo/config.toml with $line"
  if [ "$APPLY" -eq 1 ]; then
    mkdir -p "$(dirname "$CONFIG")"
    printf "[env]\\n%s\\n" "$line" >"$CONFIG"
  fi
  if ! git -C "$REPO" check-ignore -q .cargo/config.toml 2>/dev/null; then
    warn ".cargo/config.toml is not ignored by git in this checkout. Do not commit it."
  fi
}

step_install() {
  section "Install"
  local cargo name bin state
  if ! cargo="$(find_cargo)"; then
    fail "cargo not found. Install Rust with rustup first. With Homebrew, add \$(brew --prefix rustup)/bin to your PATH."
    return 0
  fi
  ok "cargo: $cargo"
  for name in cq cq-top; do
    bin="$CARGO_BIN/$name"
    if [ -x "$bin" ]; then
      state="installed in $CARGO_BIN"
      if [ -n "$ROOT" ]; then
        if grep -aqF -- "$ROOT" "$bin"; then
          state="$state, built with root $ROOT"
        else
          state="$state, NOT built with root $ROOT"
        fi
      fi
    else
      state="not installed"
    fi
    note "$name: $state"
  done
  if pgrep -f 'cq watch' >/dev/null 2>&1; then
    warn "cq watch is running. A watcher keeps the old binary until it restarts: see 'Upgrading while watchers run' in docs/SETUP.md."
  fi
  if [ -n "${CQ_DEFAULT_ROOT:-}" ]; then
    warn "CQ_DEFAULT_ROOT is set in this shell to $CQ_DEFAULT_ROOT. Cargo would use it instead of .cargo/config.toml, so the script removes it for the build. Pass --root to choose the built-in root."
  fi
  plan "cargo install --locked --path .   (cq)"
  plan "cargo install --locked --path tools/cq-top   (cq-top)"
  if [ "$APPLY" -eq 1 ]; then
    # Put cargo's own folder first on PATH: with a Homebrew rustup, cargo needs the
    # rustc beside it and that folder may not be on PATH. Remove CQ_DEFAULT_ROOT
    # from the environment: cargo ignores [env] for a variable that the shell sets.
    (cd "$REPO" && PATH="$(dirname "$cargo"):$PATH" env -u CQ_DEFAULT_ROOT "$cargo" install --locked --path .)
    (cd "$REPO" && PATH="$(dirname "$cargo"):$PATH" env -u CQ_DEFAULT_ROOT "$cargo" install --locked --path tools/cq-top)
    if [ -n "$ROOT" ]; then
      for name in cq cq-top; do
        grep -aqF -- "$ROOT" "$CARGO_BIN/$name" || die "$name was built without the root $ROOT. Check .cargo/config.toml, then run again."
      done
    fi
  fi
}

link_one() {
  local name="$1" src dst target
  src="$CARGO_BIN/$name"
  dst="$LINK_DIR/$name"
  if [ -L "$dst" ]; then
    target="$(readlink "$dst")"
    if [ "$target" = "$src" ]; then
      ok "$dst already links to $src"
    else
      warn "$dst is a link to $target. Leaving it."
    fi
  elif [ -e "$dst" ]; then
    warn "$dst exists and is not a link. Leaving it."
  else
    plan "link $dst -> $src"
    run ln -s "$src" "$dst"
  fi
}

step_link() {
  [ -n "$LINK_DIR" ] || return 0
  section "Links"
  if [ ! -d "$LINK_DIR" ]; then
    fail "--link-dir $LINK_DIR is not a folder"
    return 0
  fi
  if [ ! -w "$LINK_DIR" ]; then
    fail "--link-dir $LINK_DIR is not writable"
    return 0
  fi
  link_one cq
  link_one cq-top
}

step_init() {
  section "Queue folder"
  local root="${ROOT:-$EFFECTIVE_ROOT}"
  if [ -d "$root/inbox" ]; then
    ok "the queue layout exists in $root"
    return 0
  fi
  plan "cq init   (creates the queue layout in $root)"
  if [ "$APPLY" -eq 1 ]; then
    [ -x "$CARGO_BIN/cq" ] || die "cq is not installed in $CARGO_BIN, so cq init cannot run"
    if [ -n "$ROOT" ]; then
      env -u CQ_ROOT "$CARGO_BIN/cq" init
    else
      "$CARGO_BIN/cq" init
    fi
    [ -d "$root/inbox" ] || die "cq init ran but $root/inbox does not exist. Is the root what you expect?"
  fi
}

# jq program: add the permission and the hook, only where they are missing.
MERGE='
  .permissions = ((.permissions // {})
    | .allow = ((.allow // []) | if index($perm) then . else . + [$perm] end))
  | .hooks = ((.hooks // {})
    | .SessionStart = ((.SessionStart // [])
      | if any(.[]?.hooks[]?; ((.command // "") | test("cq[\"'"'"']? session-start")))
        then .
        else . + [{"matcher": "startup|clear|compact|resume",
                   "hooks": [{"type": "command", "command": $cmd, "timeout": 10}]}]
        end))
'

# True when every file the repo ships in skill folder $1 is in $2 with the
# same content. Other files in $2 are not compared and are left alone, so a
# file added there does not make every run copy the skill again.
skill_installed() {
  local f
  [ -d "$2" ] || return 1
  while IFS= read -r f; do
    cmp -s "$1/$f" "$2/$f" || return 1
  done <<EOF
$(cd "$1" && find . -type f)
EOF
}

settings_input() {
  if [ -f "$SETTINGS" ]; then
    cat "$SETTINGS"
  else
    echo '{}'
  fi
}

step_claude() {
  section "Claude Code ($CLAUDE_DIR)"
  local s src dst
  for s in cq-start cq-stop; do
    src="$REPO/skills/$s"
    dst="$CLAUDE_DIR/skills/$s"
    if skill_installed "$src" "$dst"; then
      ok "skill $s is installed"
    else
      plan "copy skill $s to $dst"
      CLAUDE_CHANGED=1
      run mkdir -p "$dst"
      run cp -R "$src/." "$dst/"
    fi
  done

  local cq_cmd="$CARGO_BIN/cq" hook_cmd
  case "$cq_cmd" in
    *" "*) cq_cmd="\"$cq_cmd\"" ;;
  esac
  hook_cmd="$cq_cmd session-start"
  local perm='Bash(cq *)'

  if ! command -v jq >/dev/null 2>&1; then
    manual "install jq and run again, or add to $SETTINGS by hand: permissions.allow \"$perm\", and a SessionStart hook (matcher \"startup|clear|compact|resume\") that runs: $hook_cmd"
  elif [ -f "$SETTINGS" ] && ! jq empty "$SETTINGS" >/dev/null 2>&1; then
    fail "$SETTINGS is not valid JSON. Not touching it."
  else
    local merged old new
    merged="$(settings_input | jq --arg perm "$perm" --arg cmd "$hook_cmd" "$MERGE")"
    old="$(settings_input | jq -S .)"
    new="$(printf '%s\n' "$merged" | jq -S .)"
    if [ "$old" = "$new" ]; then
      ok "settings.json already allows '$perm' and runs cq session-start"
    else
      plan "update $SETTINGS (backup first): allow '$perm'; run '$hook_cmd' at session start"
      note "jq rewrites the file with its own indentation. Your other settings and hooks are kept."
      CLAUDE_CHANGED=1
      if [ "$APPLY" -eq 1 ]; then
        mkdir -p "$CLAUDE_DIR"
        if [ -f "$SETTINGS" ]; then
          cp -p "$SETTINGS" "$SETTINGS.bak-cq-$(date +%Y%m%d%H%M%S)"
        fi
        printf '%s\n' "$merged" | jq . >/dev/null || die "the merged settings are not valid JSON; $SETTINGS was not changed"
        # Write through the file, not over it, so a symlinked settings.json stays a link.
        printf '%s\n' "$merged" | jq . >"$SETTINGS"
      fi
    fi
  fi

  if [ -f "$CLAUDE_DIR/CLAUDE.md" ] && grep -qi 'cq' "$CLAUDE_DIR/CLAUDE.md"; then
    ok "CLAUDE.md mentions cq (contents not checked)"
  else
    manual "add the queue rules to $CLAUDE_DIR/CLAUDE.md: docs/QUEUE-RULES.md section 1, and docs/agents/CLAUDE-SNIPPETS.md sections 1 and 2"
  fi
}

step_check() {
  section "Check"
  local p="/usr/bin:/bin"
  if [ -n "$LINK_DIR" ]; then
    p="$LINK_DIR:$p"
  fi
  if [ ! -x "$CARGO_BIN/cq" ]; then
    note "cq is not installed yet. Check again after --apply."
  elif env -i PATH="$p" cq --version >/dev/null 2>&1; then
    ok "a bare 'cq' runs with PATH=$p"
  else
    note "a bare 'cq' does not run with PATH=$p. An app that does not read your shell profile may have a PATH like that."
    note "Restart the agent app, then run 'command -v cq' in a new session. If it prints nothing,"
    note "run this script again with --link-dir DIR (a folder on that app's PATH), or set PATH in ~/.zprofile."
  fi
  note "Then check that agents write the queue root for real: docs/SETUP.md#check-that-agents-write-the-root-for-real"
}

if [ "$APPLY" -eq 1 ]; then
  printf 'cq setup: applying changes\n'
else
  printf 'cq setup: dry run. Nothing is changed unless you pass --apply.\n'
fi

step_config
if [ "$APPLY" -eq 1 ] && [ "$CONFIG_OK" -eq 0 ]; then
  die "fix the problem above first: the build would not get the queue root you asked for"
fi
if [ "$DO_INSTALL" -eq 1 ]; then
  step_install
fi
step_link
step_init
if [ "$DO_CLAUDE" -eq 1 ]; then
  step_claude
fi
step_check

section "Summary"
if [ "$FAILS" -gt 0 ]; then
  printf '%s problem(s) above need fixing first.\n' "$FAILS"
elif [ "$APPLY" -eq 1 ]; then
  printf 'Done.\n'
  if [ "$CLAUDE_CHANGED" -eq 1 ]; then
    printf 'Restart the Claude app so it reads the new settings and skills.\n'
  fi
elif [ "$TODOS" -gt 0 ]; then
  printf '%s change(s) planned. Nothing was changed. Run again with --apply to make them.\n' "$TODOS"
else
  printf 'Nothing to do.\n'
fi
if [ "$FAILS" -gt 0 ]; then
  exit 1
fi
