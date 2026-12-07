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
    overlap = sorted({os.fsdecode(p) for p in local if p and touched(p, incoming)})
    if overlap:
        raise Held('local changes overlap: ' + ', '.join(overlap[:12]))
    if not apply:
        return f'would fast-forward {behind} commit(s)'
    git('-c', 'core.hooksPath=/dev/null', 'merge', '--ff-only', '--no-edit', 'origin/main', timeout=60)
    return git('rev-parse', 'HEAD').strip().decode()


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


def bolt(apply, target, bootstrap=False):
    exe = BIN / 'pi-bolt'
    existing = exe.is_file()
    if not existing and not bootstrap:
        return 'not installed; no bootstrap attempted'
    if existing:
        output = run(exe, '--version').decode(errors='replace')
        found = re.search(r'Pi-Bolt (\d+\.\d+\.\d+)', output)
        if not found:
            raise Held('unrecognized Pi-Bolt build')
        if version(found.group(1)) >= version(target):
            return found.group(1)
    if not apply:
        return f'would update to {target}'
    root = HOME / '.pi-bolt'
    if (existing or exe.is_symlink()) and (not exe.is_symlink() or root.resolve() not in exe.resolve().parents):
        raise Held('Pi-Bolt launcher is not managed by ~/.pi-bolt')
    if shutil.disk_usage(HOME).free < 6 * 1024**3:
        raise Held('less than 6 GiB free; installer skipped')
    os_name = {'Darwin': 'darwin', 'Linux': 'linux'}[platform.system()]
    arch = {'x86_64': 'x64', 'aarch64': 'arm64', 'arm64': 'arm64'}[platform.machine()]
    prefix = f'pi-bolt-{os_name}-{arch}'
    name = f'{prefix}.tar.gz'
    tag = f'bolt-v{target}'
    release = fetch_json(f'https://api.github.com/repos/opensec-git/Pi-Bolt/releases/tags/{tag}')
    asset = next((a for a in release['assets'] if a['name'] == name), None)
    if not asset or not re.fullmatch(r'sha256:[a-f0-9]{64}', asset.get('digest') or ''):
        raise Held('no checksummed Pi-Bolt archive for this platform')
    dest = root / 'herdr-stack' / tag
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        archive = Path(tmp) / 'downloads' / name
        archive.parent.mkdir()
        url = f'https://github.com/opensec-git/Pi-Bolt/releases/download/{tag}/{name}'
        hashed = hashlib.sha256()
        total = 0
        with urllib.request.urlopen(url, timeout=40) as src, archive.open('xb') as out:
            while True:
                chunk = src.read(1024 * 1024)
                if not chunk:
                    break
                total += len(chunk)
                if total > asset['size']:
                    raise Held('Pi-Bolt asset exceeded its published size')
                hashed.update(chunk)
                out.write(chunk)
        if total != asset['size'] or 'sha256:' + hashed.hexdigest() != asset['digest']:
            raise Held('Pi-Bolt archive checksum failed')
        unpack = Path(tmp) / 'unpack'
        unpack.mkdir()
        with tarfile.open(archive, 'r:gz') as tar:
            for item in tar:
                rel = PurePosixPath(item.name)
                if rel.is_absolute() or '..' in rel.parts or not (item.isdir() or item.isfile()):
                    raise Held('unsupported file in Pi-Bolt archive')
                path = unpack.joinpath(*rel.parts)
                if item.isdir():
                    path.mkdir(parents=True, exist_ok=True)
                else:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with tar.extractfile(item) as src, path.open('xb') as out:
                        shutil.copyfileobj(src, out)
                    path.chmod(0o755 if item.mode & 0o111 else 0o644)
        directory = unpack / prefix if (unpack / prefix).is_dir() else unpack
        if ('Pi-Bolt ' + target) not in run(directory / 'pi', '--version').decode(errors='replace'):
            raise Held('downloaded Pi-Bolt version did not match')
        if dest.exists():
            raise Held('version directory already exists; manual review required')
        directory.rename(dest)
    with tempfile.TemporaryDirectory(dir=BIN) as tmp:
        link = Path(tmp) / 'pi-bolt'
        link.symlink_to(dest / 'pi')
        os.replace(link, exe)
    return target


def mise_tools(apply, maintenance):
    state = STATE / 'mise-installed.sha'
    source = CONFIG / 'mise/config.toml'
    payload = git('show', 'origin/main:mise/config.toml')
    if source.read_bytes() != payload:
        raise Held('local changes in the shared mise config; preserve them first')
    key = hashlib.sha256(payload).hexdigest()
    if state.is_file() and state.read_text().strip() == key:
        return 'shared tool list applied'
    if not apply or not maintenance:
        return 'pending mise install (maintenance window)'
    if shutil.disk_usage(HOME).free < 12 * 1024**3:
        raise Held('less than 12 GiB free; shared tool install skipped')
    run(BIN / 'mise', '-C', HOME, 'install', '--jobs', '2', timeout=1200)
    publish(state, (key + '\n').encode())
    return 'shared tool list applied'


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
            print('herdr-stack-sync: already running')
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
        mise = BIN / 'mise'
        claude = BIN / 'claude'

        def verified_apply():
            return args.apply and release_error is None

        def herdr_action():
            if release_error is not None:
                raise Held(release_error)
            return herdr(args.apply, release)

        def extension_action():
            if result['components']['dotfiles']['state'] != 'ok':
                raise Held('dotfiles sync held; extension sync skipped')
            return extensions(args.apply)

        actions = {
            'herdr-tui': herdr_action,
            'dotfiles': lambda: dotfiles(args.apply),
            'extensions': extension_action,
            'mise': lambda: harness(verified_apply(), 'mise', pins['mise'], [mise, 'self-update', '--yes', '--no-plugins', pins['mise']]),
            'pi': lambda: harness(verified_apply(), 'pi', pins['pi'], [mise, '-C', HOME, 'install', 'pi@' + pins['pi']], local_only=False),
            'codex': lambda: harness(verified_apply(), 'codex', pins['codex'], [mise, '-C', HOME, 'install', 'aqua:openai/codex@' + pins['codex']], local_only=False),
            'pi-bolt': lambda: bolt(verified_apply(), pins['pi-bolt'], args.bootstrap_pi_bolt),
            'claude': lambda: harness(verified_apply(), 'claude', pins['claude'], [claude, 'install', pins['claude']]),
            'mise-tools': lambda: mise_tools(args.apply, maintenance) if result['components']['dotfiles']['state'] == 'ok' else 'dotfiles held; tool install skipped',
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
