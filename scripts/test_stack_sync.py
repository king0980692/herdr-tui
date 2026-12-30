import hashlib
import importlib.util
import io
import json
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch
from pathlib import Path

spec = importlib.util.spec_from_file_location('stack_sync', Path(__file__).with_name('stack-sync.py'))
stack = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stack)


class StackSync(unittest.TestCase):
    def test_does_not_select_unpublished_or_incomplete_release(self):
        base = {'tag_name': 'herdr-hc-20261206-ea2ce204', 'draft': False, 'published_at': '2026-12-06'}
        assets = [{'name': a} for a in ('SHA256SUMS', 'herdr-tui-macos-aarch64', 'herdr-tui-linux-x86_64', 'herdr-tui-linux-aarch64')]
        self.assertEqual(stack.top_release([{**base, 'assets': []}, {**base, 'assets': assets}])['assets'], assets)
        with self.assertRaises(stack.Held):
            stack.top_release([{**base, 'draft': True, 'assets': assets}])

    def test_platform_selection_distinguishes_the_two_arm64_builds(self):
        for system, arch, expected in (
            ('Darwin', 'arm64', 'herdr-tui-macos-aarch64'),
            ('Linux', 'aarch64', 'herdr-tui-linux-aarch64'),
            ('Linux', 'x86_64', 'herdr-tui-linux-x86_64'),
        ):
            with patch.object(stack.platform, 'system', return_value=system), patch.object(stack.platform, 'machine', return_value=arch):
                self.assertEqual(stack.host_asset(), expected)

    def test_a_bridge_tag_cannot_hide_two_wrong_binaries(self):
        good = b'correct macOS build'
        digest = hashlib.sha256(good).hexdigest()
        tag = 'herdr-hc-20261207-000000ab'
        release = {'tag_name': tag, 'assets': [{'name': 'herdr-tui-macos-aarch64', 'digest': 'sha256:' + digest}]}
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            viewer = home / '.local/bin/herdr-tui'
            helper = home / '.local/share/herdr-native/bin/herdr-tui'
            for p in (viewer, helper):
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(b'wrong Linux build')
                p.chmod(0o755)
            (helper.parent / '.release').write_text(tag)
            with patch.multiple(stack, HOME=home, BIN=viewer.parent), patch.object(stack, 'host_asset', return_value='herdr-tui-macos-aarch64'), patch.object(stack, 'healthy_herdr', return_value=True), patch.object(stack, 'ensure_herdr_installer'):
                with patch.object(stack, 'run') as run:
                    self.assertIn('pending', stack.herdr(False, release))
                    run.assert_not_called()
                    def install(*args, **kwargs):
                        viewer.write_bytes(good)
                        helper.write_bytes(good)
                    run.side_effect = install
                    self.assertEqual(stack.herdr(True, release), 'updated ' + tag)
                    run.assert_called_once_with(viewer.parent / 'herdr-update', '--tag', tag, timeout=240)
                self.assertEqual((helper.parent / '.viewer-release').read_text().strip(), tag)
                with patch.object(stack, 'run') as run:
                    self.assertEqual(stack.herdr(True, release), tag)
                    run.assert_not_called()

    def test_installed_viewer_does_not_count_as_a_running_new_server(self):
        viewer = Path('/tmp/herdr-tui')
        live = b'{"id":"test","result":{"type":"workspace_list"}}'
        for result, good in ((b'{"running":true,"compatible":true,"server_binary_stale":true}', False), (b'{"running":true,"compatible":true,"server_binary_stale":false}', True)):
            with patch.object(stack, 'run', side_effect=[result, live]):
                self.assertEqual(stack.healthy_herdr(viewer), good)

    def test_running_server_must_report_the_same_stack_tag(self):
        old = b'{"running":true,"compatible":true,"server_binary_stale":false,"version":"0.9.5"}'
        new = b'{"running":true,"compatible":true,"server_binary_stale":false,"version":"0.9.5-stack.herdr-hc-20261207-000000ab"}'
        workspace = b'{"result":{"type":"workspace_list"}}'
        viewer = Path('/tmp/herdr-tui')
        with patch.object(stack, 'run', return_value=old):
            self.assertFalse(stack.healthy_herdr(viewer, 'herdr-hc-20261207-000000ab'))
        with patch.object(stack, 'run', side_effect=[new, workspace]):
            self.assertTrue(stack.healthy_herdr(viewer, 'herdr-hc-20261207-000000ab'))

    def test_paths_conflict_when_a_directory_is_replaced(self):
        self.assertTrue(stack.touched(b'mise/config.toml/local', [b'mise/config.toml']))
        self.assertTrue(stack.touched(b'agents', [b'agents/new.sh']))
        self.assertFalse(stack.touched(b'mise/config.local.toml', [b'mise/config.toml']))

    def test_companion_archive_checks_digest_and_rejects_link_entries(self):
        def archive(entry):
            out = io.BytesIO()
            with tarfile.open(fileobj=out, mode='w:gz') as tar:
                tar.addfile(entry, io.BytesIO(b'core'))
            return out.getvalue()

        binary = tarfile.TarInfo('herdr-core')
        binary.mode = 0o755
        binary.size = 4
        link = tarfile.TarInfo('link')
        link.type = tarfile.SYMTYPE
        link.linkname = '/somewhere'
        for entry, checksum_ok, succeeds in ((binary, True, True), (binary, False, False), (link, True, False)):
            data = archive(entry)
            digest = hashlib.sha256(data).hexdigest() if checksum_ok else '0' * 64
            name = 'herdr-project-core-linux-x86_64.tar.gz'
            release = {'tag_name': 'herdr-hc-20261207-000000ab', 'assets': [{'name': name, 'digest': 'sha256:' + digest, 'size': len(data)}]}
            with tempfile.TemporaryDirectory() as root, patch.object(stack.urllib.request, 'urlopen', return_value=io.BytesIO(data)):
                if succeeds:
                    extracted = stack.companion_archive(release, name, Path(root)) / 'herdr-core'
                    self.assertEqual(extracted.read_bytes(), b'core')
                    self.assertTrue(extracted.stat().st_mode & 0o111)
                else:
                    with self.assertRaises(stack.Held):
                        stack.companion_archive(release, name, Path(root))

    def macos_core(self, home, signature, marker=None, identity=True):
        """Run project_core on a fake Mac whose companion bundle has `signature`
        ('developer-id', 'adhoc' or 'foreign'); returns the result and run() calls."""
        tag = 'herdr-hc-20261207-000000ab'
        release = {'tag_name': tag, 'assets': [{'name': 'herdr-project-core-macos-aarch64.tar.gz', 'digest': 'sha256:' + '1' * 64}]}
        exe = home / 'hc'
        exe.write_bytes(b'official core')
        binary = home / 'Herdr Core.app/Contents/MacOS/herdr-core'
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b'patched core')
        if marker is not None:
            (home / 'project-core.json').write_text(json.dumps({**marker, 'binary': hashlib.sha256(b'official core').hexdigest()}))
        calls = []

        def run(*argv, **kwargs):
            calls.append([str(a) for a in argv])
            if argv[0] == '/usr/bin/codesign':
                passes = {'developer-id': stack.CORE_DEVELOPER_ID, 'adhoc': '=identifier "dev.herdr.core"'}.get(signature)
                if argv[4] == passes or (signature == 'developer-id' and argv[4] == '=identifier "dev.herdr.core"'):
                    return b''
                raise stack.Held('codesign --verify: exit 3')
            if argv[1:] == ('--version',):
                return b'hc 0.1.23\n'
            if argv[1] == 'update':
                exe.write_bytes(binary.read_bytes())
            return b''

        shown = subprocess.CompletedProcess([], 0, b'', b'Identifier=dev.herdr.core\n' + {
            'adhoc': b'Signature=adhoc\n', 'foreign': b'Authority=Developer ID Application: Someone Else\n',
        }.get(signature, b''))
        with patch.multiple(stack, BIN=home, STATE=home), \
                patch.object(stack, 'host_asset', return_value='herdr-tui-macos-aarch64'), \
                patch.object(stack.platform, 'system', return_value='Darwin'), \
                patch.object(stack, 'companion_archive', return_value=home), \
                patch.object(stack, 'core_identity_available', return_value=identity), \
                patch.object(stack.subprocess, 'run', return_value=shown), \
                patch.object(stack, 'run', side_effect=run):
            try:
                return stack.project_core(True, release), calls
            except stack.Held as held:
                return held, calls

    def test_macos_core_installs_an_adhoc_companion(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            result, calls = self.macos_core(home, 'adhoc')
            self.assertEqual(result, 'updated herdr-hc-20261207-000000ab; terminal.identity available')
            self.assertEqual((home / 'hc').read_bytes(), b'patched core')
            # Same version: a plain update, never --force.
            self.assertIn([str(home / 'hc'), 'update', '--from', str(home / 'Herdr Core.app/Contents/MacOS/herdr-core'), '--json'], calls)
            self.assertNotIn('held', json.loads((home / 'project-core.json').read_text()))

    def test_macos_core_installs_a_developer_id_companion(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            result, _ = self.macos_core(home, 'developer-id')
            self.assertEqual((home / 'hc').read_bytes(), b'patched core')
            self.assertIn('updated', result)

    def test_macos_core_refuses_another_teams_signature(self):
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            result, calls = self.macos_core(home, 'foreign')
            self.assertIsInstance(result, stack.Held)
            self.assertIn('neither Herdr Developer ID nor ad-hoc', str(result))
            self.assertEqual((home / 'hc').read_bytes(), b'official core')
            self.assertFalse(any(call[1:2] == ['update'] for call in calls))

    def test_macos_core_rechecks_a_marker_held_by_the_old_signature_rule(self):
        held = {'archive': '1' * 64, 'held': 'retaining officially signed macOS hc; companion lacks the Herdr Developer ID signature'}
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            result, _ = self.macos_core(home, 'adhoc', marker=held)
            self.assertIn('updated', result)
            self.assertEqual((home / 'hc').read_bytes(), b'patched core')

    def test_release_pins_verify_digest_then_validate(self):
        data = json.dumps(stack.DEFAULT_PINS).encode()
        release = {'tag_name': 'herdr-hc-20261206-ea2ce204', 'assets': [{'name': 'stack-versions.json', 'digest': 'sha256:' + hashlib.sha256(data).hexdigest()}]}
        with patch.object(stack.urllib.request, 'urlopen', return_value=io.BytesIO(data)):
            self.assertEqual(stack.release_pins(release), stack.DEFAULT_PINS)
        with patch.object(stack.urllib.request, 'urlopen', return_value=io.BytesIO(b'{"injected":1}')):
            with self.assertRaises(stack.Held):
                stack.release_pins(release)

    def test_tracks_take_latest_or_a_frozen_version_and_nothing_else(self):
        self.assertEqual(stack.validate_tracks({'pi': 'latest', 'claude': '2.1.300'}), {'pi': 'latest', 'claude': '2.1.300'})
        for bad in ({'codex': 'latest'}, {'pi': 'newest'}, {'pi': 1}, ['pi']):
            with self.assertRaises(stack.Held):
                stack.validate_tracks(bad)
        # The release's version manifest stays numeric: older reconcilers validate it.
        pins = json.loads(Path(__file__).with_name('stack-versions.json').read_text())
        self.assertTrue(all(stack.re.fullmatch(r'\d+\.\d+\.\d+', v) for v in pins.values()))
        stack.validate_tracks(json.loads(Path(__file__).with_name('stack-tracks.json').read_text()))

    def test_track_target_follows_latest_freezes_or_falls_back_to_the_minimum(self):
        pins = {'pi': '1.8.0', 'pi-bolt': '1.4.0', 'claude': '2.1.337'}
        with patch.object(stack, 'upstream_answer', return_value=('1.9.0', None)) as latest:
            self.assertEqual(stack.track_target('pi', pins, {'pi': 'latest'}), '1.9.0')
            self.assertEqual(stack.track_target('pi', pins, {'pi': '1.7.5'}), '1.7.5')
            self.assertEqual(stack.track_target('pi', pins, {}), '1.8.0')
            latest.assert_called_once_with('pi')
        # An upstream behind the release's minimum still brings hosts up to it.
        with patch.object(stack, 'upstream_answer', return_value=('1.3.9', None)):
            self.assertEqual(stack.track_target('pi-bolt', pins, {'pi-bolt': 'latest'}), '1.4.0')

    def test_upstream_latest_is_cached_and_held_only_without_any_answer(self):
        with tempfile.TemporaryDirectory() as root, patch.object(stack, 'STATE', Path(root)):
            asked = []

            def answer(value):
                def latest():
                    asked.append(value)
                    if isinstance(value, Exception):
                        raise value
                    return value
                return latest

            with patch.dict(stack.LATEST, {'claude': answer(OSError('offline'))}):
                with self.assertRaisesRegex(stack.Held, 'unknown upstream'):
                    stack.upstream_latest('claude', now=1000)
            with patch.dict(stack.LATEST, {'claude': answer('2.1.341')}):
                self.assertEqual(stack.upstream_latest('claude', now=1000), '2.1.341')
            # Within three hours the cached answer is used without asking.
            with patch.dict(stack.LATEST, {'claude': answer('2.1.350')}):
                self.assertEqual(stack.upstream_latest('claude', now=1000 + stack.UPSTREAM_TTL - 1), '2.1.341')
            self.assertEqual(asked, [asked[0], '2.1.341'])
            # Stale and upstream unreachable (or nonsense): the last answer stands.
            for failure in (stack.Held('rate limited'), ''):
                with patch.dict(stack.LATEST, {'claude': answer(failure)}):
                    self.assertEqual(stack.upstream_latest('claude', now=1000 + stack.UPSTREAM_TTL + 1), '2.1.341')
            with patch.dict(stack.LATEST, {'claude': answer('2.1.350')}):
                self.assertEqual(stack.upstream_latest('claude', now=1000 + stack.UPSTREAM_TTL + 1), '2.1.350')

    def test_bolt_latest_reads_the_redirect_without_the_api(self):
        error = stack.urllib.error.HTTPError(
            'https://github.com/opensec-git/Pi-Bolt/releases/latest', 302, 'Found',
            {'Location': 'https://github.com/opensec-git/Pi-Bolt/releases/tag/bolt-v1.4.1'}, None)
        opener = type('Opener', (), {'open': lambda self, request, timeout: (_ for _ in ()).throw(error)})()
        with patch.object(stack.urllib.request, 'build_opener', return_value=opener):
            self.assertEqual(stack.latest_bolt(), '1.4.1')
        # Upstream renamed its tags from 1.5.1 on.
        error.headers = {'Location': 'https://github.com/opensec-git/Pi-Bolt/releases/tag/pi-bolt-v1.6.0'}
        with patch.object(stack.urllib.request, 'build_opener', return_value=opener):
            self.assertEqual(stack.latest_bolt(), '1.6.0')
        error.headers = {'Location': 'https://github.com/opensec-git/Pi-Bolt/releases/tag/v9'}
        with patch.object(stack.urllib.request, 'build_opener', return_value=opener), self.assertRaises(stack.Held):
            stack.latest_bolt()

    def test_bolt_release_tags_try_the_name_upstream_used_for_that_version_first(self):
        self.assertEqual(stack.bolt_tags('1.6.0'), ['pi-bolt-v1.6.0', 'bolt-v1.6.0'])
        self.assertEqual(stack.bolt_tags('1.5.0'), ['bolt-v1.5.0', 'pi-bolt-v1.5.0'])

    def test_an_unresolved_latest_is_held_as_stale_not_reported_ok(self):
        pins = {'pi': '1.8.0', 'pi-bolt': '1.4.0', 'claude': '2.1.337'}
        with tempfile.TemporaryDirectory() as root, patch.object(stack, 'STATE', Path(root)):
            with patch.dict(stack.LATEST, {'pi-bolt': lambda: '1.5.0'}):
                stack.upstream_latest('pi-bolt', now=1000)

            def unparsable():
                raise stack.Held('Pi-Bolt latest release names no pi-bolt-v or bolt-v tag: x')

            updated = []
            with patch.dict(stack.LATEST, {'pi-bolt': unparsable}), patch.object(stack.time, 'time', return_value=1000 + stack.UPSTREAM_TTL + 1):
                with self.assertRaisesRegex(stack.Held, r'1\.5\.0 \(target 1\.5\.0, latest\); stale: .*no pi-bolt-v or bolt-v tag'):
                    stack.update_tracked('pi-bolt', pins, {'pi-bolt': 'latest'}, lambda t: updated.append(t) or t)
            self.assertEqual(updated, ['1.5.0'], 'the cached target still applies; only the status is held')
            with patch.dict(stack.LATEST, {'pi-bolt': lambda: '1.6.0'}), patch.object(stack.time, 'time', return_value=1000 + stack.UPSTREAM_TTL + 2):
                self.assertEqual(stack.update_tracked('pi-bolt', pins, {'pi-bolt': 'latest'}, lambda t: t), '1.6.0 (target 1.6.0, latest)')

    def bolt_home(self, root):
        home = Path(root) / 'home'
        (home / '.local/bin').mkdir(parents=True)
        return home

    @staticmethod
    def fake_bolt(path, release):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!/bin/sh\necho 'Pi-Bolt {release}, Pi 1.10.0, test, JIT off'\n")
        path.chmod(0o755)

    def test_bolt_launcher_moves_to_a_newer_pi_bolt_update_installation(self):
        with tempfile.TemporaryDirectory() as root:
            home = self.bolt_home(root)
            prefix = stack.bolt_prefix()
            old, shared = home / '.pi-bolt/herdr-stack/bolt-v1.5.0/pi', home / f'.pi-bolt/{prefix}/pi'
            self.fake_bolt(old, '1.5.0')
            self.fake_bolt(shared, '1.6.0')
            exe = home / '.local/bin/pi-bolt'
            exe.symlink_to(old)
            with patch.multiple(stack, HOME=home, BIN=home / '.local/bin'), patch.object(stack, 'fetch_json', side_effect=AssertionError('no download')):
                self.assertIn('would point the launcher', stack.bolt(False, '1.6.0'))
                self.assertEqual(exe.resolve(), old.resolve())
                self.assertEqual(stack.bolt(True, '1.6.0'), f'1.6.0; launcher now runs {shared}')
                self.assertEqual(exe.resolve(), shared.resolve())
                self.assertEqual(stack.bolt(True, '1.6.0'), '1.6.0')

    def test_bolt_launcher_never_moves_to_an_older_installation(self):
        with tempfile.TemporaryDirectory() as root:
            home = self.bolt_home(root)
            prefix = stack.bolt_prefix()
            old, shared = home / '.pi-bolt/herdr-stack/bolt-v1.5.0/pi', home / f'.pi-bolt/{prefix}/pi'
            self.fake_bolt(old, '1.5.0')
            self.fake_bolt(shared, '1.4.9')
            exe = home / '.local/bin/pi-bolt'
            exe.symlink_to(old)
            with patch.multiple(stack, HOME=home, BIN=home / '.local/bin'):
                self.assertEqual(stack.bolt(True, '1.5.0'), '1.5.0')
                self.assertEqual(exe.resolve(), old.resolve())

    def test_bolt_installs_into_the_pi_bolt_update_directory_from_the_renamed_tag(self):
        with tempfile.TemporaryDirectory() as root:
            home = self.bolt_home(root)
            prefix = stack.bolt_prefix()
            shared = home / f'.pi-bolt/{prefix}'
            self.fake_bolt(shared / 'pi', '1.5.0')
            exe = home / '.local/bin/pi-bolt'
            exe.symlink_to(shared / 'pi')
            script = b"#!/bin/sh\necho 'Pi-Bolt 1.6.0, Pi 1.10.0, test, JIT off'\n"
            buffer = io.BytesIO()
            with tarfile.open(fileobj=buffer, mode='w:gz') as tar:
                info = tarfile.TarInfo(f'{prefix}/pi')
                info.size, info.mode = len(script), 0o755
                tar.addfile(info, io.BytesIO(script))
            archive = buffer.getvalue()
            asked = []

            def fetch_json(url):
                asked.append(url.rsplit('/', 1)[1])
                if url.endswith('/pi-bolt-v1.6.0'):
                    raise stack.urllib.error.HTTPError(url, 404, 'Not Found', {}, None)
                return {'assets': [{'name': f'{prefix}.tar.gz', 'size': len(archive),
                                    'digest': 'sha256:' + hashlib.sha256(archive).hexdigest()}]}

            downloaded = []

            def urlopen(url, timeout):
                downloaded.append(url)
                return io.BytesIO(archive)

            with patch.multiple(stack, HOME=home, BIN=home / '.local/bin', fetch_json=fetch_json), \
                    patch.object(stack.urllib.request, 'urlopen', urlopen), \
                    patch.object(stack.shutil, 'disk_usage', return_value=type('U', (), {'free': 10 * 1024**3})()):
                self.assertEqual(stack.bolt(True, '1.6.0'), '1.6.0')
            self.assertEqual(asked, ['pi-bolt-v1.6.0', 'bolt-v1.6.0'])
            self.assertIn('/download/bolt-v1.6.0/', downloaded[0])
            self.assertIn('Pi-Bolt 1.6.0', (shared / 'pi').read_text())
            self.assertIn('Pi-Bolt 1.5.0', (home / f'.pi-bolt/{prefix}.previous/pi').read_text(), 'kept for pi-bolt update --rollback')
            self.assertEqual(exe.resolve(), (shared / 'pi').resolve())
            self.assertFalse((home / '.pi-bolt/herdr-stack').exists())

    def test_a_newer_installed_harness_is_never_downgraded(self):
        with tempfile.TemporaryDirectory() as root:
            exe = Path(root) / 'claude'
            exe.write_text('')
            with patch.object(stack, 'BIN', Path(root)), patch.object(stack, 'run', return_value=b'2.1.345 (Claude Code)') as run:
                self.assertEqual(stack.harness(True, 'claude', '2.1.341', ['claude', 'install', '2.1.341']), '2.1.345')
                run.assert_called_once()
            with patch.object(stack, 'BIN', Path(root)), patch.object(stack, 'run', return_value=b'2.1.300 (Claude Code)'):
                self.assertEqual(stack.harness(False, 'claude', '2.1.341', ['claude']), 'would update to 2.1.341')

    def test_only_a_lock_that_vim_pack_extended_counts_as_regenerated(self):
        entry = {'rev': 'a' * 40, 'src': 'https://github.com/o/a'}
        committed = json.dumps({'plugins': {'a': entry}}).encode()
        extended = json.dumps({'plugins': {'a': entry, 'b': {'rev': 'b' * 40, 'src': 'https://github.com/o/b'}}}).encode()
        self.assertTrue(stack.lock_only_grew(committed, extended))
        for edited in ({'plugins': {'a': {**entry, 'rev': 'c' * 40}}}, {'plugins': {}}, {'plugins': {'a': entry}, 'v': 2}):
            self.assertFalse(stack.lock_only_grew(committed, json.dumps(edited).encode()))
        self.assertFalse(stack.lock_only_grew(committed, b'{"plugins": '))

    def test_dotfiles_restores_a_vim_pack_lock_only_to_unblock_a_fast_forward(self):
        entry = {'rev': 'a' * 40, 'src': 'https://github.com/o/a'}
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            upstream, config = root / 'upstream', root / 'config'
            sh = lambda *a, cwd=upstream: subprocess.run(['git', '-c', 'user.name=t', '-c', 'user.email=t@t', *a], cwd=cwd, check=True, capture_output=True)
            upstream.mkdir()
            sh('init', '-q', '-b', 'main')
            lock = upstream / 'nvim/nvim-pack-lock.json'
            lock.parent.mkdir()
            lock.write_text(json.dumps({'plugins': {'a': entry}}))
            sh('add', '.')
            sh('commit', '-qm', 'lock')
            sh('clone', '-q', str(upstream), str(config), cwd=root)
            lock.write_text(json.dumps({'plugins': {'a': entry, 'c': entry}}))
            sh('commit', '-qam', 'lock c')
            real_git = stack.git

            def git(*args, **kwargs):
                return b'https://github.com/king0980692/dotfile\n' if args[:2] == ('remote', 'get-url') else real_git(*args, **kwargs)

            working = config / stack.NVIM_LOCK
            with patch.multiple(stack, CONFIG=config, STATE=root / 'state', git=git):
                working.write_text(json.dumps({'plugins': {'a': {**entry, 'rev': 'b' * 40}}}))
                with self.assertRaisesRegex(stack.Held, 'overlap: nvim/nvim-pack-lock.json'):
                    stack.dotfiles(True)
                vim_pack = json.dumps({'plugins': {'a': entry, 'z': entry}})
                working.write_text(vim_pack)
                self.assertIn('would restore', stack.dotfiles(False))
                self.assertEqual(working.read_text(), vim_pack)
                head = stack.dotfiles(True)
                self.assertEqual(head, real_git('rev-parse', 'origin/main').strip().decode())
                self.assertIn('"c"', working.read_text())
                backups = list((root / 'state/backups').rglob('nvim-pack-lock.json'))
                self.assertEqual([b.read_text() for b in backups], [vim_pack])

    def test_plugins_move_to_the_committed_lock_and_keep_local_changes(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            sh = lambda *a, cwd: subprocess.run(['git', '-c', 'user.name=t', '-c', 'user.email=t@t', *a], cwd=cwd, check=True, capture_output=True).stdout.decode().strip()
            upstream = root / 'upstream'
            upstream.mkdir()
            sh('init', '-q', '-b', 'master', cwd=upstream)
            revs = []
            for n in range(2):
                (upstream / 'plugin.lua').write_text(str(n))
                sh('add', '.', cwd=upstream)
                sh('commit', '-qm', str(n), cwd=upstream)
                revs.append(sh('rev-parse', 'HEAD', cwd=upstream))
            pack = root / 'pack'
            for name in ('old', 'edited', 'current'):
                sh('clone', '-q', str(upstream), str(pack / name), cwd=root)
                sh('remote', 'set-url', 'origin', f'https://github.com/o/{name}.git', cwd=pack / name)
                sh('checkout', '-q', '--detach', revs[1] if name == 'current' else revs[0], cwd=pack / name)
            (pack / 'edited/plugin.lua').write_text('mine')
            config = root / 'config'
            config.mkdir()
            sh('init', '-q', '-b', 'main', cwd=config)
            lock = {name: {'rev': revs[1], 'src': f'https://github.com/o/{name}'} for name in ('old', 'edited', 'current', 'absent')}
            lock['../escape'] = {'rev': revs[1], 'src': 'https://github.com/o/x'}
            (config / 'nvim').mkdir()
            (config / stack.NVIM_LOCK).write_text(json.dumps({'plugins': lock}))
            sh('add', '.', cwd=config)
            sh('commit', '-qm', 'lock', cwd=config)
            sh('update-ref', 'refs/remotes/origin/main', 'HEAD', cwd=config)
            with patch.multiple(stack, CONFIG=config, NVIM_PACK=pack):
                with self.assertRaisesRegex(stack.Held, 'would move .*preserved: ../escape .*edited \\(local changes\\)'):
                    stack.nvim_plugins(False)
                self.assertEqual(sh('rev-parse', 'HEAD', cwd=pack / 'old'), revs[0])
                with self.assertRaisesRegex(stack.Held, '1 at lock; old ' + revs[0][:7] + '→' + revs[1][:7] + '; 1 not installed'):
                    stack.nvim_plugins(True)
                self.assertEqual(sh('rev-parse', 'HEAD', cwd=pack / 'old'), revs[1])
                self.assertEqual(sh('rev-parse', 'HEAD', cwd=pack / 'edited'), revs[0])
                self.assertEqual((pack / 'edited/plugin.lua').read_text(), 'mine')
                (pack / 'edited/plugin.lua').write_text('0')
                del lock['../escape']
                (config / stack.NVIM_LOCK).write_text(json.dumps({'plugins': lock}))
                sh('commit', '-qam', 'valid', cwd=config)
                sh('update-ref', 'refs/remotes/origin/main', 'HEAD', cwd=config)
                self.assertEqual(stack.nvim_plugins(True), f'4 locked: 2 at lock; edited {revs[0][:7]}→{revs[1][:7]}; 1 not installed')

    def test_mise_neovim_and_nightly_build_parsing(self):
        config = '[plugins]\nneovim = "https://x#y"\n\n[tools] # shared\nnode = "24"\nneovim = "nightly"\n'
        self.assertEqual(stack.mise_neovim(config), 'nightly')
        self.assertEqual(stack.mise_neovim('[tools]\n"neovim" = { version = "0.13.0" }\n'), '0.13.0')
        self.assertIsNone(stack.mise_neovim('[env]\nneovim = "nightly"\n'))
        self.assertEqual(stack.nightly_build('NVIM v0.14.0-dev-7+gce8cd8c45a\nBuild type: Release'), 'ce8cd8c45a')
        self.assertIsNone(stack.nightly_build('NVIM v0.13.0\n'))

    def test_upstream_nightly_reads_the_tag_and_keeps_the_last_answer(self):
        sha = 'ce8cd8c45a879d655e87234c019300baab80442c'
        with tempfile.TemporaryDirectory() as root, patch.object(stack, 'STATE', Path(root)):
            with patch.object(stack, 'run', side_effect=stack.Held('offline')), self.assertRaisesRegex(stack.Held, 'unknown upstream'):
                stack.upstream_nightly(now=1000)
            with patch.object(stack, 'run', return_value=f'{sha}\trefs/tags/nightly\n'.encode()):
                self.assertEqual(stack.upstream_nightly(now=1000), sha)
            with patch.object(stack, 'run', side_effect=AssertionError('cached')):
                self.assertEqual(stack.upstream_nightly(now=1000 + stack.UPSTREAM_TTL - 1), sha)
            with patch.object(stack, 'run', return_value=b'garbage'):
                self.assertEqual(stack.upstream_nightly(now=1000 + stack.UPSTREAM_TTL + 1), sha)

    def test_nightly_neovim_reinstalls_once_per_upstream_build_and_never_under_a_running_editor(self):
        target = 'ce8cd8c45a879d655e87234c019300baab80442c'
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            (root / 'mise').mkdir()
            (root / 'mise/config.toml').write_text('[tools]\nneovim = "nightly"\n')
            install = root / 'installs/neovim/nightly'
            state = {'build': '0123456789', 'after': 'ce8cd8c45a', 'installs': 0}

            def run(*argv, **kwargs):
                if argv[1:] == ('-C', stack.HOME, 'where', 'neovim@nightly'):
                    return str(install).encode()
                if argv[-1] == '--version':
                    return f"NVIM v0.14.0-dev-7+g{state['build']}\n".encode()
                if 'install' in argv:
                    state['installs'] += 1
                    state['build'] = state['after']
                    return b''
                raise AssertionError(argv)

            shared = lambda *args, **kwargs: b'[tools]\nneovim = "nightly"\n'
            with patch.multiple(stack, CONFIG=root, STATE=root / 'state', git=shared, run=run), \
                    patch.object(stack, 'upstream_nightly', return_value=target):
                self.assertEqual(stack.neovim(False), 'would reinstall nightly 0123456789→ce8cd8c45a')
                with patch.object(stack, 'processes_under', return_value=2):
                    self.assertIn('pending until 2 running nvim', stack.neovim(True))
                self.assertEqual(state['installs'], 0)
                with patch.object(stack, 'processes_under', return_value=0):
                    self.assertEqual(stack.neovim(True), 'updated nightly 0123456789→ce8cd8c45a')
                    self.assertEqual(stack.neovim(True), 'nightly ce8cd8c45a')
                    # The tag moved before its archives: one attempt, then held until it moves again.
                    state['build'] = state['after'] = '0123456789'
                    with self.assertRaisesRegex(stack.Held, 'got 0123456789'):
                        stack.neovim(True)
                    with self.assertRaisesRegex(stack.Held, 'waiting for the next nightly'):
                        stack.neovim(True)
                self.assertEqual(state['installs'], 2)
            pinned = lambda *args, **kwargs: b'[tools]\nneovim = "0.13.0"\n'
            with patch.multiple(stack, CONFIG=root, git=pinned):
                self.assertIn('0.13.0 from the shared mise config', stack.neovim(True))

    def test_machine_ids_and_shared_tool_names(self):
        self.assertEqual(stack.machine_id('Leonmbairm4.local'), 'leonmbairm4')
        self.assertEqual(stack.machine_id('Leon_mb_air'), 'leon-mb-air')
        self.assertEqual(stack.machine_id('--odd__name--.lan'), 'odd-name')
        config = '[plugins]\nnnn = "https://x"\n[tools] # shared\nbat = "latest"\n"npm:pyright" = "1"\n"github:a/b" = { version = "1" }\n# zig = "0"\n[settings]\nx = 1\n'
        self.assertEqual(stack.shared_tools(config), ['bat', 'npm:pyright', 'github:a/b'])

    def test_machine_skip_lists_are_read_per_machine(self):
        machines = '# note\n[machines.aa]\nlabel = "a"\ndisable = ["ffmpeg", "github:q/m"]\n\n[machines.bb]\nlabel = "b"\ndisable = []\n[machines.cc]\nlabel = "c"\n'
        self.assertEqual(stack.machine_disabled(machines, 'aa'), ['ffmpeg', 'github:q/m'])
        self.assertEqual(stack.machine_disabled(machines, 'bb'), [])
        self.assertEqual(stack.machine_disabled(machines, 'cc'), [])
        self.assertIsNone(stack.machine_disabled(machines, 'a'))
        with self.assertRaises(stack.Held):
            stack.machine_disabled('[machines.aa]\ndisable = [1, oops]\n', 'aa')

    def test_local_overrides_keep_every_other_line(self):
        self.assertEqual(stack.with_disabled('', ['b', 'a']), '# Host-specific differences from the shared mise config.\n[settings]\ndisable_tools = ["a", "b"]\n')
        mine = '# mine\n[settings]\nexperimental = true\ndisable_tools = ["old"] # was\n[env]\nX = "1"\n'
        self.assertEqual(stack.with_disabled(mine, []), '# mine\n[settings]\nexperimental = true\ndisable_tools = []\n[env]\nX = "1"\n')
        self.assertEqual(stack.with_disabled('[settings]\njobs = 2\n', ['a']), '[settings]\ndisable_tools = ["a"]\njobs = 2\n')
        self.assertEqual(stack.with_disabled('[env]\nX = "1"\n', ['a']), '[env]\nX = "1"\n[settings]\ndisable_tools = ["a"]\n')
        self.assertEqual(stack.local_disabled(mine), ['old'])
        with self.assertRaises(stack.Held):
            stack.with_disabled('[settings]\ndisable_tools = [\n  "a",\n]\n', [])

    def mise_host(self, root):
        home = Path(root)
        config = home / '.config'
        (config / 'mise').mkdir(parents=True)
        (home / 'bin').mkdir()
        (config / 'mise/config.toml').write_text('[tools]\nbat = "latest"\nffmpeg = "latest"\nbtop = "latest"\n')
        return home, config

    def test_mise_tools_applies_the_skip_list_installs_and_reports(self):
        listed = {
            'bat': [{'version': '0.1', 'installed': True}, {'version': '0.2', 'requested_version': 'latest', 'installed': True, 'source': {'path': 'x'}}],
            'ffmpeg': [{'version': '7', 'requested_version': 'latest', 'installed': False, 'source': {'path': 'x'}}],
            'stray': [{'version': '1', 'installed': True}],
        }
        with tempfile.TemporaryDirectory() as root:
            home, config = self.mise_host(root)
            (config / 'mise/machines.toml').write_text('[machines.box]\nlabel = "b"\ndisable = ["btop"]\n')
            calls = []

            def run(*argv, **_):
                calls.append([str(a) for a in argv][1:])
                return json.dumps(listed).encode() if 'ls' in argv else b''

            with patch.multiple(stack, HOME=home, CONFIG=config, STATE=home / 'state', BIN=home / 'bin', run=run), \
                    patch.object(stack.platform, 'node', return_value='Box.local'), \
                    patch.object(stack.shutil, 'disk_usage', return_value=type('D', (), {'free': 99 * 1024**3})()):
                # Outside the maintenance window nothing is installed, but the
                # skip list and the report still land.
                self.assertEqual(stack.mise_tools(True, False), 'pending mise install (maintenance window); 1 skipped on this machine')
                self.assertEqual(stack.local_disabled((config / 'mise/config.local.toml').read_text()), ['btop'])
                self.assertFalse(any('install' in call for call in calls))
                report = json.loads((config / 'mise/status/box.json').read_text())
                self.assertEqual(report['known'], ['bat', 'btop', 'ffmpeg'])
                self.assertEqual(report['disabled'], ['btop'])
                self.assertEqual(report['tools'], {
                    'bat': {'requested': 'latest', 'version': '0.2', 'installed': True},
                    'ffmpeg': {'requested': 'latest', 'version': '7', 'installed': False},
                })
                self.assertEqual(stack.mise_tools(True, True), 'shared tool list applied; 1 skipped on this machine')
                self.assertIn(['-C', str(home), 'install', '--jobs', '2'], calls)
                # The machine stops skipping btop: that one tool is installed
                # right away, with no maintenance window.
                calls.clear()
                (config / 'mise/machines.toml').write_text('[machines.box]\nlabel = "b"\ndisable = []\n')
                self.assertEqual(stack.mise_tools(True, False), 'shared tool list applied')
                self.assertIn(['-C', str(home), 'install', '--jobs', '2', 'btop'], calls)
                self.assertEqual(stack.local_disabled((config / 'mise/config.local.toml').read_text()), [])
                # A changed shared list waits for the window again.
                (config / 'mise/config.toml').write_text('[tools]\nbat = "latest"\nzig = "latest"\n')
                self.assertEqual(stack.mise_tools(True, False), 'pending mise install (maintenance window)')
                # A dry run changes nothing.
                (config / 'mise/machines.toml').write_text('[machines.box]\ndisable = ["zig"]\n')
                before = (config / 'mise/status/box.json').read_text()
                self.assertEqual(stack.mise_tools(False, False), 'pending mise install; 1 skipped on this machine')
                self.assertEqual(stack.local_disabled((config / 'mise/config.local.toml').read_text()), [])
                self.assertEqual((config / 'mise/status/box.json').read_text(), before)

    def test_a_machine_missing_from_the_machine_file_keeps_its_own_choices(self):
        with tempfile.TemporaryDirectory() as root:
            home, config = self.mise_host(root)
            local = '# mine\n[settings]\ndisable_tools = ["ffmpeg"]\n'
            (config / 'mise/config.local.toml').write_text(local)
            (config / 'mise/machines.toml').write_text('[machines.other]\ndisable = ["bat"]\n')
            with patch.multiple(stack, HOME=home, CONFIG=config, STATE=home / 'state', BIN=home / 'bin', run=lambda *a, **k: b'{}'), \
                    patch.object(stack.platform, 'node', return_value='box'):
                self.assertEqual(stack.mise_tools(True, False), 'pending mise install (maintenance window); 1 skipped on this machine')
                self.assertEqual((config / 'mise/config.local.toml').read_text(), local)
                self.assertEqual(json.loads((config / 'mise/status/box.json').read_text())['disabled'], ['ffmpeg'])

    def test_an_unchanged_report_is_rewritten_only_when_it_grows_old(self):
        with tempfile.TemporaryDirectory() as root:
            home, config = self.mise_host(root)
            with patch.multiple(stack, HOME=home, CONFIG=config, BIN=home / 'bin', run=lambda *a, **k: b'{}'):
                path = config / 'mise/status/box.json'
                self.assertTrue(stack.mise_report('box', '[tools]\nbat = "1"\n', [], now=1000))
                self.assertFalse(stack.mise_report('box', '[tools]\nbat = "1"\n', [], now=2000))
                self.assertEqual(json.loads(path.read_text())['reported_at'], 1000)
                self.assertFalse(stack.mise_report('box', '[tools]\nbat = "1"\n', [], now=1000 + 6 * 3600))
                self.assertEqual(json.loads(path.read_text())['reported_at'], 1000 + 6 * 3600)
                self.assertTrue(stack.mise_report('box', '[tools]\nbat = "1"\n', ['bat'], now=30000))


if __name__ == '__main__':
    unittest.main()
