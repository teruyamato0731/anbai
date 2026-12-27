"""Exercise release candidate verification without GitHub, Docker or publishers."""
import io
import json
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import prepare_ci as ci

COMMIT = "1" * 40
VERSION = "0.1.1"
RUN_ID = 123
IMAGE = "ros@sha256:" + "2" * 64


def make_candidate(repo, distro, arch, *, source=COMMIT, machine=None,
                   bad_notice=False, bad_internal_info=False):
    root = f"anbai-{VERSION}-ros-{distro}-linux-{arch}"
    executable = bytearray(20)
    executable[:7] = b"\x7fELF\x02\x01\x01"
    executable[18:20] = (machine or {"amd64": 62, "arm64": 183}[arch]).to_bytes(2, "little")
    binary = bytes(executable)
    notice = b"Example notice\n"
    info = json.dumps({"version": VERSION, "source_commit": source,
                       "architecture": arch, "ros_distribution": distro,
                       "ros_image": IMAGE, "executable_sha256": ci.digest(binary)}).encode()
    inventory = json.dumps({
        "cargo_dependencies": ["crate"], "generated_ros_interfaces": ["interface"],
        "notice_files": {"THIRD_PARTY/notice": ci.digest(notice)},
    }).encode()
    archive = io.BytesIO()
    with tarfile.open(fileobj=archive, mode="w:gz") as t:
        files = {
            "anbai": binary, "BUILD-INFO.json": b"{}" if bad_internal_info else info,
            "LICENSE-INVENTORY.json": inventory, "LICENSE": (repo / "LICENSE").read_bytes(),
            "Cargo.lock": (repo / "Cargo.lock").read_bytes(), "README.txt": b"README\n",
            "THIRD_PARTY/notice": b"modified" if bad_notice else notice,
        }
        for name, data in files.items():
            member = tarfile.TarInfo(f"{root}/{name}")
            member.size = len(data)
            member.mode = 0o755 if name == "anbai" else 0o644
            t.addfile(member, io.BytesIO(data))
    tar = archive.getvalue()
    data = io.BytesIO()
    with zipfile.ZipFile(data, "w") as z:
        z.writestr(root + ".tar.gz", tar)
        z.writestr("archive.sha256", f"{ci.digest(tar)}  {root}.tar.gz\n")
        z.writestr("binary.sha256", f"{ci.digest(binary)}  anbai\n")
        z.writestr("build-info.json", info)
        z.writestr("license-inventory.json", inventory)
        z.writestr("ros-image", IMAGE + "\n")
    raw = data.getvalue()
    return raw, {"name": ci.artifact_name(distro, arch), "digest": "sha256:" + ci.digest(raw)}


class PrepareTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name)
        (self.repo / "Cargo.lock").write_text("lock")
        (self.repo / "LICENSE").write_text("license")
        (self.repo / "Cargo.toml").write_text(f'[package]\nversion = "{VERSION}"\n')
        notes = self.repo / "packaging/release-notes"
        notes.mkdir(parents=True)
        (notes / f"v{VERSION}.md").write_text("Release notes\n")
        self.run = {
            "id": RUN_ID, "run_attempt": 1, "path": ci.WORKFLOW,
            "head_branch": "main", "head_sha": COMMIT, "event": "workflow_dispatch",
            "status": "completed", "conclusion": "success",
            "repository": {"full_name": ci.REPOSITORY},
            "head_repository": {"full_name": ci.REPOSITORY},
        }
        self.artifacts = []
        self.content = {}
        for i, (d, a) in enumerate((d, a) for d in ci.DISTRIBUTIONS for a in ci.ARCHITECTURES):
            data, artifact = make_candidate(self.repo, d, a)
            artifact.update(id=i + 1, expired=False)
            self.artifacts.append(artifact)
            self.content[i + 1] = data

    def git(self, _, *args):
        if args == ("branch", "--show-current"):
            return "main"
        if args == ("status", "--porcelain"):
            return ""
        if args[0] == "rev-parse":
            return COMMIT
        if args == ("fetch", "origin", "main"):
            return ""
        raise AssertionError(args)

    def gh(self, _, endpoint):
        if endpoint.endswith(f"/runs/{RUN_ID}"):
            return json.dumps(self.run).encode()
        if "/artifacts?" in endpoint:
            return json.dumps({"total_count": len(self.artifacts), "artifacts": self.artifacts}).encode()
        if endpoint.endswith("/zip"):
            return self.content[int(endpoint.split("/")[-2])]
        raise AssertionError(endpoint)

    def prepare(self):
        with patch.object(ci, "git", side_effect=self.git), patch.object(ci, "gh", side_effect=self.gh):
            return ci.prepare(self.repo, RUN_ID)

    def test_success_and_no_overwrite(self):
        out = self.prepare()
        self.assertEqual(len(list(out.glob("*.tar.gz"))), 4)
        self.assertEqual((out / "source-commit").read_text().strip(), COMMIT)
        for line in (out / "SHA256SUMS").read_text().splitlines():
            sha, name = line.split()
            self.assertEqual(ci.digest((out / name).read_bytes()), sha)
        self.assertEqual(json.loads((out / "source-run.json").read_text())["run_id"], RUN_ID)
        self.assertEqual(len(list((out / "audit").iterdir())), 4)
        with self.assertRaisesRegex(ValueError, "overwrite"):
            self.prepare()

    def test_reject_wrong_run(self):
        for key, value in (("event", "pull_request"), ("head_sha", "0" * 40),
                           ("conclusion", "failure"), ("head_branch", "feature"),
                           ("path", ".github/workflows/ci.yml")):
            with self.subTest(key=key):
                original = self.run[key]
                self.run[key] = value
                with self.assertRaises(ValueError):
                    self.prepare()
                self.run[key] = original

    def test_reject_missing_or_expired_artifacts(self):
        self.artifacts[0]["expired"] = True
        with self.assertRaisesRegex(ValueError, "expired"):
            self.prepare()
        self.artifacts.pop()
        with self.assertRaisesRegex(ValueError, "four"):
            self.prepare()

    def test_reject_corrupt_zip_and_bad_metadata(self):
        data = self.content[1] + b"bad"
        with self.assertRaisesRegex(ValueError, "ZIP digest"):
            ci.verify_candidate(data, self.artifacts[0], VERSION, COMMIT, "jazzy", "amd64", self.repo)
        cases = (
            ({"source": "0" * 40}, "identity"),
            ({"machine": 183}, "architecture"),
            ({"bad_notice": True}, "Notice checksum"),
            ({"bad_internal_info": True}, "Internal build-info"),
        )
        for kwargs, message in cases:
            with self.subTest(kwargs=kwargs):
                raw, artifact = make_candidate(self.repo, "jazzy", "amd64", **kwargs)
                with self.assertRaisesRegex(ValueError, message):
                    ci.verify_candidate(raw, artifact, VERSION, COMMIT, "jazzy", "amd64", self.repo)

    def test_failed_candidate_does_not_leave_release_output(self):
        self.content[4] += b"corruption"
        with self.assertRaisesRegex(ValueError, "ZIP digest"):
            self.prepare()
        self.assertFalse((self.repo / "target/release-packages" / f"v{VERSION}").exists())


if __name__ == "__main__":
    unittest.main()
