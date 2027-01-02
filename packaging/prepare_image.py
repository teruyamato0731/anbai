"""Create a minimal carrier-image context from an exact release archive."""
import argparse
import json
import re
import tomllib
from pathlib import Path

from prepare_ci import ARCHITECTURES, DISTRIBUTIONS, digest, verify_release_archive


def prepare_context(repo, archive, checksums, output, version, commit, distro, arch):
    if distro not in DISTRIBUTIONS or arch not in ARCHITECTURES:
        raise ValueError("Unsupported ROS distribution or architecture")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version) or not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("Invalid version or source commit")
    if version != tomllib.loads((repo / "Cargo.toml").read_text())["package"]["version"]:
        raise ValueError("Release version does not match source")
    name = f"anbai-{version}-ros-{distro}-linux-{arch}.tar.gz"
    if archive.name != name:
        raise ValueError("Unexpected archive name")
    raw = archive.read_bytes()
    matches = [line for line in checksums.read_text().splitlines()
               if line.endswith("  " + name)]
    if matches != [f"{digest(raw)}  {name}"]:
        raise ValueError("Missing, duplicate or incorrect archive checksum")
    payload = verify_release_archive(raw, version, commit, distro, arch, repo)
    output.mkdir(parents=False, exist_ok=False)
    (output / "anbai").write_bytes(payload.pop("anbai"))
    (output / "anbai").chmod(0o755)
    for path, data in payload.items():
        target = output / "notices" / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    return json.loads(payload["BUILD-INFO.json"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("checksums", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("version")
    parser.add_argument("commit")
    parser.add_argument("distro", choices=DISTRIBUTIONS)
    parser.add_argument("arch", choices=ARCHITECTURES)
    args = parser.parse_args()
    info = prepare_context(Path(__file__).resolve().parents[1], **vars(args))
    print(json.dumps(info))


if __name__ == "__main__":
    main()
