#!/bin/sh
# herdr-update: install the Herdr TUI viewer and bridge helper on macOS or Linux.
#
# Usage: herdr-update [--tag TAG] [--dry-run] [--no-restart] [--install-self]
#
# Without --tag, use the newest herdr-hc-* release. --dry-run verifies the
# download without installing, --no-restart leaves running servers alone, and
# --install-self also installs this updater into ~/.local/bin.
set -eu

# Servers started over non-interactive SSH still need to find hc.
PATH="$HOME/.local/bin:$PATH"
export PATH
REPO=${HERDR_UPDATE_REPO:-king0980692/herdr-tui}
INSTALL_SELF_DIR=${HERDR_UPDATE_SELF_DIR:-$HOME/.local/bin}
TAG=""
RESTART=1
DRY=0
INSTALL_SELF=${HERDR_UPDATE_INSTALL:-0}

usage() {
    sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
    exit "${1:-0}"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --tag) [ $# -ge 2 ] || usage 2; TAG=$2; shift 2 ;;
        --tag=*) TAG=${1#*=}; shift ;;
        --no-restart) RESTART=0; shift ;;
        --dry-run) DRY=1; shift ;;
        --install-self) INSTALL_SELF=1; shift ;;
        -h|--help) usage 0 ;;
        *) printf 'herdr-update: unknown option %s\n' "$1" >&2; usage 2 ;;
    esac
done

say() { printf 'herdr-update: %s\n' "$*"; }
die() { printf 'herdr-update: %s\n' "$*" >&2; exit 1; }

# Inside a pane, these overrides would route commands to the invoking session.
app() {
    exec env -u HERDR_SOCKET_PATH -u HERDR_CLIENT_SOCKET_PATH -u HERDR_STATE_DIR \
        -u HERDR_SESSION -u HERDR_PANE_ID -u HERDR_WORKSPACE_ID -u HERDR_TAB_ID \
        -u HERDR_ENV -u HC_TERMINAL_SOCKET -u HC_TERMINAL_ID -u HC_SCOPE \
        -u HERDR_HC_SHARED_CORE -u HERDR_HC_SHARED_REGISTRY_CORE -u HERDR_HC_SOURCE_PROFILE "$@"
}

case "$(uname -s)" in
    Linux) platform=linux ;;
    Darwin) platform=macos ;;
    *) die 'supports macOS and Linux' ;;
esac
case "$(uname -m)" in
    x86_64|amd64) machine=x86_64 ;;
    aarch64|arm64) machine=aarch64 ;;
    *) die 'unsupported architecture' ;;
esac

checksum() {
    awk -v asset="$1" '$2 == asset || $2 == "*" asset { print tolower($1); exit }' "$tmp/SHA256SUMS"
}

if [ -z "$TAG" ]; then
    release_json=$(curl -fsSL "https://api.github.com/repos/$REPO/releases?per_page=30")
    TAG=$(printf '%s' "$release_json" | sed -n 's/.*"tag_name": *"\(herdr-hc-[^"]*\)".*/\1/p' | head -n 1)
    [ -n "$TAG" ] || die "could not find a herdr-hc-* release for $REPO"
fi

url="https://github.com/$REPO/releases/download/$TAG"
say "release $TAG ($platform-$machine)"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' INT TERM
curl -fsSL -o "$tmp/SHA256SUMS" "$url/SHA256SUMS"
asset="herdr-tui-$platform-$machine"
expected=$(checksum "$asset")
if [ -z "$expected" ]; then
    # Historical releases keep their original asset names.
    asset="herdr-native-$platform-$machine"
    expected=$(checksum "$asset")
fi
[ -n "$expected" ] || die "no checksum for $platform-$machine in $TAG"
curl -fsSL -o "$tmp/herdr-tui" "$url/$asset"
if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$tmp/herdr-tui" | awk '{print tolower($1)}')
else
    actual=$(shasum -a 256 "$tmp/herdr-tui" | awk '{print tolower($1)}')
fi
[ "$expected" = "$actual" ] || die "$asset does not match SHA256SUMS"
say "verified $actual"

