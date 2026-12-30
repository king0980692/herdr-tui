#!/usr/bin/env python3
"""Reconcile published Herdr and selected dotfiles/harness components on one host."""
import argparse
import ast
import datetime as dt
import json
import hashlib
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import tarfile
import time
import platform
import plistlib
import urllib.error
import urllib.request
if os.name == 'posix':
    import fcntl

HOME = Path.home()
BIN = HOME / '.local/bin'
CONFIG = Path(os.environ.get('XDG_CONFIG_HOME') or HOME / '.config')
STATE = Path(os.environ.get('XDG_STATE_HOME') or HOME / '.local/state') / 'herdr-stack'
DOTFILES = 'king0980692/dotfile'
RELEASES = 'https://api.github.com/repos/king0980692/herdr-tui/releases?per_page=30'
GIT_ENV = {'GIT_TERMINAL_PROMPT': '0', 'GIT_SSH_COMMAND': 'ssh -o BatchMode=yes -o ConnectTimeout=8', 'GIT_OPTIONAL_LOCKS': '0'}
DEFAULT_PINS = {"mise": "2026.12.3", "pi": "1.8.0", "codex": "0.174.0", "claude": "2.1.337", "pi-bolt": "1.4.0"}
FILES = {
    'agents/pi/extensions/claude-style-status.ts': '.pi/agent/extensions/claude-style-status.ts',
    'agents/pi/extensions/background-task-ui.ts': '.pi/agent/extensions/background-task-ui.ts',
    'agents/claude/statusline-command.sh': '.claude/statusline-command.sh',
}
HERDR_ENV = ('HERDR_ENV', 'HERDR_STATE_DIR', 'HERDR_SOCKET_PATH', 'HERDR_CLIENT_SOCKET_PATH', 'HERDR_SESSION', 'HERDR_CONFIG_PATH', 'HC_SOCKET', 'HC_SESSION', 'HC_TERMINAL_ID', 'HC_TERMINAL_SOCKET', 'HC_SCOPE', 'HERDR_HC_SHARED_CORE', 'HERDR_HC_SHARED_REGISTRY_CORE', 'HERDR_HC_SOURCE_PROFILE')
ENV = {k: v for k, v in os.environ.items() if k not in HERDR_ENV}
ENV['PATH'] = os.pathsep.join([str(BIN), str(HOME / '.local/share/mise/shims'), '/opt/homebrew/bin', '/usr/local/bin', '/usr/bin', '/bin', '/usr/sbin', '/sbin', ENV.get('PATH', '')])


class Held(Exception):
    """An existing installation or local change requires human attention."""


def run(*argv, timeout=45, cwd=HOME, env=None, ok=(0,)):
    p = subprocess.run([str(a) for a in argv], cwd=cwd, env={**ENV, **(env or {})}, stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout)
    if p.returncode not in ok:
        # Do not copy installer or configuration output (which may have secrets) into service logs.
        raise Held(f'{Path(argv[0]).name} {argv[1] if len(argv) > 1 else ""}: exit {p.returncode}')
    return p.stdout


def git(*args, **kwargs):
    return run('git', '-C', CONFIG, *args, env=GIT_ENV, **kwargs)


def publish(path, data, mode=0o600):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd, name = tempfile.mkstemp(dir=path.parent, prefix='.' + path.name + '.')
    try:
        with os.fdopen(fd, 'wb') as f:
            os.fchmod(f.fileno(), mode)
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.replace(name, path)
    finally:
        if os.path.exists(name):
            os.unlink(name)


def version(text):
    m = re.search(r'\b\d+\.\d+\.\d+\b', text)
    return tuple(map(int, m.group().split('.'))) if m else ()


def fetch_json(url):
    with urllib.request.urlopen(urllib.request.Request(url, headers={'User-Agent': 'herdr-stack-sync', 'Accept': 'application/vnd.github+json'}), timeout=12) as f:
        return json.load(f)


def top_release(releases):
    for item in sorted(releases, key=lambda it: it.get('published_at') or '', reverse=True):
        if item.get('draft') is False and re.fullmatch(r'herdr-hc-\d{8}-[a-f0-9]{8}', item['tag_name']):
            if {'SHA256SUMS', 'herdr-tui-macos-aarch64', 'herdr-tui-linux-x86_64', 'herdr-tui-linux-aarch64'} <= {a['name'] for a in item['assets']}:
                return item
    raise Held('no published Herdr TUI release with verified-platform assets')


def release_pins(release):
    asset = next((a for a in release['assets'] if a['name'] == 'stack-versions.json'), None)
    if asset is None:
        return DEFAULT_PINS
    release_tag = release['tag_name']
    url = f'https://github.com/king0980692/herdr-tui/releases/download/{release_tag}/stack-versions.json'
    with urllib.request.urlopen(url, timeout=12) as f:
        payload = f.read(16385)
    if len(payload) > 16384 or asset.get('digest') != 'sha256:' + hashlib.sha256(payload).hexdigest():
        raise Held('stack version manifest checksum failed')
    data = json.loads(payload)
    if set(data) != set(DEFAULT_PINS) or any(not isinstance(v, str) or not re.fullmatch(r'\d+\.\d+\.\d+', v) for v in data.values()):
        raise Held('invalid version manifest')
    return data


TRACKED = ('pi', 'pi-bolt', 'claude')
DEFAULT_TRACKS = {name: 'latest' for name in TRACKED}
# How long a resolved upstream version is trusted before asking again. Each
# host asks for itself, and unauthenticated GitHub allows 60 calls an hour.
UPSTREAM_TTL = 3 * 3600


def release_tracks(release):
    """What each tracked harness follows: 'latest' or a frozen X.Y.Z.

    A separate asset from stack-versions.json, whose strict format older
    reconcilers still validate before they can replace themselves."""
    asset = next((a for a in release['assets'] if a['name'] == 'stack-tracks.json'), None)
    if asset is None:
        return {}  # An older release: the pins stay minimums only.
    url = f"https://github.com/king0980692/herdr-tui/releases/download/{release['tag_name']}/stack-tracks.json"
    with urllib.request.urlopen(url, timeout=12) as f:
        payload = f.read(16385)
    if len(payload) > 16384 or asset.get('digest') != 'sha256:' + hashlib.sha256(payload).hexdigest():
        raise Held('stack track manifest checksum failed')
    return validate_tracks(json.loads(payload))


def validate_tracks(data):
    if not isinstance(data, dict) or not set(data) <= set(TRACKED) or any(
        not isinstance(v, str) or not (v == 'latest' or re.fullmatch(r'\d+\.\d+\.\d+', v)) for v in data.values()
    ):
        raise Held('invalid track manifest')
    return data


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def latest_pi():
    return run(BIN / 'mise', '-C', HOME, 'latest', 'pi', timeout=60).decode(errors='replace')


def latest_bolt():
    # The releases/latest redirect names the tag without spending GitHub API quota.
    request = urllib.request.Request('https://github.com/opensec-git/Pi-Bolt/releases/latest', method='HEAD', headers={'User-Agent': 'herdr-stack-sync'})
    try:
        with urllib.request.build_opener(_NoRedirect).open(request, timeout=12) as response:
            location = response.headers.get('Location') or ''
    except urllib.error.HTTPError as error:
        location = error.headers.get('Location') or ''
    found = re.search(r'/releases/tag/(?:pi-)?bolt-v(\d+\.\d+\.\d+)$', location)
    if not found:
        raise Held(f'Pi-Bolt latest release names no pi-bolt-v or bolt-v tag: {location or "no redirect"}')
    return found.group(1)


def bolt_tags(target):
    """Pi-Bolt's release tags for a version, likeliest first: upstream
    renamed bolt-vX.Y.Z to pi-bolt-vX.Y.Z from 1.5.1 on."""
    new, old = f'pi-bolt-v{target}', f'bolt-v{target}'
    return [new, old] if version(target) >= (1, 5, 1) else [old, new]


