import hashlib
import json
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from release_package import copy_cargo_notices, copy_relative, copy_ros_notices, package_candidate, sha256, validate_elf_architecture


class PackageTests(unittest.TestCase):
    def test_archive_contains_exact_binary_and_notices(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            repo = root / "repo"
            supplement = repo / "packaging/licenses"
            supplement.mkdir(parents=True)
            (supplement / "README.md").write_text("provenance")
            upstream = supplement / "ros-upstream"
            upstream.mkdir()
            (upstream / "LICENSE-Apache").write_text("upstream text")
            (upstream / "manifest.json").write_text(json.dumps({
                "test_interfaces@1.0.0": {"declared_licenses": ["Apache-2.0"], "files": [{
                    "file": "LICENSE-Apache", "sha256": sha256(upstream / "LICENSE-Apache"),
                }]},
            }))
            (repo / "LICENSE").write_text("application license")
            (repo / "Cargo.lock").write_text("lock")
            crate = root / "crate"
            crate.mkdir()
            (crate / "LICENSE-MIT").write_text("MIT text")
            (crate / "nested").mkdir()
            (crate / "nested/NOTICE").write_text("nested notice")
            binary = root / "exe"
            binary.write_bytes(b"\x7fELF\x02\x01\x01" + b"\0" * 11 + (62).to_bytes(2, "little") + b"fixture")
            ros = root / "test_interfaces"
            ros.mkdir()
            source = ros / "msg.rs"
            source.write_text("// fixture")
            (ros / "package.xml").write_text(
                "<package><name>test_interfaces</name><version>1.0.0</version>"
                "<license>Apache-2.0</license></package>"
            )
            copyright = root / "copyright"
            copyright.write_text("ROS copyright and license text")
            inventory = [{
                "name": "test_interfaces", "version": "1.0.0",
                "sources": ["msg.rs"], "declared_licenses": ["Apache-2.0"],
                "debian_packages": {"ros-test-interfaces": {"version": "1.0.0",
                                                           "copyright_file": str(copyright)}},
                "unowned_sources": [], "license_files": [],
            }]
            build = root / "build"
            build.mkdir()
            interfaces = build / "ros-env-test/out/interfaces.rs"
            interfaces.parent.mkdir(parents=True)
            interfaces.write_text(f'include!("{source}");')
            metadata = {"packages": [
                {"name": "anbai", "version": "0.1.0", "source": None},
                {"name": "fixture", "version": "1.0.0", "source": "registry+x",
                 "manifest_path": str(crate / "Cargo.toml"), "license": "MIT"},
            ]}
            out = root / "out"
            out.mkdir()
            with patch("release_package.ros_inventory", return_value=inventory):
                archive = package_candidate(metadata, build, binary, repo, out, "jazzy", "amd64",
                                            "ros@example", "abc")
                with tarfile.open(archive) as tar:
                    prefix = "anbai-0.1.0-ros-jazzy-linux-amd64/"
                    self.assertEqual(tar.extractfile(prefix + "anbai").read(), binary.read_bytes())
                    self.assertEqual(tar.getmember(prefix + "anbai").mode, 0o755)
                    self.assertEqual(tar.extractfile(prefix + "THIRD_PARTY/cargo/fixture-1.0.0/crate/nested/NOTICE").read(),
                                     b"nested notice")
                    self.assertEqual(tar.extractfile(prefix + "THIRD_PARTY/ros/test_interfaces/debian/ros-test-interfaces/copyright").read(),
                                     copyright.read_bytes())
                    self.assertEqual(tar.extractfile(prefix + "THIRD_PARTY/ros-upstream/LICENSE-Apache").read(),
                                     b"upstream text")
                    self.assertIn("test_interfaces@1.0.0", json.loads(
                        tar.extractfile(prefix + "THIRD_PARTY/ros-upstream/manifest.json").read()))
                    manifest = json.loads(tar.extractfile(prefix + "LICENSE-INVENTORY.json").read())
                    for path, digest in manifest["notice_files"].items():
                        self.assertEqual(hashlib.sha256(tar.extractfile(prefix + path).read()).hexdigest(),
                                         digest)
                self.assertEqual((out / "archive.sha256").read_text().split()[0], sha256(archive))
                with self.assertRaises(ValueError):
                    package_candidate(metadata, build, binary, repo, out, "jazzy", "amd64", "ros@example", "abc")

                arm_out = root / "arm-out"
                arm_out.mkdir()
                binary.write_bytes(b"\x7fELF\x02\x01\x01" + b"\0" * 11 + (183).to_bytes(2, "little") + b"fixture")
                with self.assertRaisesRegex(ValueError, "architecture"):
                    package_candidate(metadata, build, binary, repo, arm_out, "jazzy", "amd64", "ros@example", "abc")
                arm_archive = package_candidate(metadata, build, binary, repo, arm_out, "jazzy", "arm64", "ros@example", "abc")
                self.assertEqual(arm_archive.name, "anbai-0.1.0-ros-jazzy-linux-arm64.tar.gz")
                with tarfile.open(arm_archive) as tar:
                    prefix = "anbai-0.1.0-ros-jazzy-linux-arm64/"
                    self.assertEqual(tar.extractfile(prefix + "anbai").read(), binary.read_bytes())
                    info = json.loads(tar.extractfile(prefix + "BUILD-INFO.json").read())
                    self.assertEqual(info["architecture"], "arm64")
                    self.assertEqual(info["source_commit"], "abc")
                    self.assertEqual(info["executable_sha256"], sha256(binary))

    def test_native_elf_architectures(self):
        with tempfile.TemporaryDirectory() as temp:
            binary = Path(temp) / "anbai"
            for arch, machine, other in (("amd64", 62, "arm64"), ("arm64", 183, "amd64")):
                binary.write_bytes(b"\x7fELF\x02\x01\x01" + b"\0" * 11 + machine.to_bytes(2, "little"))
                validate_elf_architecture(binary, arch)
                with self.assertRaisesRegex(ValueError, "architecture"):
                    validate_elf_architecture(binary, other)
            binary.write_bytes(b"not ELF")
            with self.assertRaises(ValueError):
                validate_elf_architecture(binary, "amd64")

    def test_missing_crate_license_fails(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            metadata = {"packages": [
                {"name": "fixture", "version": "1.0.0", "source": "registry+x",
                 "manifest_path": str(root / "Cargo.toml"), "license": "MIT"},
            ]}
            with self.assertRaisesRegex(ValueError, "unreviewed missing crate license"):
                copy_cargo_notices(metadata, root, root / "out")

    def test_unowned_ros_source_fails(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "package.xml").write_text("<package><name>test</name></package>")
            source = root / "msg.rs"
            source.write_text("fixture")
            (root / "manifest.json").write_text("{}")
            with patch("release_package.ros_inventory", return_value=[
                {"name": "test", "unowned_sources": ["msg.rs"]},
            ]):
                with self.assertRaisesRegex(ValueError, "incomplete ROS"):
                    copy_ros_notices([source], root / "out", root)

    def test_unreviewed_version_fails(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "package.xml").write_text("<package><name>test</name></package>")
            (root / "manifest.json").write_text("{}")
            source = root / "msg.rs"
            source.write_text("fixture")
            with patch("release_package.ros_inventory", return_value=[
                {"name": "test", "version": "2.0.0", "unowned_sources": [],
                 "declared_licenses": ["BSD"], "debian_packages": {"pkg": {}}},
            ]):
                with self.assertRaisesRegex(ValueError, "unreviewed ROS license version"):
                    copy_ros_notices([source], root / "out", root)

    def test_path_traversal_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            with self.assertRaisesRegex(ValueError, "invalid relative"):
                copy_relative(root, "../LICENSE", root / "out")


if __name__ == "__main__":
    unittest.main()
