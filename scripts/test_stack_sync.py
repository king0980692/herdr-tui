import hashlib
import importlib.util
import io
import json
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

    def test_paths_conflict_when_a_directory_is_replaced(self):
        self.assertTrue(stack.touched(b'mise/config.toml/local', [b'mise/config.toml']))
        self.assertTrue(stack.touched(b'agents', [b'agents/new.sh']))
        self.assertFalse(stack.touched(b'mise/config.local.toml', [b'mise/config.toml']))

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