def latest_claude():
    tags = fetch_json('https://registry.npmjs.org/-/package/@anthropic-ai/claude-code/dist-tags')
    return tags.get('latest') or ''


LATEST = {'pi': latest_pi, 'pi-bolt': latest_bolt, 'claude': latest_claude}


def upstream_latest(name, now=None):
    return upstream_answer(name, now)[0]


def upstream_answer(name, now=None):
    """The newest upstream version of `name`, cached for UPSTREAM_TTL, and
    None or why it is stale. When upstream cannot be asked, the last answer
    stands with the reason; with none, it is held."""
    now = time.time() if now is None else now
    path = STATE / 'upstream.json'
    try:
        cache = json.loads(path.read_text())
        cache = cache if isinstance(cache, dict) else {}
    except (OSError, ValueError):
        cache = {}
    entry = cache.get(name) if isinstance(cache.get(name), dict) else {}
    cached = entry.get('version') if isinstance(entry.get('version'), str) and version(entry['version']) else None
    if cached and 0 <= now - float(entry.get('at') or 0) < UPSTREAM_TTL:
        return cached, None
    problem = 'upstream answered no version'
    try:
        found = version(LATEST[name]())
    except (Held, OSError, ValueError, KeyError, subprocess.TimeoutExpired) as error:
        found = ()
        problem = str(error) if isinstance(error, Held) else f'{type(error).__name__}: {error}'
    if not found:
        if cached:
            return cached, problem
        raise Held(f'latest {name} unknown upstream ({problem}); nothing changed')
    resolved = '.'.join(map(str, found))
    cache[name] = {'version': resolved, 'at': now}
    publish(path, (json.dumps(cache, indent=2) + '\n').encode())
    return resolved, None


def track_target(name, pins, tracks):
    return track_answer(name, pins, tracks)[0]


def track_answer(name, pins, tracks):
    """The version `name` is brought up to, and None or why upstream's
    answer behind it is stale: a frozen one as given, the newest upstream
    (never below the release's minimum) for 'latest', and the minimum alone
    when the release names no track."""
    track = tracks.get(name)
    if track is None:
        return pins[name], None
    if track != 'latest':
        return track, None
    latest, stale = upstream_answer(name)
    return max(latest, pins[name], key=version), stale


def update_tracked(name, pins, tracks, update):
    """Bring a tracked harness up to its target. A 'latest' target taken from
    a cached answer upstream no longer confirms is held as stale, never ok,
    even when the update itself went through."""
    target, stale = track_answer(name, pins, tracks)
    detail = f'{update(target)} (target {target}, {tracks.get(name, "minimum")})'
    if stale:
        raise Held(f'{detail}; stale: latest unresolved upstream ({stale}), kept the cached answer')
    return detail


def asset_digest(release, name):
    asset = next((a for a in release['assets'] if a['name'] == name), None)
    digest = (asset or {}).get('digest') or ''
    if not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
        raise Held(f'no SHA256 digest for {name}')
    return digest.split(':', 1)[1]


def host_asset():
    os_name = {'Darwin': 'macos', 'Linux': 'linux'}.get(platform.system())
    arch = {'arm64': 'aarch64', 'aarch64': 'aarch64', 'x86_64': 'x86_64', 'amd64': 'x86_64'}.get(platform.machine())
    if os_name is None or arch is None:
        raise Held('Herdr automatic updates support macOS and Linux on x86-64 or arm64')
    return f'herdr-tui-{os_name}-{arch}'


