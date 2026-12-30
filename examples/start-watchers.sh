#!/usr/bin/env bash
# Starts the Codex and Antigravity CLI cq watchers listed in a JSON config, in this terminal.
#
# - Each watcher starts with --takeover, so it replaces an older watcher of the same name.
# - Each output line starts with the watcher's name: [NAME] ...
# - A watcher that exits is not restarted, because a restart loop with --takeover would fight
#   another watcher of that name. Run this script again instead.
# - Press Ctrl+C (or close the terminal) to stop every watcher.
# - Check a watcher from anywhere with: cq status --as NAME
#
# Config: --config PATH (or -c PATH), else $CQ_WATCHERS, else watchers.json in the queue root
# ($CQ_ROOT, else the per-user default). A root set at build time with CQ_DEFAULT_ROOT
# is not known here: use --config or CQ_WATCHERS with such a build.
# See examples/watchers.example.json and docs/WATCHERS.md.

set -euo pipefail

CONFIG=""

usage() {
    cat <<'EOF'
Usage: start-watchers.sh [--config PATH]

Starts every enabled watcher in watchers.json (v1 schema) with --takeover.
  -c, --config PATH   Path to watchers.json (default: $CQ_WATCHERS, else
                      watchers.json in $CQ_ROOT or the per-user default root)
  -h, --help          Show this help
EOF
}

die() {
    printf 'start-watchers: %s\n' "$1" >&2
    exit 1
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        -c|--config)
            [ "$#" -ge 2 ] || die "--config needs a path"
            CONFIG="$2"
            shift 2
            ;;
        --config=*)
            CONFIG="${1#*=}"
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown option: $1 (use --help)"
            ;;
    esac
done

default_queue_root() {
    if [ -n "${CQ_ROOT:-}" ]; then
        printf '%s\n' "$CQ_ROOT"
        return
    fi
    case "$(uname -s)" in
        Darwin)
            printf '%s/Library/Application Support/cq\n' "$HOME"
            ;;
        *)
            printf '%s/cq\n' "${XDG_DATA_HOME:-$HOME/.local/share}"
            ;;
    esac
}

if [ -z "$CONFIG" ]; then
    CONFIG="${CQ_WATCHERS:-}"
fi
if [ -z "$CONFIG" ]; then
    CONFIG="$(default_queue_root)/watchers.json"
fi
if [ ! -f "$CONFIG" ]; then
    die "config file not found: $CONFIG"
fi

