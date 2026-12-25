import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from release_inventory import cargo_inventory, generated_paths, ros_inventory


class InventoryTests(unittest.TestCase):
    def test_cargo_license_files_and_missing_notices(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "LICENSE-MIT").write_text("fixture")
            (root / "NOTICE").write_text("fixture")
            (root / "LICENSES").mkdir()
            (root / "LICENSES" / "other.txt").write_text("fixture")
            (root / "terms.txt").write_text("fixture")
            info = {
                "packages": [
                    {"name": "app", "version": "0.1.0", "source": None},
                    {"name": "fixture", "version": "1.0.0", "source": "registry+x",
                     "manifest_path": str(root / "Cargo.toml"), "license": "MIT",
                     "license_file": "terms.txt"},
                ]
            }
            [result] = cargo_inventory(info)
            self.assertEqual(result["license_files"], ["LICENSE-MIT", "LICENSES/other.txt",
                                                       "NOTICE", "terms.txt"])

    def test_generated_paths_and_ros_package_ownership(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            package = root / "share" / "test_interfaces"
            source = package / "rust" / "src" / "msg.rs"
            source.parent.mkdir(parents=True)
            source.write_text("// fixture")
            (package / "package.xml").write_text(
                "<package><name>test_interfaces</name><version>1.0.0</version>"
                "<license>Apache-2.0</license></package>"
            )
            build = root / "build"
            interface = build / "ros-env-test" / "out" / "interfaces.rs"
            interface.parent.mkdir(parents=True)
            interface.write_text(f'include!( "{source}" ); include!("{source}");')
            self.assertEqual(generated_paths(build), [source])
            with patch("release_inventory.command", return_value=""):
                [result] = ros_inventory([source])
            self.assertEqual(result["name"], "test_interfaces")
            self.assertEqual(result["declared_licenses"], ["Apache-2.0"])
            self.assertEqual(result["unowned_sources"], ["rust/src/msg.rs"])

    def test_missing_generated_file_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            build = Path(temp)
            interface = build / "ros-env-test" / "out" / "interfaces.rs"
            interface.parent.mkdir(parents=True)
            interface.write_text('include!("/missing/fixture.rs");')
            with self.assertRaises(ValueError):
                generated_paths(build)


if __name__ == "__main__":
    unittest.main()