def verified_binary(path, expected):
    if not path.is_file() or not os.access(path, os.X_OK):
        return False
    with path.open('rb') as f:
        digest = hashlib.sha256()
        for block in iter(lambda: f.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest() == expected


def healthy_herdr(viewer, release_tag=None):
    try:
        status = json.loads(run(viewer, 'status', 'server', '--json', timeout=5))
        if not status.get('running') or status.get('compatible') is not True or status.get('server_binary_stale') is not False:
            return False
        # Older fork releases only advertised the base version. New ones must
        # also prove which release the running presentation server came from.
        if release_tag and not (status.get('version') or '').endswith('-stack.' + release_tag):
            return False
        snapshot = json.loads(run(viewer, 'workspace', 'list', timeout=5))
        return snapshot.get('result', {}).get('type') == 'workspace_list'
    except (Held, ValueError, subprocess.TimeoutExpired):
        return False


def ensure_herdr_installer(release):
    if not any(a['name'] == 'herdr-update.sh' for a in release['assets']):
        return  # A bootstrap of an older release can use its existing installer.
    wanted = asset_digest(release, 'herdr-update.sh')
    path = BIN / 'herdr-update'
    if verified_binary(path, wanted):
        return
    if path.is_symlink():
        raise Held('refusing to replace a symlinked Herdr installer')
    url = f"https://github.com/king0980692/herdr-tui/releases/download/{release['tag_name']}/herdr-update.sh"
    with urllib.request.urlopen(url, timeout=15) as response:
        data = response.read(131073)
    if len(data) > 131072 or hashlib.sha256(data).hexdigest() != wanted:
        raise Held('Herdr installer checksum failed')
    if path.is_file():
        publish(STATE / 'backups/herdr-update.previous', path.read_bytes(), 0o700)
    publish(path, data, 0o755)


def herdr(apply, release):
    target = release['tag_name']
    expected = asset_digest(release, host_asset())
    required_server_tag = target if any(a['name'] == 'herdr-update.sh' for a in release['assets']) else None
    base = HOME / '.local/share/herdr-native/bin'
    # The bridge owns .release; it can change without installing or restarting the viewer.
    viewer = BIN / 'herdr-tui'
    helper = base / 'herdr-tui'
    marker = base / '.viewer-release'
    current = marker.read_text().strip() if marker.is_file() else ''
    if current.split('-')[2:3] > target.split('-')[2:3]:
        raise Held(f'will not automatically downgrade {current} to {target}')
    matches = verified_binary(viewer, expected) and verified_binary(helper, expected)
    if matches and healthy_herdr(viewer, required_server_tag):
        if apply and current != target:
            publish(marker, (target + '\n').encode())
        return target
    if not apply:
        return f'pending {target}; run with --apply'
    ensure_herdr_installer(release)
    run(BIN / 'herdr-update', '--tag', target, timeout=240)
    if not verified_binary(viewer, expected) or not verified_binary(helper, expected):
        raise Held(f'{target} installed but the viewer or helper checksum does not match')
    for _ in range(15):
        if healthy_herdr(viewer, required_server_tag):
            publish(marker, (target + '\n').encode())
            return f'updated {target}'
        time.sleep(1)
    raise Held(f'{target} installed; presentation server did not pass the health check')


def touched(path, incoming):
    return any(path == p or path.startswith(p + b'/') or p.startswith(path + b'/') for p in incoming if p)


def dotfiles(apply):
    url = git('remote', 'get-url', 'origin').decode().strip()
    allowed = {f'{prefix}{DOTFILES}{suffix}' for prefix in ('https://github.com/', 'git@github.com:', 'ssh://git@github.com/') for suffix in ('', '.git')}
    if url not in allowed or git('symbolic-ref', '--short', 'HEAD').strip() != b'main':
        raise Held('not the expected dotfiles checkout on main')
    git('fsck', '--connectivity-only', '--no-dangling', timeout=90)
    git('fetch', '--no-tags', 'origin', 'refs/heads/main:refs/remotes/origin/main', timeout=60)
    head = git('rev-parse', 'HEAD').strip()
    target = git('rev-parse', 'origin/main').strip()
    if head == target:
        return head.decode()
    ahead, behind = map(int, git('rev-list', '--left-right', '--count', 'HEAD...origin/main').split())
    if ahead:
        raise Held(f'local commits ({ahead} ahead, {behind} behind); no automatic merge')
    incoming = git('diff', '--name-only', '-z', 'HEAD', 'origin/main').split(b'\0')
    local = git('diff', '--name-only', '-z', 'HEAD').split(b'\0') + git('ls-files', '--others', '-z', '--exclude-standard').split(b'\0')
    overlap = {os.fsdecode(p) for p in local if p and touched(p, incoming)}
    regenerated = vim_pack_regenerated() if NVIM_LOCK in overlap else None
    if regenerated:
        overlap.discard(NVIM_LOCK)
    if overlap:
        raise Held('local changes overlap: ' + ', '.join(sorted(overlap)[:12]))
    if not apply:
        return f'would fast-forward {behind} commit(s)' + ('; would restore the vim.pack-extended lock' if regenerated else '')
    if regenerated:
        # Only entries vim.pack appended for unlocked plugins are dropped; it
        # writes them again on the next start. A copy is kept anyway.
        stamp = dt.datetime.now().strftime('%Y%m%dT%H%M%S')
        publish(STATE / 'backups' / stamp / NVIM_LOCK, regenerated)
        git('checkout', 'HEAD', '--', NVIM_LOCK)
    git('-c', 'core.hooksPath=/dev/null', 'merge', '--ff-only', '--no-edit', 'origin/main', timeout=60)
    return git('rev-parse', 'HEAD').strip().decode()


NVIM_LOCK = 'nvim/nvim-pack-lock.json'
NVIM_PACK = Path(os.environ.get('XDG_DATA_HOME') or HOME / '.local/share') / 'nvim/site/pack/core/opt'
PLUGIN_NAME = re.compile(r'[A-Za-z0-9_][A-Za-z0-9._-]*')


def pack_lock(payload):
    """A vim.pack lock and its plugin entries; ValueError when it is not one."""
    lock = json.loads(payload)
    plugins = lock.get('plugins') if isinstance(lock, dict) else None
    if not isinstance(plugins, dict):
        raise ValueError('not a vim.pack lock')
    return lock, plugins


def lock_only_grew(committed, working):
    """True when `working` keeps every committed entry exactly and only adds
    plugins: what vim.pack writes for plugins the committed lock leaves out."""
    try:
        old, old_plugins = pack_lock(committed)
        new, new_plugins = pack_lock(working)
    except (ValueError, TypeError):
        return False
    rest = lambda lock: {k: v for k, v in lock.items() if k != 'plugins'}
    return rest(old) == rest(new) and all(new_plugins.get(name) == entry for name, entry in old_plugins.items())


def vim_pack_regenerated():
    """The working lock's bytes when vim.pack only appended to it, else None."""
    path = CONFIG / NVIM_LOCK
    try:
        if path.is_symlink():
            return None
        working = path.read_bytes()
        committed = git('show', 'HEAD:' + NVIM_LOCK)
    except (OSError, Held):
        return None
    return working if lock_only_grew(committed, working) else None


def same_source(url, src):
    clean = lambda u: re.sub(r'\.git$', '', u.strip().rstrip('/'))
    return clean(url) == clean(src)


def align_plugin(path, rev, src, apply):
    """Move one installed vim.pack checkout to `rev`. None when it is there."""
    def pgit(*args, **kwargs):
        return run('git', '-C', path, *args, env=GIT_ENV, **kwargs)
    if path.is_symlink() or not (path / '.git').exists():
        raise Held('not a vim.pack git checkout')
    if not same_source(pgit('remote', 'get-url', 'origin').decode(errors='replace'), src):
        raise Held('origin differs from the lock')
    head = pgit('rev-parse', 'HEAD').strip().decode()
    if head == rev:
        return None
    if pgit('status', '--porcelain', '--untracked-files=no').strip():
        raise Held('local changes')
    if not pgit('for-each-ref', '--count=1', '--contains', 'HEAD', 'refs/remotes', 'refs/tags').strip():
        raise Held('local commits')
    move = f'{head[:7]}→{rev[:7]}'
    if not apply:
        return 'would move ' + move
    try:
        pgit('cat-file', '-e', rev + '^{commit}')
    except Held:
        pgit('fetch', '--no-tags', '--quiet', 'origin', rev, timeout=120)
    # Partial clones fetch blobs during checkout, so it needs the network too.
    pgit('-c', 'core.hooksPath=/dev/null', '-c', 'advice.detachedHead=false', 'checkout', '--quiet', '--detach', rev, timeout=120)
    if pgit('rev-parse', 'HEAD').strip().decode() != rev:
        raise Held('checkout did not reach the lock revision')
    return move


def nvim_plugins(apply):
    """Bring installed plugins to the committed vim.pack lock. vim.pack itself
    reads the lock only on first install. Unlocked plugins are left alone."""
    if git('rev-parse', 'HEAD').strip() != git('rev-parse', 'origin/main').strip():
        raise Held('dotfiles are not on the published revision')
    try:
        payload = git('show', 'origin/main:' + NVIM_LOCK)
    except Held:
        return 'no committed vim.pack lock'
    try:
        _, plugins = pack_lock(payload)
    except ValueError as error:
        raise Held('committed vim.pack lock is invalid') from error
    moved, blocked, current, missing = [], [], 0, 0
    for name, entry in sorted(plugins.items()):
        rev = entry.get('rev') if isinstance(entry, dict) else None
        src = entry.get('src') if isinstance(entry, dict) else None
        if not (PLUGIN_NAME.fullmatch(name) and isinstance(rev, str) and re.fullmatch(r'[0-9a-f]{40}', rev)
                and isinstance(src, str) and src.startswith('https://')):
            blocked.append(f'{name} (invalid lock entry)')
            continue
        path = NVIM_PACK / name
        if not path.exists() and not path.is_symlink():
            missing += 1  # vim.pack installs it at the lock revision on first use.
            continue
        try:
            change = align_plugin(path, rev, src, apply)
        except (Held, OSError, subprocess.TimeoutExpired) as error:
            blocked.append(f'{name} ({error if isinstance(error, Held) else type(error).__name__})')
            continue
        if change:
            moved.append(f'{name} {change}')
        else:
            current += 1
    detail = f'{len(plugins)} locked: {current} at lock'
    if moved:
        detail += '; ' + ', '.join(moved)
    if missing:
        detail += f'; {missing} not installed'
    if blocked:
        raise Held(detail + '; preserved: ' + ', '.join(blocked))
    return detail


def mise_neovim(text):
    """The neovim version a mise config's [tools] table requests, or None."""
    section = None
    for line in text.splitlines():
        header = re.match(r'\s*\[\s*([^\]]+?)\s*\]\s*(?:#.*)?$', line)
        if header:
            section = header.group(1)
            continue
        if section == 'tools':
            found = re.match(r'\s*"?neovim"?\s*=\s*(?:"([^"]*)"|\{[^}]*\bversion\s*=\s*"([^"]*)")', line)
            if found:
                return found.group(1) if found.group(1) is not None else found.group(2)
    return None


def nightly_build(text):
    found = re.search(r'^NVIM v\S*?\+g([0-9a-f]{7,40})\b', text, re.M)
    return found.group(1) if found else None


def upstream_nightly(now=None):
    """The commit Neovim's rolling nightly tag names, cached like upstream_latest."""
    now = time.time() if now is None else now
    path = STATE / 'upstream.json'
    try:
        cache = json.loads(path.read_text())
        cache = cache if isinstance(cache, dict) else {}
    except (OSError, ValueError):
        cache = {}
    entry = cache.get('neovim-nightly') if isinstance(cache.get('neovim-nightly'), dict) else {}
    cached = entry.get('commit') if isinstance(entry.get('commit'), str) and re.fullmatch(r'[0-9a-f]{40}', entry['commit']) else None
    if cached and 0 <= now - float(entry.get('at') or 0) < UPSTREAM_TTL:
        return cached
    try:
        listing = run('git', 'ls-remote', 'https://github.com/neovim/neovim', 'refs/tags/nightly', env=GIT_ENV, timeout=30)
        refs = {ref: sha for sha, ref in (line.split('\t', 1) for line in listing.decode().splitlines() if '\t' in line)}
        found = refs.get('refs/tags/nightly^{}') or refs.get('refs/tags/nightly') or ''
    except (Held, OSError, ValueError, subprocess.TimeoutExpired):
        found = ''
    if not re.fullmatch(r'[0-9a-f]{40}', found):
        if cached:
            return cached
        raise Held('Neovim nightly unknown upstream; nothing changed')
    cache['neovim-nightly'] = {'commit': found, 'at': now}
    publish(path, (json.dumps(cache, indent=2) + '\n').encode())
    return found


def processes_under(root):
    """How many running processes execute a file inside `root`."""
    prefix = str(Path(root).resolve()) + os.sep
    proc = Path('/proc')
    if platform.system() == 'Linux' and proc.is_dir():
        count = 0
        for entry in proc.iterdir():
            if entry.name.isdigit():
                try:
                    count += os.readlink(entry / 'exe').startswith(prefix)
                except OSError:
                    continue
        return count
    listing = run('ps', '-axo', 'comm=', timeout=15).decode(errors='replace')
    return sum(1 for line in listing.splitlines() if line.strip().startswith(prefix))


def neovim(apply):
    """Keep a `nightly` Neovim on the build upstream's nightly tag names. mise
    never refreshes an installed nightly by itself, so hosts drift apart."""
    spec = mise_neovim(git('show', 'origin/main:mise/config.toml').decode(errors='replace'))
    if spec is None:
        return 'not in the shared mise config'
    if spec != 'nightly':
        return f'{spec} from the shared mise config; installed with the shared tool list'
    if mise_neovim((CONFIG / 'mise/config.toml').read_text(errors='replace')) != 'nightly':
        raise Held('local mise config requests a different neovim')
    mise = BIN / 'mise'
    try:
        install = Path(run(mise, '-C', HOME, 'where', 'neovim@nightly', timeout=30).decode().strip())
    except Held:
        return 'nightly not installed; no bootstrap attempted'
    exe = install / 'bin/nvim'
    build = nightly_build(run(exe, '--version', timeout=15).decode(errors='replace'))
    if not build:
        raise Held('could not identify the installed nightly build')
    target = upstream_nightly()
    if target.startswith(build):
        return f'nightly {build}'
    marker = STATE / 'neovim-nightly.json'
    try:
        tried = json.loads(marker.read_text())
    except (OSError, ValueError):
        tried = {}
    if isinstance(tried, dict) and tried.get('target') == target and tried.get('got') == build:
        # The tag can move before its archives are uploaded; retry when it moves again.
        raise Held(f'reinstall for {target[:10]} still gave {build}; waiting for the next nightly')
    if not apply:
        return f'would reinstall nightly {build}→{target[:10]}'
    running = processes_under(install)
    if running:
        # Reinstalling replaces the runtime files an open editor still loads.
        return f'nightly {build}; {target[:10]} pending until {running} running nvim process(es) exit'
    if shutil.disk_usage(HOME).free < 6 * 1024**3:
        raise Held('less than 6 GiB free; installer skipped')
    run(mise, '-C', HOME, 'install', '--force', 'neovim@nightly', timeout=600)
    after = nightly_build(run(exe, '--version', timeout=15).decode(errors='replace'))
    if not after or not target.startswith(after):
        publish(marker, json.dumps({'target': target, 'got': after}).encode())
        raise Held(f'reinstalled nightly; got {after}, not {target[:10]}')
    return f'updated nightly {build}→{after}'


def previous_copy(path, content):
    # Adopt a copy only if it matches a published version. Never overwrite arbitrary local edits.
    revisions = git('log', '-n', '40', '--format=%H', 'origin/main', '--', path).splitlines()
    for rev in revisions:
        try:
            if git('show', rev.decode() + ':' + path) == content:
                return True
        except Held:
            continue
    return False


def extensions(apply):
    if git('rev-parse', 'HEAD').strip() != git('rev-parse', 'origin/main').strip():
        raise Held('dotfiles are not on the published revision')
    blocked = []
    written = []
    for source, rel in FILES.items():
        dest = HOME / rel
        payload = git('show', 'origin/main:' + source)
        if dest.is_symlink():
            if dest.resolve() != (CONFIG / source).resolve() or not dest.is_file() or dest.read_bytes() != payload:
                blocked.append(rel)
            continue
        if dest.exists():
            if not dest.is_file():
                blocked.append(rel)
                continue
            old = dest.read_bytes()
            if old == payload:
                continue
            if not previous_copy(source, old):
                blocked.append(rel)
                continue
            if apply:
                backup = STATE / 'backups' / dt.datetime.now().strftime('%Y%m%dT%H%M%S') / rel
                publish(backup, old)
        if apply:
            publish(dest, payload, 0o755 if rel.endswith('.sh') else 0o644)
        written.append(rel)
    settings = HOME / '.claude/settings.json'
    script = HOME / FILES['agents/claude/statusline-command.sh']
    if apply and str(script.relative_to(HOME)) not in blocked and script.is_file() and settings.is_file() and not settings.is_symlink():
        raw = settings.read_bytes()
        data = json.loads(raw)
        if 'statusLine' not in data:
            line = json.loads(git('show', 'origin/main:agents/claude/settings.base.json'))['statusLine']
            data['statusLine'] = line
            # A separate tool may be editing this file; don't overwrite a newly changed copy.
            if settings.read_bytes() != raw:
                raise Held('Claude settings changed during sync')
            publish(settings, (json.dumps(data, ensure_ascii=False, indent=2) + '\n').encode(), stat.S_IMODE(settings.stat().st_mode))
            written.append('Claude statusLine (added missing key only)')
    result = ', '.join(written) if written else 'unchanged'
    if blocked:
        raise Held(f'{result}; preserved local changes: {", ".join(blocked)}')
    return result


def harness(apply, command, target, installer, local_only=True):
    exe = BIN / command if local_only else shutil.which(command, path=ENV['PATH'])
    if not exe or not Path(exe).is_file():
        return 'not installed; no bootstrap attempted'
    now = version(run(exe, '--version', timeout=15).decode(errors='replace'))
    if not now:
        raise Held('could not identify installed version')
    if now >= version(target):
        return '.'.join(map(str, now))
    if not apply:
        return f'would update to {target}'
    if shutil.disk_usage(HOME).free < 6 * 1024**3:
        raise Held('less than 6 GiB free; installer skipped')
    run(*installer, timeout=420)
    after = version(run(exe, '--version', timeout=15).decode(errors='replace'))
    if after < version(target):
        raise Held(f'install requested {target}; active executable still older')
    return '.'.join(map(str, after))


def bolt_version(command):
    """The Pi-Bolt version `command` reports, () when it is missing."""
    if not (command.is_file() and os.access(command, os.X_OK)):
        return ()
    output = run(command, '--version').decode(errors='replace')
    # "Pi-Bolt 1.6.0, Pi 1.10.0, ..." and before 1.5.0 "1.10.0 (Pi-Bolt 1.4.9, ...)".
    found = re.search(r'Pi-Bolt (\d+\.\d+\.\d+)', output)
    if not found:
        raise Held(f'unrecognized Pi-Bolt build at {command}')
    return version(found.group(1))


def bolt_prefix():
    os_name = {'Darwin': 'darwin', 'Linux': 'linux'}[platform.system()]
    arch = {'x86_64': 'x64', 'aarch64': 'arm64', 'arm64': 'arm64'}[platform.machine()]
    return f'pi-bolt-{os_name}-{arch}'


def bolt_entry(root, prefix):
    """What the launcher runs for the installation `pi-bolt update` keeps at
    ~/.pi-bolt/<prefix>: the installer's Linux start script when it wrote one."""
    start = root / f'{prefix}.start'
    return start if platform.system() == 'Linux' and start.is_file() else root / prefix / 'pi'


def link_bolt(entry):
    with tempfile.TemporaryDirectory(dir=BIN) as tmp:
        link = Path(tmp) / 'pi-bolt'
        link.symlink_to(entry)
        os.replace(link, BIN / 'pi-bolt')


def bolt(apply, target, bootstrap=False):
    """Keep one Pi-Bolt installation, the one `pi-bolt update` also updates:
    ~/.pi-bolt/pi-bolt-<os>-<arch>, with the launcher pointing at it. An
    older stack-sync kept its own copies under ~/.pi-bolt/herdr-stack, which
    `pi-bolt update` never touched; those are left in place, never preferred
    over a newer shared installation, and never used to downgrade."""
    exe = BIN / 'pi-bolt'
    root = HOME / '.pi-bolt'
    prefix = bolt_prefix()
    shared = root / prefix
    existing = exe.is_file()
    if not existing and not bootstrap:
        return 'not installed; no bootstrap attempted'
    if (existing or exe.is_symlink()) and (not exe.is_symlink() or root.resolve() not in exe.resolve().parents):
        raise Held('Pi-Bolt launcher is not managed by ~/.pi-bolt')
    current = bolt_version(exe) if existing else ()
    installed = bolt_version(shared / 'pi')
    entry = bolt_entry(root, prefix)
    uses_shared = existing and (shared.resolve() in exe.resolve().parents or exe.resolve() == entry.resolve())
    note = ''
    if installed and installed >= current and not uses_shared:
        # `pi-bolt update` installed this; the launcher still ran an older copy.
        if not apply:
            return f'would point the launcher at {entry} ({".".join(map(str, installed))})'
        link_bolt(entry)
        current, note = installed, f'; launcher now runs {entry}'
    if current and current >= version(target):
        return '.'.join(map(str, current)) + note
    if not apply:
        return f'would update to {target}'
    if shutil.disk_usage(HOME).free < 6 * 1024**3:
        raise Held('less than 6 GiB free; installer skipped')
    tag, asset = bolt_release(target, f'{prefix}.tar.gz')
    install_bolt(root, prefix, target, tag, asset)
    link_bolt(bolt_entry(root, prefix))
    if bolt_version(exe) != version(target):
        raise Held(f'installed Pi-Bolt {target}; the launcher does not run it')
    return target


def bolt_release(target, name):
    """The release tag that has Pi-Bolt `target`, and its checksummed `name` asset."""
    for tag in bolt_tags(target):
        try:
            release = fetch_json(f'https://api.github.com/repos/opensec-git/Pi-Bolt/releases/tags/{tag}')
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
            continue
        asset = next((a for a in release['assets'] if a['name'] == name), None)
        if not asset or not re.fullmatch(r'sha256:[a-f0-9]{64}', asset.get('digest') or ''):
            raise Held('no checksummed Pi-Bolt archive for this platform')
        return tag, asset
    raise Held(f'no Pi-Bolt release tagged {" or ".join(bolt_tags(target))}')


def install_bolt(root, prefix, target, tag, asset):
    """Download, verify and unpack Pi-Bolt `target` into ~/.pi-bolt/<prefix>,
    the installer's layout: the build replaced is kept as <prefix>.previous
    for `pi-bolt update --rollback`."""
    shared = root / prefix
    root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=root, prefix='.herdr-stack-') as tmp:
        downloads = Path(tmp) / 'downloads'
        downloads.mkdir()
        url = f"https://github.com/opensec-git/Pi-Bolt/releases/download/{tag}/{asset['name']}"
        archive = download_checked(url, downloads / asset['name'], asset['size'],
                                   asset['digest'].split(':', 1)[1], 'Pi-Bolt archive', timeout=40)
        unpack = unpack_tar(archive, Path(tmp) / 'unpack', 'Pi-Bolt archive')
        directory = unpack / prefix if (unpack / prefix).is_dir() else unpack
        if bolt_version(directory / 'pi') != version(target):
            raise Held('downloaded Pi-Bolt version did not match')
        if shared.exists():
            previous = root / f'{prefix}.previous'
            if previous.exists():
                shutil.rmtree(previous)
            shared.rename(previous)
        directory.rename(shared)