# Parse and validate v1 watchers.json, emitting tab-separated records:
#   CQ\t<cq>
#   WATCHER\t<name>
#   ARG\t<arg>
#   END
parse_config_jxa() {
    /usr/bin/osascript -l JavaScript - "$1" <<'JXA'
ObjC.import('Foundation');

function fail(msg) {
    throw new Error(msg);
}

function isNonEmptyLine(v) {
    return typeof v === 'string' && v.trim().length > 0 && !/[\r\n]/.test(v);
}

function run(argv) {
    var path = argv[0];
    var err = Ref();
    var text = $.NSString.stringWithContentsOfFileEncodingError(path, $.NSUTF8StringEncoding, err);
    if (!text || text.isNil()) {
        fail('cannot read config file: ' + path);
    }
    var cfg;
    try {
        cfg = JSON.parse(ObjC.unwrap(text));
    } catch (e) {
        fail('config file is not valid JSON: ' + path + ' (' + e.message + ')');
    }
    if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) {
        fail('the config must be a JSON object: ' + path);
    }
    var cq = 'cq';
    if (cfg.cq !== undefined && cfg.cq !== null) {
        if (!isNonEmptyLine(cfg.cq)) {
            fail('"cq" must be a non-empty single-line string, or left out');
        }
        cq = cfg.cq;
    }
    if (!Array.isArray(cfg.watchers)) {
        fail('"watchers" must be a list in ' + path);
    }
    var allowed = {
        name: 1, mode: 1, id: 1, prompt: 1, bin: 1,
        enabled: 1, broker: 1, allow_from: 1, exchange: 1, sandbox_sid: 1
    };
    var seen = {};
    var lines = ['CQ\t' + cq];
    var enabledCount = 0;

    for (var i = 0; i < cfg.watchers.length; i++) {
        var w = cfg.watchers[i];
        var label = (w && typeof w === 'object' && typeof w.name === 'string' && w.name)
            ? "watcher '" + w.name + "'"
            : 'watcher #' + (i + 1);
        if (!w || typeof w !== 'object' || Array.isArray(w)) {
            fail('each entry in "watchers" must be an object');
        }
        var keys = Object.keys(w);
        var unknown = [];
        for (var k = 0; k < keys.length; k++) {
            if (!allowed[keys[k]]) unknown.push(keys[k]);
        }
        if (unknown.length > 0) {
            fail(label + ': unknown field(s): ' + unknown.join(', '));
        }
        if (!isNonEmptyLine(w.name)) {
            fail(label + ': "name" must be a non-empty string');
        }
        if (w.mode !== 'codex' && w.mode !== 'agy') {
            fail(label + ': "mode" must be "codex" or "agy"');
        }
        if (!isNonEmptyLine(w.id)) {
            fail(label + ': "id" must be the thread or conversation ID');
        }
        if (w.prompt !== undefined && w.prompt !== null && !isNonEmptyLine(w.prompt)) {
            fail(label + ': "prompt" must be a non-empty single-line string, or left out');
        }
        if (w.bin !== undefined && w.bin !== null && !isNonEmptyLine(w.bin)) {
            fail(label + ': "bin" must be the path to codex or agy, or left out');
        }
        if (w.enabled !== undefined && w.enabled !== null && typeof w.enabled !== 'boolean') {
            fail(label + ': "enabled" must be true or false');
        }
        if (w.broker !== undefined && w.broker !== null && typeof w.broker !== 'boolean') {
            fail(label + ': "broker" must be true or false');
        }
        var broker = w.broker === true;
        if (broker && w.mode !== 'agy') {
            fail(label + ': "broker" is for "agy" watchers only');
        }
        if (!broker && (w.allow_from !== undefined && w.allow_from !== null
            || w.exchange !== undefined && w.exchange !== null
            || w.sandbox_sid !== undefined && w.sandbox_sid !== null)) {
            fail(label + ': "allow_from", "exchange" and "sandbox_sid" need "broker": true');
        }
        if (broker) {
            if (!Array.isArray(w.allow_from) || w.allow_from.length === 0) {
                fail(label + ': "allow_from" must be a non-empty list of names');
            }
            for (var j = 0; j < w.allow_from.length; j++) {
                if (!isNonEmptyLine(w.allow_from[j])) {
                    fail(label + ': "allow_from" must be a non-empty list of names');
                }
            }
            if (w.exchange !== undefined && w.exchange !== null) {
                if (!isNonEmptyLine(w.exchange) || w.exchange.charAt(0) !== '/') {
                    fail(label + ': "exchange" must be an absolute path, or left out');
                }
            }
            if (w.sandbox_sid !== undefined && w.sandbox_sid !== null) {
                fail(label + ': "sandbox_sid" is Windows only');
            }
        }
        if (w.enabled === false) {
            continue;
        }
        if (seen[w.name]) {
            fail(label + ': the name is used twice; two watchers with --takeover would fight');
        }
        seen[w.name] = true;
        enabledCount++;

        lines.push('WATCHER\t' + w.name);
        lines.push('ARG\t--to-' + w.mode);
        lines.push('ARG\t' + w.id);
        if (w.prompt) {
            lines.push('ARG\t--' + w.mode + '-prompt');
            lines.push('ARG\t' + w.prompt);
        }
        if (w.bin) {
            lines.push('ARG\t--' + w.mode + '-bin');
            lines.push('ARG\t' + w.bin);
        }
        if (broker) {
            lines.push('ARG\t--agy-broker');
            for (var m = 0; m < w.allow_from.length; m++) {
                lines.push('ARG\t--agy-allow-from');
                lines.push('ARG\t' + w.allow_from[m]);
            }
            if (w.exchange) {
                lines.push('ARG\t--agy-exchange');
                lines.push('ARG\t' + w.exchange);
            }
        }
        lines.push('END');
    }

    if (enabledCount === 0) {
        fail('no enabled watchers in ' + path);
    }
    return lines.join('\n');
}
JXA
}