# Git Graph (git-graph-tui) for the files dock, when the release carries it.
ggt_asset="ggt-$platform-$machine"
ggt_expected=$(checksum "$ggt_asset")
ggt_ok=0
if [ -n "$ggt_expected" ] && curl -fsSL -o "$tmp/ggt" "$url/$ggt_asset"; then
    if command -v sha256sum >/dev/null 2>&1; then
        ggt_actual=$(sha256sum "$tmp/ggt" | awk '{print tolower($1)}')
    else
        ggt_actual=$(shasum -a 256 "$tmp/ggt" | awk '{print tolower($1)}')
    fi
    [ "$ggt_expected" = "$ggt_actual" ] || die "$ggt_asset does not match SHA256SUMS"
    ggt_ok=1
    say "verified $ggt_asset"
elif [ -n "$ggt_expected" ]; then
    say "could not download $ggt_asset; Git Graph not updated"
fi

bin="$HOME/.local/bin"
viewer="$bin/herdr-tui"
# Keep the install root used by existing bridge sockets, plugins and viewers.
base="$HOME/.local/share/herdr-native/bin"
if [ "$DRY" = 1 ]; then
    say "would install $viewer and $base/herdr-tui"
    [ "$ggt_ok" = 0 ] || say "would install $bin/ggt and $base/ggt"
    say 'dry run; nothing changed'
    exit 0
fi

install_binary() {
    target=$1
    src=${2:-$tmp/herdr-tui}
    [ ! -d "$target" ] || die "$target is a directory"
    mkdir -p "$(dirname "$target")"
    staged=$(mktemp "$target.XXXXXXXX")
    if [ -f "$target" ] && [ ! -e "$target.before-$TAG" ] && ! cmp -s "$target" "$src"; then
        cp -p "$target" "$target.before-$TAG"
    fi
    install -m 0755 "$src" "$staged"
    mv -f "$staged" "$target"
    say "installed $target"
}

install_binary "$viewer"
install_binary "$base/herdr-tui"
# The files dock looks for ggt beside the herdr-tui that runs it.
if [ "$ggt_ok" = 1 ]; then
    install_binary "$bin/ggt" "$tmp/ggt"
    install_binary "$base/ggt" "$tmp/ggt"
fi
# Existing integrations can still invoke the old executable name.
ln -sfn herdr-tui "$base/herdr-native"
if [ -e "$bin/herdr-native" ] || [ -L "$bin/herdr-native" ]; then
    ln -sfn herdr-tui "$bin/herdr-native"
fi
if [ "$(readlink "$bin/herdr" 2>/dev/null || true)" = herdr-native ]; then
    ln -sfn herdr-tui "$bin/herdr"
fi
printf '%s %s %s\n' "$TAG" "$asset" "$actual" > "$tmp/verified-asset"
mv -f "$tmp/verified-asset" "$base/.verified-asset"
printf '%s' "$TAG" > "$base/.release"
if curl -fsSL -o "$tmp/build-info" "$url/$asset.BUILD_INFO.txt" 2>/dev/null; then
    release_time=$(sed -n 's/^commit_time=\([0-9][0-9]*\)$/\1/p' "$tmp/build-info" | head -n 1)
else
    release_time=""
fi
printf '%s' "${release_time:-0}" > "$base/.release-time"

if [ "$INSTALL_SELF" = 1 ]; then
    mkdir -p "$INSTALL_SELF_DIR"
    target="$INSTALL_SELF_DIR/herdr-update"
    if [ ! -f "$0" ]; then
        curl -fsSL -o "$tmp/update.sh" "https://raw.githubusercontent.com/$REPO/master/scripts/update.sh"
    else
        cp "$0" "$tmp/update.sh"
    fi
    install -m 0755 "$tmp/update.sh" "$target"
    say "installed $target"
fi

if [ "$RESTART" = 0 ]; then
    say 'installation complete; restart skipped'
    exit 0
fi

sessions=$(app "$viewer" session list)
printf '%s\n' "$sessions" | awk '$2 == "running" { print $1 }' | while IFS= read -r name; do
    (app "$viewer" session stop "$name") >/dev/null
done
# Keep the presentation server outside the finishing one-shot service's
# process group. nohup alone only ignores SIGHUP, not launchd cleanup.
if command -v python3 >/dev/null 2>&1; then
    (app python3 -I -c 'import subprocess, sys
subprocess.Popen([sys.argv[1], "server"], start_new_session=True,
                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)' "$viewer")
else
    (app nohup "$viewer" server) </dev/null >/dev/null 2>&1 &
fi
say 'restarted the local server; relaunch herdr-tui'