def machine_id(hostname=None):
    """This machine's name in the shared mise files: the short hostname,
    lowercased, anything outside [a-z0-9] folded to '-'. The sidebar's Tools
    view derives the same id."""
    short = (platform.node() if hostname is None else hostname).split('.')[0]
    return re.sub(r'[^a-z0-9]+', '-', short.lower()).strip('-')


def shared_tools(text):
    """The tool names in a mise config's [tools] table, in file order."""
    tools, table = [], None
    for line in text.splitlines():
        header = re.match(r'\s*\[([^\]]+)\]\s*(#.*)?$', line)
        if header:
            table = header.group(1).strip()
        elif table == 'tools':
            entry = re.match(r'\s*(?:"([^"]+)"|([A-Za-z0-9_.:/@-]+))\s*=', line)
            if entry:
                tools.append(entry.group(1) or entry.group(2))
    return tools


def string_array(body):
    """A one-line TOML array of basic strings, which is also JSON."""
    try:
        values = json.loads('[' + re.sub(r',\s*$', '', body.strip()) + ']')
    except ValueError:
        raise Held('unreadable tool list in the machine files')
    if not all(isinstance(value, str) for value in values):
        raise Held('unreadable tool list in the machine files')
    return values


def machine_disabled(text, machine):
    """The tools machines.toml tells `machine` to skip, or None when the file
    has no entry for it (its local choices then stand)."""
    section = re.search(r'(?ms)^\[machines\.' + re.escape(machine) + r'\]\s*$(.*?)(?=^\[|\Z)', text)
    if not section:
        return None
    entry = re.search(r'(?m)^\s*disable\s*=\s*\[(.*)\]\s*(#.*)?$', section.group(1))
    return sorted(set(string_array(entry.group(1)))) if entry else []


