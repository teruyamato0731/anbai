"""Inventory Rust dependencies and installed ROS interface sources in a release build."""
import json
import re
import subprocess
import sys
from pathlib import Path
from xml.etree import ElementTree


def license_files(root):
    prefixes = ("license", "licence", "copying", "notice", "copyright", "unlicense")
    files = []
    for entry in root.iterdir():
        if entry.name.lower().startswith(prefixes):
            if entry.is_file():
                files.append(entry.name)
            elif entry.is_dir():
                files.extend(str(p.relative_to(root)) for p in entry.rglob("*") if p.is_file())
    return sorted(files)


def cargo_inventory(metadata):
    packages = []
    for package in metadata["packages"]:
        if not package.get("source"):  # the local application
            continue
        root = Path(package["manifest_path"]).parent
        files = set(license_files(root))
        if package.get("license_file"):
            path = root / package["license_file"]
            if path.is_file():
                files.add(package["license_file"])
        packages.append({
            "name": package["name"],
            "version": package["version"],
            "license": package.get("license"),
            "license_files": sorted(files),
        })
    return sorted(packages, key=lambda p: (p["name"], p["version"]))


def generated_paths(build):
    # ros-env records exactly the generated Rust files it includes in interfaces.rs.
    interfaces = list(build.glob("ros-env-*/out/interfaces.rs"))
    if len(interfaces) != 1:
        raise ValueError(f"expected one ros-env interfaces.rs, found {len(interfaces)}")
    includes = set(re.findall(r'include!\s*\(\s*"([^"]+)"\s*\)', interfaces[0].read_text()))
    if not includes:
        raise ValueError("no generated ROS interfaces found")
    paths = sorted(Path(p) for p in includes)
    if any(not p.is_absolute() or not p.is_file() for p in paths):
        raise ValueError("missing or non-absolute generated ROS source")
    return paths


def command(*args):
    result = subprocess.run(args, text=True, capture_output=True, check=False)
    return result.stdout.strip() if result.returncode == 0 else ""


def ros_inventory(paths):
    result = {}
    for path in paths:
        manifest = next((p / "package.xml" for p in path.parents if (p / "package.xml").is_file()), None)
        if manifest is None:
            raise ValueError(f"missing ROS package.xml for {path}")
        root = manifest.parent
        if root not in result:
            xml = ElementTree.parse(manifest)
            result[root] = {
                "name": xml.findtext("name"),
                "version": xml.findtext("version"),
                "declared_licenses": [e.text for e in xml.findall("license")],
                "sources": [],
                "debian_packages": {},
                "license_files": license_files(root),
                "unowned_sources": [],
            }
        item = result[root]
        source = str(path.relative_to(root))
        item["sources"].append(source)
        # Match the installed generated file itself, not a guessed distro package name.
        owners = command("dpkg-query", "-S", str(path))
        if not owners:
            item["unowned_sources"].append(source)
        for line in owners.splitlines():
            names, sep, _ = line.partition(": ")
            if not sep:
                continue
            for name in names.split(", "):
                doc = Path("/usr/share/doc") / name.split(":")[0] / "copyright"
                item["debian_packages"][name] = {
                    "version": command("dpkg-query", "-W", "-f=${Version}", name),
                    "copyright_file": str(doc) if doc.is_file() else None,
                }
    return sorted(result.values(), key=lambda p: p["name"])


def main():
    if len(sys.argv) != 3:
        raise SystemExit("usage: release_inventory.py CARGO_METADATA RELEASE_BUILD_DIR")
    metadata = json.loads(Path(sys.argv[1]).read_text())
    inventory = {
        "cargo_dependencies": cargo_inventory(metadata),
        "generated_ros_interfaces": ros_inventory(generated_paths(Path(sys.argv[2]))),
    }
    json.dump(inventory, sys.stdout, indent=2, sort_keys=True)
    print()


if __name__ == "__main__":
    main()