parse_config_python() {
    python3 - "$1" <<'PY'
import json
import sys

def fail(msg):
    sys.stderr.write(f"start-watchers: {msg}\n")
    sys.exit(1)

def is_non_empty_line(v):
    return isinstance(v, str) and len(v.strip()) > 0 and "\n" not in v and "\r" not in v

path = sys.argv[1]
try:
    with open(path, "r", encoding="utf-8") as f:
        cfg = json.load(f)
except Exception as e:
    fail(f"config file is not valid JSON: {path} ({e})")

if not isinstance(cfg, dict):
    fail(f"the config must be a JSON object: {path}")

cq = "cq"
if cfg.get("cq") is not None:
    if not is_non_empty_line(cfg["cq"]):
        fail('"cq" must be a non-empty single-line string, or left out')
    cq = cfg["cq"]

watchers = cfg.get("watchers")
if not isinstance(watchers, list):
    fail(f'"watchers" must be a list in {path}')

allowed = {
    "name", "mode", "id", "prompt", "bin",
    "enabled", "broker", "allow_from", "exchange", "sandbox_sid",
}
seen = set()
lines = [f"CQ\t{cq}"]
enabled_count = 0

for i, w in enumerate(watchers, 1):
    label = f"watcher '{w['name']}'" if isinstance(w, dict) and isinstance(w.get("name"), str) and w["name"] else f"watcher #{i}"
    if not isinstance(w, dict):
        fail('each entry in "watchers" must be an object')
    unknown = sorted(k for k in w if k not in allowed)
    if unknown:
        fail(f"{label}: unknown field(s): {', '.join(unknown)}")
    if not is_non_empty_line(w.get("name")):
        fail(f'{label}: "name" must be a non-empty string')
    if w.get("mode") not in ("codex", "agy"):
        fail(f'{label}: "mode" must be "codex" or "agy"')
    if not is_non_empty_line(w.get("id")):
        fail(f'{label}: "id" must be the thread or conversation ID')
    if w.get("prompt") is not None and not is_non_empty_line(w["prompt"]):
        fail(f'{label}: "prompt" must be a non-empty single-line string, or left out')
    if w.get("bin") is not None and not is_non_empty_line(w["bin"]):
        fail(f'{label}: "bin" must be the path to codex or agy, or left out')
    if w.get("enabled") is not None and not isinstance(w["enabled"], bool):
        fail(f'{label}: "enabled" must be true or false')
    if w.get("broker") is not None and not isinstance(w["broker"], bool):
        fail(f'{label}: "broker" must be true or false')
    broker = w.get("broker") is True
    if broker and w["mode"] != "agy":
        fail(f'{label}: "broker" is for "agy" watchers only')
    if not broker and any(w.get(k) is not None for k in ("allow_from", "exchange", "sandbox_sid")):
        fail(f'{label}: "allow_from", "exchange" and "sandbox_sid" need "broker": true')
    if broker:
        af = w.get("allow_from")
        if not isinstance(af, list) or len(af) == 0 or not all(is_non_empty_line(n) for n in af):
            fail(f'{label}: "allow_from" must be a non-empty list of names')
        ex = w.get("exchange")
        if ex is not None and (not is_non_empty_line(ex) or not ex.startswith("/")):
            fail(f'{label}: "exchange" must be an absolute path, or left out')
        if w.get("sandbox_sid") is not None:
            fail(f'{label}: "sandbox_sid" is Windows only')
    if w.get("enabled") is False:
        continue
    if w["name"] in seen:
        fail(f"{label}: the name is used twice; two watchers with --takeover would fight")
    seen.add(w["name"])
    enabled_count += 1

    mode = w["mode"]
    lines.append(f"WATCHER\t{w['name']}")
    lines.append(f"ARG\t--to-{mode}")
    lines.append(f"ARG\t{w['id']}")
    if w.get("prompt"):
        lines.append(f"ARG\t--{mode}-prompt")
        lines.append(f"ARG\t{w['prompt']}")
    if w.get("bin"):
        lines.append(f"ARG\t--{mode}-bin")
        lines.append(f"ARG\t{w['bin']}")
    if broker:
        lines.append("ARG\t--agy-broker")
        for n in w["allow_from"]:
            lines.append("ARG\t--agy-allow-from")
            lines.append(f"ARG\t{n}")
        if w.get("exchange"):
            lines.append("ARG\t--agy-exchange")
            lines.append(f"ARG\t{w['exchange']}")
    lines.append("END")

if enabled_count == 0:
    fail(f"no enabled watchers in {path}")

print("\n".join(lines))
PY
}