def local_disabled(text):
    """The tools a config.local.toml already disables."""
    entry = re.search(r'(?m)^\s*disable_tools\s*=\s*\[(.*)\]\s*(#.*)?$', text)
    return sorted(set(string_array(entry.group(1)))) if entry else []


def with_disabled(text, disabled):
    """config.local.toml with its disable_tools line set to `disabled`; every
    other line is kept."""
    line = 'disable_tools = ' + json.dumps(sorted(disabled))
    lines = text.splitlines()
    for index, old in enumerate(lines):
        if re.match(r'\s*disable_tools\s*=', old):
            if not re.match(r'\s*disable_tools\s*=\s*\[.*\]\s*(#.*)?$', old):
                raise Held('config.local.toml spreads disable_tools over several lines')
            lines[index] = line
            break
    else:
        for index, old in enumerate(lines):
            if re.match(r'\s*\[settings\]\s*(#.*)?$', old):
                lines.insert(index + 1, line)
                break
        else:
            if not lines:
                lines = ['# Host-specific differences from the shared mise config.']
            lines += ['[settings]', line]
    return '\n'.join(lines) + '\n'


def share_config():
    """Exchange the shared files with the other machines now. Best effort:
    an unreachable hub only delays the exchange."""
    script = BIN / 'herdr-config-sync'
    if not script.is_file():
        return
    try:
        run('/usr/bin/python3', '-I', script, 'sync', timeout=90)
    except (Held, subprocess.TimeoutExpired, OSError):
        pass


