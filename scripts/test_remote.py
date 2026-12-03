"""The detached verification launcher preserves arguments as data."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


class RemoteCommandTests(unittest.TestCase):
    def test_quotes_metacharacters_and_newlines_survive_the_remote_shell(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            ssh = bin_dir / "ssh"
            ssh.write_text(
                f"#!{sys.executable}\n"
                "import subprocess,sys\n"
                "sys.exit(subprocess.run(['/bin/bash','-c',sys.argv[-1]]).returncode)\n"
            )
            rsync = bin_dir / "rsync"
            rsync.write_text("#!/bin/sh\nexit 0\n")
            rust = root / "rust"
            tool = rust / "cargo/bin/cargo-mutants"
            tool.parent.mkdir(parents=True)
            tool.write_text("#!/bin/sh\nexit 0\n")
            for executable in (ssh, rsync, tool):
                executable.chmod(0o700)
            remote = root / "remote"
            out = root / "arguments.json"
            marker = root / "must-not-exist"
            args = [
                "Mirror<'a, D>::payload_gone",
                'double"quote',
                f"$(touch {marker})",
                f"`touch {marker}`",
                "line one\nline two",
                "a;b|c&d",
                "a\\b",
            ]
            env = os.environ.copy()
            env.update(
                PATH=str(bin_dir) + os.pathsep + env["PATH"],
                CTXDB_REMOTE="fake-host",
                CTXDB_REMOTE_DIR=str(remote),
                CTXDB_REMOTE_RUST=str(rust),
            )
            script = Path(__file__).resolve().parent / "remote.sh"
            result = subprocess.run(
                [
                    "bash", str(script), "run", "quoted", sys.executable, "-c",
                    "import json,sys; from pathlib import Path; "
                    "Path(sys.argv[1]).write_text(json.dumps(sys.argv[2:]))",
                    str(out), *args,
                ],
                env=env, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            rc = remote / "logs/quoted.rc"
            deadline = time.monotonic() + 15
            while not rc.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            self.assertTrue(rc.exists(), result.stdout + result.stderr)
            self.assertEqual(rc.read_text().strip(), "0")
            self.assertEqual(json.loads(out.read_text()), args)
            self.assertFalse(marker.exists())


if __name__ == "__main__":
    unittest.main()
