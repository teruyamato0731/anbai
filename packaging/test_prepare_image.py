"""Test the carrier context against the same release archive format."""
import io
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

from prepare_ci import digest
from prepare_image import prepare_context
from test_release_prepare import COMMIT, VERSION, make_candidate


class ImageTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name)
        (self.repo / "Cargo.lock").write_text("lock")
        (self.repo / "LICENSE").write_text("license")
        (self.repo / "Cargo.toml").write_text(f'[package]\nversion = "{VERSION}"\n')
        self.archive = self.repo / f"anbai-{VERSION}-ros-jazzy-linux-amd64.tar.gz"
        self.checksums = self.repo / "SHA256SUMS"
        self.output = self.repo / "context"

    def fixture(self, **kwargs):
        raw, _ = make_candidate(self.repo, "jazzy", "amd64", **kwargs)
        with zipfile.ZipFile(io.BytesIO(raw)) as candidate:
            self.archive.write_bytes(candidate.read(self.archive.name))
            self.checksums.write_bytes(candidate.read("archive.sha256"))

    def prepare(self):
        return prepare_context(self.repo, self.archive, self.checksums, self.output,
                               VERSION, COMMIT, "jazzy", "amd64")

    def test_verified_context(self):
        self.fixture()
        info = self.prepare()
        self.assertEqual(digest((self.output / "anbai").read_bytes()), info["executable_sha256"])
        self.assertEqual((self.output / "anbai").stat().st_mode & 0o777, 0o755)
        self.assertEqual((self.output / "notices/LICENSE").read_bytes(), (self.repo / "LICENSE").read_bytes())
        self.assertEqual((self.output / "notices/THIRD_PARTY/notice").read_text(), "Example notice\n")
        self.assertEqual({p.name for p in self.output.iterdir()}, {"anbai", "notices"})
        with self.assertRaises(FileExistsError):
            self.prepare()

    def test_reject_tampered_archive_or_duplicate_checksum(self):
        self.fixture()
        line = self.checksums.read_text()
        self.checksums.write_text(line + line)
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.prepare()
        self.checksums.write_text(line)
        self.archive.write_bytes(self.archive.read_bytes() + b"corruption")
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.prepare()
        self.assertFalse(self.output.exists())

    def test_reject_unsafe_archive_members(self):
        self.fixture()
        root = self.archive.name.removesuffix(".tar.gz")
        for member_name, kind in ((f"{root}/../escape", tarfile.REGTYPE),
                                  (f"{root}/link", tarfile.SYMTYPE)):
            with self.subTest(member_name=member_name):
                raw = io.BytesIO()
                with tarfile.open(fileobj=raw, mode="w:gz") as tar:
                    member = tarfile.TarInfo(member_name)
                    member.type = kind
                    member.linkname = "/etc/passwd"
                    tar.addfile(member)
                self.archive.write_bytes(raw.getvalue())
                self.checksums.write_text(f"{digest(raw.getvalue())}  {self.archive.name}\n")
                with self.assertRaisesRegex(ValueError, "Unexpected TAR"):
                    self.prepare()
                self.assertFalse(self.output.exists())

    def test_reject_invalid_metadata_arch_and_license_even_with_matching_checksum(self):
        for kwargs in ({"source": "0" * 40}, {"machine": 183}, {"bad_notice": True}):
            with self.subTest(kwargs=kwargs):
                self.fixture(**kwargs)
                with self.assertRaises(ValueError):
                    self.prepare()
                self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