def mise_report(machine, config_text, disabled, now=None):
    """Publish what this machine has of the shared tool list, for the Tools
    view on every machine. True when the report's content changed."""
    listed = json.loads(run(BIN / 'mise', '-C', HOME, 'ls', '--json', timeout=60))
    known = shared_tools(config_text)
    tools = {}
    for name in known:
        wanted = next((e for e in listed.get(name) or [] if isinstance(e, dict) and e.get('source')), None)
        if wanted:
            tools[name] = {'requested': wanted.get('requested_version'), 'version': wanted.get('version'), 'installed': bool(wanted.get('installed'))}
    body = {'known': sorted(known), 'disabled': sorted(disabled), 'tools': tools}
    path = CONFIG / 'mise/status' / (machine + '.json')
    now = int(time.time() if now is None else now)
    try:
        old = json.loads(path.read_text())
    except (OSError, ValueError):
        old = {}
    old_time = old.pop('reported_at', 0) if isinstance(old, dict) else 0
    changed = old != body
    # An unchanged report is still refreshed now and then, so the view can
    # tell a quiet machine from one that stopped reporting.
    if changed or not isinstance(old_time, int) or now - old_time >= 6 * 3600:
        publish(path, (json.dumps({'reported_at': now, **body}, indent=1, sort_keys=True) + '\n').encode(), 0o644)
    return changed


def mise_tools(apply, maintenance):
    """Install the shared tool list minus what machines.toml tells this
    machine to skip, and report the result. The shared files travel with
    herdr-config-sync, so the copy on disk is the one to apply."""
    machine = machine_id()
    if not machine:
        raise Held('this machine has no hostname to file its tools under')
    if apply:
        share_config()
    source = CONFIG / 'mise/config.toml'
    payload = source.read_bytes()
    text = payload.decode(errors='replace')
    local = CONFIG / 'mise/config.local.toml'
    current = local_disabled(local.read_text(errors='replace')) if local.is_file() else []
    machines = CONFIG / 'mise/machines.toml'
    disabled = machine_disabled(machines.read_text(errors='replace'), machine) if machines.is_file() else None
    if disabled is None:
        disabled = current
    elif apply and disabled != current:
        publish(local, with_disabled(local.read_text(errors='replace') if local.is_file() else '', disabled).encode(), 0o644)
    config_key = hashlib.sha256(payload).hexdigest()
    state = STATE / 'mise-installed.json'
    try:
        applied = json.loads(state.read_text())
    except (OSError, ValueError):
        applied = {}
    if not isinstance(applied, dict):
        applied = {}
    target = {'config': config_key, 'disabled': disabled}
    if applied == target:
        detail = 'shared tool list applied'
    elif not apply:
        detail = 'pending mise install'
    elif maintenance:
        if shutil.disk_usage(HOME).free < 12 * 1024**3:
            raise Held('less than 12 GiB free; shared tool install skipped')
        run(BIN / 'mise', '-C', HOME, 'install', '--jobs', '2', timeout=1200)
        publish(state, (json.dumps(target) + '\n').encode())
        detail = 'shared tool list applied'
    elif applied.get('config') == config_key and isinstance(applied.get('disabled'), list):
        # Only this machine's skip list moved: a tool it stopped skipping is
        # one small install, which need not wait for the maintenance window.
        known = shared_tools(text)
        back = [tool for tool in applied['disabled'] if tool not in disabled and tool in known]
        if back:
            run(BIN / 'mise', '-C', HOME, 'install', '--jobs', '2', *back, timeout=900)
        publish(state, (json.dumps(target) + '\n').encode())
        detail = 'shared tool list applied'
    else:
        detail = 'pending mise install (maintenance window)'
    if apply and mise_report(machine, text, disabled):
        share_config()
    if disabled:
        detail += f'; {len(disabled)} skipped on this machine'
    return detail


def magpie(apply, maintenance, gateway):
    if not gateway:
        return 'no shared gateway configured on this host'
    if gateway == 'central':
        exe = BIN / 'magpie'
        current = run(exe, '--version').decode().strip()
        check = run(exe, 'update', 'check', timeout=35).decode(errors='replace')
        found = re.search(r'magpie (\d+\.\d+\.\d+) is out', check)
        if not found:
            return current
        if not maintenance or not apply:
            return current + '; pending ' + found.group(1) + ' in maintenance window'
        run(exe, 'update', timeout=300)
        run(exe, 'healthcheck')
        return run(exe, '--version').decode().strip()
    url = f'http://127.0.0.1:{gateway}/'
    value = fetch_json(url)
    if not isinstance(value.get('apis'), list) or '/v1/messages' not in value['apis']:
        raise Held('shared gateway did not answer as Magpie')
    return f'shared gateway reachable on local port {gateway}; credentials unchanged'


def download_checked(url, archive, size, digest, label, timeout):
    """Download `url` to `archive`, refusing more than `size` bytes, and check
    it is exactly `size` bytes with SHA-256 `digest` (hex)."""
    hashed = hashlib.sha256()
    total = 0
    with urllib.request.urlopen(url, timeout=timeout) as src, archive.open('xb') as out:
        for chunk in iter(lambda: src.read(1024 * 1024), b''):
            total += len(chunk)
            if total > size:
                raise Held(f'{label} exceeded its published size')
            hashed.update(chunk)
            out.write(chunk)
    if total != size or hashed.hexdigest() != digest:
        raise Held(f'{label} checksum failed')
    return archive


def unpack_tar(archive, unpack, label, limit=None):
    """Unpack a .tar.gz of plain files and directories into `unpack`, refusing
    links, absolute or parent paths and, with `limit`, more expanded bytes."""
    unpack.mkdir()
    expanded = 0
    try:
        with tarfile.open(archive, 'r:gz') as tar:
            for item in tar:
                rel = PurePosixPath(item.name)
                expanded += item.size
                if (rel.is_absolute() or '..' in rel.parts or not (item.isdir() or item.isfile())
                        or (limit is not None and expanded > limit)):
                    raise Held(f'unsupported archive entry in {label}')
                path = unpack.joinpath(*rel.parts)
                if item.isdir():
                    path.mkdir(parents=True, exist_ok=True)
                else:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with tar.extractfile(item) as src, path.open('xb') as out:
                        shutil.copyfileobj(src, out)
                    path.chmod(0o755 if item.mode & 0o111 else 0o644)
    except tarfile.TarError as error:
        raise Held(f'invalid archive: {label}') from error
    return unpack


def companion_download(release, name, directory):
    asset = next(item for item in release['assets'] if item['name'] == name)
    digest = asset_digest(release, name)
    size = asset.get('size')
    if type(size) is not int or not 0 < size <= 64 * 1024 * 1024:
        raise Held(f'invalid archive size for {name}')
    url = f"https://github.com/king0980692/herdr-tui/releases/download/{release['tag_name']}/{name}"
    return download_checked(url, directory / name, size, digest, name, timeout=45)


def companion_archive(release, name, directory):
    archive = companion_download(release, name, directory)
    return unpack_tar(archive, directory / 'unpack', name, limit=192 * 1024 * 1024)


def core_identity_available(exe):
    probe = subprocess.run([str(exe), 'identity', '--json', 'herdr-stack-identity-probe'], env=ENV,
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=8)
    if probe.returncode == 0:
        return True
    try:
        # A missing terminal means the running Core understood terminal.identity.
        return json.loads(probe.stdout or probe.stderr).get('error', {}).get('kind') == 'not_found'
    except (ValueError, TypeError, AttributeError):
        return False


CORE_DEVELOPER_ID = '=identifier "dev.herdr.core" and anchor apple generic and certificate leaf[subject.OU] = "2W9652Q7QR"'


