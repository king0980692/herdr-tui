from __future__ import annotations

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
UPDATER = REPO_ROOT / "scripts" / "update.sh"


def prune_function() -> str:
    """`prune_backups` exactly as herdr-update defines it."""
    text = UPDATER.read_text()
    match = re.search(r"^prune_backups\(\) \{\n.*?^\}\n", text, re.M | re.S)
    if match is None:
        raise AssertionError("update.sh defines no prune_backups")
    return match.group(0)


@unittest.skipUnless(os.name == "posix", "herdr-update runs on POSIX hosts")
class PruneBackupsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory(prefix="herdr-update-test-")
        self.dir = Path(self.temp_dir.name)

    def tearDown(self) -> None:
        self.temp_dir.cleanup()

    def touch(self, name: str, age: int) -> Path:
        path = self.dir / name
        path.write_bytes(b"binary\n")
        stamp = 1_800_000_000 - age
        os.utime(path, (stamp, stamp))
        return path

    def prune(self, target: str) -> None:
        script = prune_function() + 'prune_backups "$1"\n'
        subprocess.run(
            ["/bin/sh", "-eu", "-c", script, "sh", str(self.dir / target)],
            check=True,
        )

    def test_keeps_only_the_newest_backup_and_drops_old_herdr_native_ones(self) -> None:
        self.touch("herdr-tui", 0)
        self.touch("herdr-tui.before-herdr-hc-20261206-aaaaaaaa", 300)
        self.touch("herdr-tui.before-herdr-hc-20261207-bbbbbbbb", 200)
        self.touch("herdr-tui.before-herdr-hc-20261208-cccccccc", 100)
        self.touch("herdr-native.before-herdr-hc-20261201-dddddddd", 50)
        self.touch("herdr-update", 400)
        (self.dir / "herdr-native").symlink_to("herdr-tui")
        link = self.dir / "herdr-tui.before-link"
        link.symlink_to("herdr-tui")

        self.prune("herdr-tui")

        self.assertEqual(
            sorted(path.name for path in self.dir.iterdir()),
            [
                "herdr-native",
                "herdr-tui",
                "herdr-tui.before-herdr-hc-20261208-cccccccc",
                "herdr-tui.before-link",
                "herdr-update",
            ],
        )

    def test_no_backups_is_not_an_error(self) -> None:
        self.touch("herdr-tui", 0)
        self.prune("herdr-tui")
        self.assertEqual([path.name for path in self.dir.iterdir()], ["herdr-tui"])


if __name__ == "__main__":
    unittest.main()
