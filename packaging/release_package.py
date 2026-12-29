"""Build a local release candidate with dependency notices; do not publish it."""
import argparse
import hashlib
import json
import re
import shutil
import tarfile
import tempfile
from pathlib import Path
from xml.etree import ElementTree

from release_inventory import cargo_inventory, generated_paths, license_files, ros_inventory


def copy_document(source, target):
    if not source.is_file() or source.stat().st_size == 0:
        raise ValueError(f"missing or empty licensing material: {source}")
    if target.exists():
        raise ValueError(f"duplicate licensing material: {target}")
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)


def copy_relative(root, relative, target):
    relative = Path(relative)
    if relative.is_absolute() or ".." in relative.parts:
        raise ValueError(f"invalid relative license path: {relative}")
    root = root.resolve()
    source = (root / relative).resolve()
    if not source.is_relative_to(root):
        raise ValueError(f"licensing material escapes source directory: {relative}")
    copy_document(source, target / relative)


def nested_license_files(root):
    """Include nested legal documents as well as standard Cargo root files."""
    pattern = re.compile(r"^(license|licence|notice|copyright|copying|unlicense)(?:[-_.].*|$)", re.I)
    return {str(p.relative_to(root)) for p in root.rglob("*")
            if p.is_file() and pattern.match(p.name) and p.suffix not in {".rs", ".c", ".h"}}


def copy_cargo_notices(metadata, repo, destination):
    supplement = repo / "packaging/licenses"
    packages = {(p["name"], p["version"]): p for p in metadata["packages"] if p.get("source")}
    inventory = cargo_inventory(metadata)
    for record in inventory:
        key = record["name"], record["version"]
        package = packages[key]
        root = Path(package["manifest_path"]).parent
        if not record["license"]:
            raise ValueError(f"missing license declaration: {key}")
        target = destination / "cargo" / "-".join(key)
        files = set(record["license_files"]) | nested_license_files(root)
        for relative in sorted(files):
            copy_relative(root, relative, target / "crate")
        extra = supplement / "-".join(key)
        extra_files = sorted(p for p in extra.iterdir() if p.is_file()) if extra.is_dir() else []
        for file in extra_files:
            copy_document(file, target / "supplemental" / file.name)
        if not files and not extra_files:
            raise ValueError(f"unreviewed missing crate license: {key}")
    copy_document(supplement / "README.md", destination / "SUPPLEMENTAL-PROVENANCE.md")
    return inventory


def copy_ros_notices(paths, destination, upstream):
    inventory = ros_inventory(paths)
    reviewed = json.loads((upstream / "manifest.json").read_text())
    used = {}
    copied = set()
    upstream_target = destination / "ros-upstream"
    root_by_name = {}
    for path in paths:
        root = next(p for p in path.parents if (p / "package.xml").is_file())
        package_name = ElementTree.parse(root / "package.xml").findtext("name")
        if package_name in root_by_name and root_by_name[package_name] != root:
            raise ValueError(f"multiple ROS source roots for {package_name}")
        root_by_name[package_name] = root
    for record in inventory:
        if record["unowned_sources"] or not record["debian_packages"] or not record["declared_licenses"]:
            raise ValueError(f"incomplete ROS licensing inventory: {record['name']}")
        key = f"{record['name']}@{record['version']}"
        material = reviewed.get(key)
        if not material or material["declared_licenses"] != record["declared_licenses"]:
            raise ValueError(f"unreviewed ROS license version: {key}")
        if not material["files"] or not any(f["file"].startswith("LICENSE") for f in material["files"]):
            raise ValueError(f"missing upstream license text: {key}")
        for document in material["files"]:
            filename = document["file"]
            if Path(filename).name != filename:
                raise ValueError(f"invalid upstream notice filename: {filename}")
            if sha256(upstream / filename) != document["sha256"]:
                raise ValueError(f"upstream notice digest mismatch: {filename}")
            if filename not in copied:
                copy_document(upstream / filename, upstream_target / filename)
                copied.add(filename)
        used[key] = material
        target = destination / "ros" / record["name"]
        root = root_by_name[record["name"]]
        copy_document(root / "package.xml", target / "package.xml")
        for relative in license_files(root):
            copy_relative(root, relative, target / "package")
        for name, package in record["debian_packages"].items():
            if not package["version"] or not package["copyright_file"]:
                raise ValueError(f"missing Debian copyright: {name}")
            copyright = Path(package["copyright_file"])
            copy_document(copyright, target / "debian" / name / "copyright")
            # Debian copyright files can refer to shared, installed license texts.
            for filename in sorted(set(re.findall(r"/usr/share/common-licenses/([A-Za-z0-9.+_-]+)",
                                                  copyright.read_text(errors="replace")))):
                common = Path("/usr/share/common-licenses") / filename
                copy_document(common, target / "debian" / name / "common-licenses" / filename)
    (upstream_target / "manifest.json").write_text(json.dumps(used, indent=2, sort_keys=True) + "\n")
    # Generated code can itself include notices; preserve any actual matching lines
    # in the audit record, separately from the reviewed interface source licenses.
    pattern = re.compile(r"copyright|spdx-license-identifier|licensed under|redistribution and use", re.I)
    by_root = {root: name for name, root in root_by_name.items()}
    for record in inventory:
        record["generated_notice_lines"] = {}
    by_package = {record["name"]: record for record in inventory}
    for path in paths:
        root = next(p for p in path.parents if p in by_root)
        notices = [line for line in path.read_text(errors="replace").splitlines() if pattern.search(line)]
        if notices:
            by_package[by_root[root]]["generated_notice_lines"][str(path.relative_to(root))] = notices
    return inventory


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def validate_elf_architecture(binary, arch):
    # ELF64, little-endian, version 1, e_machine at offset 18.
    machines = {"amd64": 62, "arm64": 183}
    if arch not in machines:
        raise ValueError(f"unsupported architecture: {arch}")
    with binary.open("rb") as file:
        header = file.read(20)
    if (len(header) != 20 or header[:7] != b"\x7fELF\x02\x01\x01"
            or int.from_bytes(header[18:20], "little") != machines[arch]):
        raise ValueError(f"binary ELF architecture does not match {arch}")