def verify_core_bundle(bundle):
    """Accept the companion bundle under hc's own policy for explicit local
    builds: Herdr's Developer ID, or an ad-hoc `dev.herdr.core` signature (our
    CI builds are ad-hoc; the release digest already vouches for the archive).
    Another team's signature or a broken one is never ours."""
    try:
        run('/usr/bin/codesign', '--verify', '--strict', '-R', CORE_DEVELOPER_ID, bundle)
        return
    except Held:
        pass
    shown = subprocess.run(['/usr/bin/codesign', '-dv', str(bundle)], env=ENV, stdin=subprocess.DEVNULL,
                           capture_output=True, timeout=45)
    if b'Signature=adhoc' not in shown.stderr.splitlines():
        raise Held('companion hc bundle is neither Herdr Developer ID nor ad-hoc dev.herdr.core')
    run('/usr/bin/codesign', '--verify', '--strict', '-R', '=identifier "dev.herdr.core"', bundle)


def project_core(apply, release):
    platform_asset = host_asset().removeprefix('herdr-tui-')
    name = f'herdr-project-core-{platform_asset}.tar.gz'
    exe = BIN / 'hc'
    if not exe.is_file() or not any(item['name'] == name for item in release['assets']):
        return 'no enrolled hc installation or companion asset'
    marker = STATE / 'project-core.json'
    digest = asset_digest(release, name)
    previous = json.loads(marker.read_text()) if marker.is_file() else {}
    installed_digest = hashlib.sha256(exe.read_bytes()).hexdigest()
    # Older scripts recorded a 'held' result for ad-hoc macOS companions; re-check those.
    if previous.get('archive') == digest and previous.get('binary') == installed_digest and not previous.get('held'):
        if core_identity_available(exe):
            return release['tag_name'] + '; terminal.identity available'
    if not apply:
        return f"pending {release['tag_name']}"
    with tempfile.TemporaryDirectory(dir=STATE) as tmp:
        unpack = companion_archive(release, name, Path(tmp))
        source = unpack / 'herdr-core'
        if platform.system() == 'Darwin':
            bundle = unpack / 'Herdr Core.app'
            verify_core_bundle(bundle)
            source = bundle / 'Contents/MacOS/herdr-core'
        run(source, 'identity', '--help', timeout=8)
        if version(run(exe, '--version').decode()) > version(run(source, '--version').decode()):
            if not core_identity_available(exe):
                raise Held('newer installed hc has not exposed terminal.identity')
            return 'newer installed hc; terminal.identity available'
        if source.read_bytes() != exe.read_bytes() or not core_identity_available(exe):
            run(exe, 'update', '--from', source, '--json', timeout=120)
        if not core_identity_available(exe):
            raise Held('installed hc has not exposed terminal.identity')
        publish(marker, json.dumps({'archive': digest, 'binary': hashlib.sha256(exe.read_bytes()).hexdigest()}).encode())
        return f"updated {release['tag_name']}; terminal.identity available"


def publish_link(path, target):
    with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
        link = Path(tmp) / path.name
        link.symlink_to(target)
        os.replace(link, path)


def project_reader(apply, release):
    name = 'pi-supervisor-project.tar.gz'
    legacy = HOME / '.local/libexec/herdr-project-view/bin/pi-supervisor'
    if not legacy.is_file() or not any(item['name'] == name for item in release['assets']):
        return 'no enrolled Projects reader or Supervisor asset'
    versions = STATE / 'project-readers'
    digest = asset_digest(release, name)
    dest = versions / digest
    launcher = dest / 'bin/pi-supervisor'
    if legacy.is_symlink():
        if not legacy.resolve().is_relative_to(versions):
            raise Held('existing Projects reader is managed elsewhere')
        if legacy.resolve() == launcher:
            return release['tag_name']
    elif not verified_binary(legacy, '28ab7d9f2c7f8416fb20d275dc501dd93f39589c9c096048f3d892aac5ae6b0c'):
        raise Held('preserving locally modified Projects reader')
    if not apply:
        return f"pending {release['tag_name']}"
    if not dest.is_dir():
        versions.mkdir(mode=0o700, parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=versions) as tmp:
            unpack = companion_archive(release, name, Path(tmp))
            help_text = run(project_node(), unpack / 'bin/pi-supervisor', '--help')
            if b'project-view --config FILE' not in help_text:
                raise Held('Supervisor archive has no Projects reader')
            unpack.rename(dest)
    if not launcher.is_file():
        raise Held('persisted Projects reader staging is incomplete')
    if not legacy.is_symlink():
        publish(STATE / 'backups/project-reader.previous', legacy.read_bytes(), 0o700)
    publish_link(legacy, launcher)
    return f"updated {release['tag_name']}"


def project_node():
    node = HOME / '.local/share/mise/installs/node/22/bin/node'
    return node if node.is_file() else 'node'


def project_controller(apply, release):
    name = 'pi-supervisor-deveval-bench.patch'
    revision = '0be1a81cade1700f26ffa7bf85fcbfd69072c33d'
    launcher = BIN / 'pi-supervisor'
    repo = HOME / 'goal-driven-agent'
    versions = STATE / 'project-controllers'
    if not launcher.is_symlink() or not any(item['name'] == name for item in release['assets']):
        return 'no enrolled benchmark Supervisor or companion asset'
    target = launcher.resolve()
    if target != repo / 'bin/pi-supervisor' and not target.is_relative_to(versions):
        return 'existing Supervisor is managed separately'
    dest = versions / asset_digest(release, name)
    entry = dest / 'bin/pi-supervisor'
    if target == entry and entry.is_file():
        return release['tag_name']
    if (run('git', '-C', repo, 'rev-parse', 'HEAD', env=GIT_ENV).decode().strip() != revision
            or run('git', '-C', repo, 'status', '--porcelain', env=GIT_ENV).strip()):
        raise Held('preserving benchmark Supervisor checkout with a different revision or local edits')
    if not apply:
        return f"pending {release['tag_name']}"
    if not dest.is_dir():
        versions.mkdir(mode=0o700, parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=versions) as tmp:
            stage = Path(tmp)
            diff = companion_download(release, name, stage)
            clone = stage / 'controller'
            run('git', '-c', 'core.hooksPath=/dev/null', 'clone', '--local', '--no-hardlinks', '--no-checkout', repo, clone, env=GIT_ENV)
            run('git', '-C', clone, '-c', 'core.hooksPath=/dev/null', 'checkout', '--detach', revision, env=GIT_ENV)
            run('git', '-C', clone, 'apply', '--check', diff, env=GIT_ENV)
            run('git', '-C', clone, 'apply', diff, env=GIT_ENV)
            run(project_node(), clone / 'bin/pi-supervisor', '--help')
            for module in ('hc.mjs', 'supervisor-engine.mjs', 'herdr-workspace.mjs'):
                run(project_node(), '--check', clone / 'src' / module)
            clone.rename(dest)
    if not entry.is_file():
        raise Held('persisted Supervisor staging is incomplete')
    publish_link(launcher, entry)
    return f"updated {release['tag_name']}; benchmark checkout preserved"


