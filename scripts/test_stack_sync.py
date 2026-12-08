import hashlib
import importlib.util
import io
import json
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

    def test_macos_core_holds_unsigned_companion_without_updating(self):
        tag = 'herdr-hc-20261207-000000ab'
        release = {'tag_name': tag, 'assets': [{'name': 'herdr-project-core-macos-aarch64.tar.gz', 'digest': 'sha256:' + '1' * 64}]}
        with tempfile.TemporaryDirectory() as root:
            home = Path(root)
            (home / 'hc').write_bytes(b'official core')
            with patch.multiple(stack, BIN=home, STATE=home), patch.object(stack, 'host_asset', return_value='herdr-tui-macos-aarch64'), patch.object(stack.platform, 'system', return_value='Darwin'), patch.object(stack, 'companion_archive', return_value=home), patch.object(stack, 'run', side_effect=stack.Held('invalid signature')) as run:
                for _ in range(2):
                    with self.assertRaisesRegex(stack.Held, 'retaining officially signed'):
                        stack.project_core(True, release)
                self.assertEqual((home / 'hc').read_bytes(), b'official core')
                run.assert_called_once()
                self.assertEqual(run.call_args.args[0], '/usr/bin/codesign')

    def test_release_pins_verify_digest_then_validate(self):
        data = json.dumps(stack.DEFAULT_PINS).encode()
        release = {'tag_name': 'herdr-hc-20261206-ea2ce204', 'assets': [{'name': 'stack-versions.json', 'digest': 'sha256:' + hashlib.sha256(data).hexdigest()}]}
        with patch.object(stack.urllib.request, 'urlopen', return_value=io.BytesIO(data)):
            self.assertEqual(stack.release_pins(release), stack.DEFAULT_PINS)
        with patch.object(stack.urllib.request, 'urlopen', return_value=io.BytesIO(b'{"injected":1}')):
            with self.assertRaises(stack.Held):
                stack.release_pins(release)


if __name__ == '__main__':
    unittest.main()
