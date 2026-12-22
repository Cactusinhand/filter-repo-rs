"""Exercise the local release helpers without installing cross or calling Docker."""
import os
from pathlib import Path
import platform
import subprocess
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent


@unittest.skipUnless(os.name == "posix", "Bash release helpers")
class ReleaseScripts(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.release = self.root / "target/releases"
        self.release.mkdir(parents=True)
        self.env = dict(os.environ, PATH=f"{self.root}{os.pathsep}{os.environ['PATH']}")

    def executable(self, path, body):
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o755)

    def invoke(self, script, *args):
        return subprocess.run(
            ["bash", SCRIPTS / script, *args],
            cwd=self.root,
            env=self.env,
            text=True,
            capture_output=True,
            timeout=20,
        )

    def test_empty_or_unrelated_directory_is_not_a_success(self):
        for name in [None, "filter-repo-rs-x86_64-unknown-linux-gnu.tar.gz"]:
            if name:
                (self.release / name).write_text("archive")
            out = self.invoke("verify-build.sh")
            self.assertNotEqual(out.returncode, 0, out.stdout)

    def test_rejects_empty_or_non_executable_files_without_changing_permissions(self):
        binary = self.release / "filter-repo-rs-x86_64-unknown-linux-gnu"
        for contents in (b"", b"missing executable mode"):
            binary.write_bytes(contents)
            binary.chmod(0o644)
            out = self.invoke("verify-build.sh")
            self.assertNotEqual(out.returncode, 0, out.stdout)
            self.assertEqual(binary.stat().st_mode & 0o777, 0o644)

    def test_native_help_is_executed_and_failure_reaches_the_summary(self):
        arch = {"arm64": "aarch64"}.get(platform.machine(), platform.machine())
        system = "apple-darwin" if platform.system() == "Darwin" else "unknown-linux-gnu"
        native = self.release / f"filter-repo-rs-{arch}-{system}"
        windows = self.release / "filter-repo-rs.exe-x86_64-pc-windows-msvc"
        windows.write_bytes(b"cross-built artifact")
        for status in (0, 1):
            self.executable(native, f'echo "$@" > invoked; exit {status}')
            out = self.invoke("verify-build.sh")
            self.assertEqual(out.returncode, status, out.stdout + out.stderr)
            self.assertIn("Total: 2", out.stdout)
            self.assertIn(f"Failed: {status}", out.stdout)
            self.assertEqual((self.root / "invoked").read_text().strip(), "--help")
            self.assertFalse(os.access(windows, os.X_OK))

    def test_cross_build_requires_all_requested_artifacts(self):
        self.executable(self.root / "cargo", "exit 1")
        self.executable(
            self.root / "cross",
            """case "$3" in
  missing) exit 0 ;;
  failed) exit 1 ;;
esac
mkdir -p "target/$3/release"
echo executable > "target/$3/release/filter-repo-rs"
""",
        )
        for target in ("missing", "failed"):
            out = self.invoke("build-cross.sh", "x86_64-unknown-linux-gnu", target)
            self.assertNotEqual(out.returncode, 0, out.stdout)
            self.assertIn("1/2 succeeded", out.stdout)
        out = self.invoke("build-cross.sh", "x86_64-unknown-linux-gnu")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("1/1 succeeded", out.stdout)
        self.assertTrue((self.release / "filter-repo-rs-x86_64-unknown-linux-gnu").is_file())
        self.executable(self.root / "rsync", "exit 1")
        out = self.invoke("build-cross.sh", "x86_64-unknown-linux-gnu")
        self.assertNotEqual(out.returncode, 0, out.stdout)
        self.assertIn("0/1 succeeded", out.stdout)


if __name__ == "__main__":
    unittest.main()