def package_candidate(metadata, build, binary, repo, out, distro, arch, image, commit):
    validate_elf_architecture(binary, arch)
    project = next(p for p in metadata["packages"] if p["name"] == "anbai" and not p.get("source"))
    version = project["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError(f"unexpected release version: {version}")
    if distro not in ("jazzy", "lyrical"):
        raise ValueError(f"unsupported ROS distribution: {distro}")
    name = f"anbai-{version}-ros-{distro}-linux-{arch}"
    archive = out / (name + ".tar.gz")
    if archive.exists():
        raise ValueError(f"refusing to overwrite {archive}")
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp) / name
        root.mkdir()
        shutil.copyfile(binary, root / "anbai")
        (root / "anbai").chmod(0o755)
        copy_document(repo / "LICENSE", root / "LICENSE")
        copy_document(repo / "Cargo.lock", root / "Cargo.lock")
        licenses = root / "THIRD_PARTY"
        cargo = copy_cargo_notices(metadata, repo, licenses)
        ros = copy_ros_notices(generated_paths(build), licenses, repo / "packaging/licenses/ros-upstream")
        (root / "README.txt").write_text(
            f"anbai {version} / ROS 2 {distro.title()} / Linux {arch.upper()}\n\n"
            f"Install and source the matching ROS 2 distribution: source /opt/ros/{distro}/setup.bash\n"
            "Run ./anbai --help. ROS shared libraries (including rclcpp) are not included.\n"
            "LICENSE and THIRD_PARTY contain licensing materials.\n"
            "Documentation: https://github.com/teruyamato0731/anbai/tree/v" + version + "/docs\n"
        )
        info = {"version": version, "ros_distribution": distro, "architecture": arch,
                "ros_image": image, "source_commit": commit,
                "executable_sha256": sha256(root / "anbai")}
        (root / "BUILD-INFO.json").write_text(json.dumps(info, indent=2) + "\n")
        manifest = {
            "cargo_dependencies": cargo,
            "generated_ros_interfaces": ros,
            "notice_files": {str(p.relative_to(root)): sha256(p) for p in sorted(licenses.rglob("*"))
                             if p.is_file()},
        }
        (root / "LICENSE-INVENTORY.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
        # The runner retains the verified candidate and audit records.
        shutil.copyfile(root / "LICENSE-INVENTORY.json", out / "license-inventory.json")
        shutil.copyfile(root / "BUILD-INFO.json", out / "build-info.json")
        with tarfile.open(archive, "w:gz") as tar:
            tar.add(root, arcname=name)
    (out / "archive.sha256").write_text(f"{sha256(archive)}  {archive.name}\n")
    return archive


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("metadata", type=Path)
    parser.add_argument("build", type=Path)
    parser.add_argument("binary", type=Path)
    parser.add_argument("repo", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("distro")
    parser.add_argument("arch", choices=("amd64", "arm64"))
    parser.add_argument("image")
    parser.add_argument("commit")
    args = parser.parse_args()
    result = package_candidate(json.loads(args.metadata.read_text()), args.build, args.binary,
                               args.repo, args.out, args.distro, args.arch, args.image, args.commit)
    print(result)


if __name__ == "__main__":
    main()