def install_timer(gateway):
    script = BIN / 'herdr-stack-sync'
    if Path(__file__).resolve() != script.resolve():
        raise Held('install this file as ~/.local/bin/herdr-stack-sync first')
    extra = ['--gateway', gateway] if gateway else []
    if platform.system() == 'Darwin':
        label = 'local.herdr-stack-sync'
        path = HOME / 'Library/LaunchAgents' / (label + '.plist')
        content = plistlib.dumps({'Label': label, 'ProgramArguments': ['/usr/bin/python3', '-I', str(script), '--apply', *extra], 'StartInterval': 1800, 'ProcessType': 'Background'})
        if path.exists() and path.read_bytes() != content:
            raise Held('existing launch agent differs; review before replacing')
        publish(path, content)
        domain = f'gui/{os.getuid()}'
        try:
            run('/bin/launchctl', 'print', f'{domain}/{label}')
        except Held:
            run('/bin/launchctl', 'bootstrap', domain, path)
        return label
    units = Path(os.environ.get('XDG_DATA_HOME') or HOME / '.local/share') / 'systemd/user'
    daemon = 'herdr-stack-sync'
    service = ('[Unit]\nDescription=Reconcile this host with published Herdr stack versions\n\n[Service]\nType=oneshot\nExecStart=/usr/bin/python3 -I %h/.local/bin/herdr-stack-sync --apply'
               + (' ' + ' '.join(extra) if extra else '') + '\nTimeoutStartSec=35min\nKillMode=process\n')
    timer = ('[Unit]\nDescription=Check and apply Herdr stack updates every 30 minutes\n\n[Timer]\n'
             'OnActiveSec=10min\nOnUnitActiveSec=30min\nRandomizedDelaySec=4min\n\n[Install]\nWantedBy=timers.target\n')
    for name, text in ((daemon + '.service', service), (daemon + '.timer', timer)):
        path = units / name
        if path.exists() and path.read_text() != text:
            raise Held('existing systemd unit differs; review before replacing')
        publish(path, text.encode())
    run('systemctl', '--user', 'daemon-reload')
    run('systemctl', '--user', 'enable', '--now', daemon + '.timer')
    return daemon + '.timer'


def updater(release, apply):
    asset = next((a for a in release['assets'] if a['name'] == 'stack-sync.py'), None)
    if asset is None:
        return 'no reconciler asset in this release'
    path = BIN / 'herdr-stack-sync'
    if Path(__file__).resolve() != path.resolve() or path.is_symlink():
        raise Held('only the installed reconciler can replace itself')
    before = path.read_bytes()
    tag = release['tag_name']
    url = f'https://github.com/king0980692/herdr-tui/releases/download/{tag}/stack-sync.py'
    with urllib.request.urlopen(url, timeout=15) as response:
        data = response.read(131073)
    if len(data) > 131072 or asset.get('digest') != 'sha256:' + hashlib.sha256(data).hexdigest():
        raise Held('reconciler asset checksum failed')
    if data == before:
        return tag
    try:
        ast.parse(data)
    except SyntaxError as exc:
        raise Held('reconciler asset is not valid Python on this host') from exc
    if not apply:
        return f'would update reconciler to {tag}'
    if path.read_bytes() != before:
        raise Held('reconciler changed during update')
    publish(STATE / 'backups/herdr-stack-sync.previous', before, 0o700)
    publish(path, data, 0o755)
    return f'updated reconciler to {tag}; active next run'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--apply', action='store_true', help='apply updates, including Herdr presentation server restarts')
    parser.add_argument('--maintenance', action='store_true', help='also allow central Magpie and full mise maintenance now (requires --apply)')
    parser.add_argument('--mise-now', action='store_true', help='only apply the shared mise tool list and this machine\'s skip list, now')
    parser.add_argument('--install-timer', action='store_true', help='register this installed script as a per-user scheduled service')
    parser.add_argument('--status', action='store_true', help='print the last saved result')
    parser.add_argument('--bootstrap-pi-bolt', action='store_true', help='install Pi-Bolt if missing on this host')
    parser.add_argument('--gateway', choices=['central', '3425', '3427'])
    args = parser.parse_args()
    state_file = STATE / 'status.json'
    if args.install_timer:
        try:
            print('Enabled ' + install_timer(args.gateway))
        except (Held, OSError, subprocess.TimeoutExpired) as error:
            parser.exit(1, str(error) + '\n')
        return
    if args.status:
        print(state_file.read_text(), end='')
        return
    STATE.mkdir(parents=True, exist_ok=True, mode=0o700)
    with (STATE / 'sync.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if args.mise_now:
                parser.exit(1, 'a sync is already running; try again shortly\n')
            print('herdr-stack-sync: already running')
            return
        if args.mise_now:
            try:
                print('mise-tools: ok — ' + mise_tools(True, True), flush=True)
            except (Held, subprocess.TimeoutExpired, OSError, ValueError) as error:
                parser.exit(1, (str(error) if isinstance(error, Held) else type(error).__name__) + '\n')
            return
        now = dt.datetime.now().astimezone()
        maintenance = args.maintenance or now.hour == 4
        result = {'checked_at': now.isoformat(), 'apply': args.apply, 'maintenance': maintenance, 'components': {}}
        try:
            release = top_release(fetch_json(RELEASES))
            pins = release_pins(release)
            release_error = None
        except (Held, OSError, ValueError, KeyError) as error:
            release_error = str(error) if isinstance(error, Held) else type(error).__name__
            release = None
            pins = DEFAULT_PINS
        try:
            tracks = release_tracks(release) if release is not None else DEFAULT_TRACKS
            tracks_error = None
        except (Held, OSError, ValueError, KeyError) as error:
            tracks, tracks_error = {}, str(error) if isinstance(error, Held) else type(error).__name__
        mise = BIN / 'mise'
        claude = BIN / 'claude'

        def verified_apply():
            return args.apply and release_error is None

        def herdr_action():
            if release_error is not None:
                raise Held(release_error)
            return herdr(args.apply, release)

        def tracked(name, update):
            # Each harness resolves on its own: one upstream down holds only it.
            if tracks_error is not None:
                raise Held(tracks_error)
            return update_tracked(name, pins, tracks, update)

        def extension_action():
            if result['components']['dotfiles']['state'] != 'ok':
                raise Held('dotfiles sync held; extension sync skipped')
            return extensions(args.apply)

        def after_dotfiles(action):
            def gated():
                if result['components']['dotfiles']['state'] != 'ok':
                    raise Held('dotfiles sync held; skipped')
                return action(args.apply)
            return gated

        actions = {
            'herdr-tui': herdr_action,
            'hc': lambda: project_core(args.apply, release) if release is not None else 'release verification held',
            'project-reader': lambda: project_reader(args.apply, release) if release is not None else 'release verification held',
            'pi-supervisor': lambda: project_controller(args.apply, release) if release is not None else 'release verification held',
            'dotfiles': lambda: dotfiles(args.apply),
            'extensions': extension_action,
            'nvim-plugins': after_dotfiles(nvim_plugins),
            'neovim': after_dotfiles(neovim),
            'mise': lambda: harness(verified_apply(), 'mise', pins['mise'], [mise, 'self-update', '--yes', '--no-plugins', pins['mise']]),
            'pi': lambda: tracked('pi', lambda t: harness(verified_apply(), 'pi', t, [mise, '-C', HOME, 'install', 'pi@' + t], local_only=False)),
            'codex': lambda: harness(verified_apply(), 'codex', pins['codex'], [mise, '-C', HOME, 'install', 'aqua:openai/codex@' + pins['codex']], local_only=False),
            'pi-bolt': lambda: tracked('pi-bolt', lambda t: bolt(verified_apply(), t, args.bootstrap_pi_bolt)),
            'claude': lambda: tracked('claude', lambda t: harness(verified_apply(), 'claude', t, [claude, 'install', t])),
            'mise-tools': lambda: mise_tools(args.apply, maintenance),
            'magpie': lambda: magpie(args.apply, maintenance, args.gateway),
            'stack-sync': lambda: updater(release, args.apply) if release_error is None else 'release verification held',
        }
        for name, action in actions.items():
            try:
                item = {'state': 'ok', 'detail': action()}
            except (Held, subprocess.TimeoutExpired, OSError, ValueError) as error:
                detail = str(error) if isinstance(error, Held) else type(error).__name__
                item = {'state': 'held', 'detail': detail}
            result['components'][name] = item
            print(f"{name}: {item['state']} — {item['detail']}", flush=True)
        publish(state_file, (json.dumps(result, indent=2) + '\n').encode())


if __name__ == '__main__':
    main()