if [ "$(uname -s)" = "Darwin" ] && [ -x /usr/bin/osascript ]; then
    PARSED="$(parse_config_jxa "$CONFIG")" || exit 1
elif command -v python3 >/dev/null 2>&1; then
    PARSED="$(parse_config_python "$CONFIG")" || exit 1
else
    die "need osascript (macOS) or python3 to read $CONFIG"
fi

CQ_RAW=""
WATCHER_NAMES=()
WATCHER_ARG_STARTS=()
WATCHER_ARG_COUNTS=()
ALL_ARGS=()

CUR_NAME=""
CUR_START=0
CUR_COUNT=0

while IFS=$'\t' read -r tag val; do
    case "$tag" in
        CQ)
            CQ_RAW="$val"
            ;;
        WATCHER)
            CUR_NAME="$val"
            CUR_START="${#ALL_ARGS[@]}"
            CUR_COUNT=0
            ;;
        ARG)
            ALL_ARGS+=("$val")
            CUR_COUNT=$((CUR_COUNT + 1))
            ;;
        END)
            WATCHER_NAMES+=("$CUR_NAME")
            WATCHER_ARG_STARTS+=("$CUR_START")
            WATCHER_ARG_COUNTS+=("$CUR_COUNT")
            ;;
    esac
done <<< "$PARSED"

# Resolve the cq executable.
if [[ "$CQ_RAW" == */* ]]; then
    [ -x "$CQ_RAW" ] || die "cq executable not found or not executable: $CQ_RAW (set \"cq\" in the config to its full path)"
    CQ="$CQ_RAW"
else
    CQ="$(command -v "$CQ_RAW" 2>/dev/null || true)"
    [ -n "$CQ" ] && [ -x "$CQ" ] || die "cq executable not found: $CQ_RAW (set \"cq\" in the config to its full path)"
fi

# Say which cq the watchers run. A failed --version warns and still starts them.
VER_LINE=""
if VER_OUT="$("$CQ" --version 2>/dev/null)"; then
    VER_LINE="$(printf '%s\n' "$VER_OUT" | head -n 1)"
fi
if [[ "$VER_LINE" =~ ^cq\ [^[:space:]]+$ ]]; then
    printf 'Starting watchers with %s (%s)\n' "$VER_LINE" "$CQ"
else
    printf 'start-watchers: warning: could not read the version of %s (cq --version failed)\n' "$CQ" >&2
fi

PIDS=()

cleanup() {
    local pid
    for pid in "${PIDS[@]:-}"; do
        if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
            kill "$pid" 2>/dev/null || true
        fi
    done
    wait 2>/dev/null || true
}
trap cleanup INT TERM HUP EXIT

run_one_watcher() {
    local name="$1"
    shift
    local rc=0
    local fifo
    fifo="$(mktemp -u "${TMPDIR:-/tmp}/cq-watcher.XXXXXX")"
    mkfifo "$fifo"
    (
        while IFS= read -r line; do
            printf '[%s] %s\n' "$name" "$line"
        done < "$fifo"
    ) &
    local logger_pid=$!
    "$CQ" watch --as "$name" "$@" --takeover >"$fifo" 2>&1 || rc=$?
    wait "$logger_pid" 2>/dev/null || true
    rm -f "$fifo"
    printf '[%s] exited with code %d\n' "$name" "$rc"
}

COUNT="${#WATCHER_NAMES[@]}"
for ((idx = 0; idx < COUNT; idx++)); do
    name="${WATCHER_NAMES[$idx]}"
    start="${WATCHER_ARG_STARTS[$idx]}"
    len="${WATCHER_ARG_COUNTS[$idx]}"
    wargs=()
    for ((j = 0; j < len; j++)); do
        wargs+=("${ALL_ARGS[$((start + j))]}")
    done
    run_one_watcher "$name" "${wargs[@]}" &
    PIDS+=("$!")
done

printf 'Started %d watcher(s). Press Ctrl+C to stop them.\n' "$COUNT"

for pid in "${PIDS[@]}"; do
    wait "$pid" || true
done
PIDS=()
printf 'All watchers have exited. Run this script again to start them.\n'
