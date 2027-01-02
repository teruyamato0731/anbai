"""Prepare the four verified release archives from one successful main CI run."""
import argparse
import hashlib
import io
import json
import re
import subprocess
import tarfile
import tomllib
import zipfile
from pathlib import Path

REPOSITORY = "teruyamato0731/anbai"
WORKFLOW = ".github/workflows/release-check.yml"
DISTRIBUTIONS = ("jazzy", "lyrical")
ARCHITECTURES = ("amd64", "arm64")
AUDIT_FILES = {
    "archive.sha256", "binary.sha256", "build-info.json",
    "license-inventory.json", "ros-image",
}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def git(repo, *args):
    return subprocess.check_output(("git", *args), cwd=repo, text=True).strip()


def gh(repo, endpoint):
    return subprocess.check_output(("gh", "api", endpoint), cwd=repo)


def artifact_name(distro, arch):
    return f"anbai-release-candidate-{distro}-{arch}"


def validate_run(run, commit):
    expected = {
        "path": WORKFLOW,
        "head_branch": "main",
        "head_sha": commit,
        "status": "completed",
        "conclusion": "success",
    }
    if any(run.get(key) != value for key, value in expected.items()):
        raise ValueError("Expected successful release candidate workflow for this main commit")
    if run.get("event") not in ("workflow_dispatch", "push"):
        raise ValueError("PR artifacts cannot be used for publication")
    for key in ("repository", "head_repository"):
        if (run.get(key) or {}).get("full_name") != REPOSITORY:
            raise ValueError("Workflow repository mismatch")


def validate_artifacts(response):
    expected = {artifact_name(d, a) for d in DISTRIBUTIONS for a in ARCHITECTURES}
    artifacts = response["artifacts"]
    if response["total_count"] != len(expected) or len(artifacts) != len(expected):
        raise ValueError("Expected exactly four release candidate artifacts")
    by_name = {a["name"]: a for a in artifacts}
    if set(by_name) != expected or len({a["id"] for a in artifacts}) != len(expected):
        raise ValueError("Incorrect or duplicate artifact identities")
    for artifact in artifacts:
        if artifact.get("expired") is not False or not re.fullmatch(
            r"sha256:[0-9a-f]{64}", artifact.get("digest") or ""
        ):
            raise ValueError(f"Missing, expired or unverifiable artifact: {artifact['name']}")
    return by_name


def verify_checksum(checksum, name, data):
    if checksum.decode().strip() != f"{digest(data)}  {name}":
        raise ValueError(f"Checksum mismatch: {name}")


def verify_candidate(data, artifact, version, commit, distro, arch, repo):
    """Inspect ZIP/TAR without extracting or executing untrusted archive members."""
    if "sha256:" + digest(data) != artifact["digest"]:
        raise ValueError(f"Artifact ZIP digest mismatch: {artifact['name']}")
    root = f"anbai-{version}-ros-{distro}-linux-{arch}"
    archive_name = root + ".tar.gz"
    expected = AUDIT_FILES | {archive_name}
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        names = z.namelist()
        if set(names) != expected or len(names) != len(expected):
            raise ValueError("Candidate ZIP members differ from the expected files")
        files = {name: z.read(name) for name in names}
    archive = files[archive_name]
    verify_checksum(files["archive.sha256"], archive_name, archive)
    info = json.loads(files["build-info.json"])
    identity = {"version": version, "source_commit": commit,
                "ros_distribution": distro, "architecture": arch}
    if any(info.get(key) != value for key, value in identity.items()):
        raise ValueError(f"Candidate build identity mismatch: {root}")
    image = files["ros-image"].decode().strip()
    if image != info.get("ros_image") or not re.fullmatch(
        r"(?:docker.io/library/)?ros@sha256:[0-9a-f]{64}", image
    ):
        raise ValueError(f"Candidate ROS image mismatch: {root}")

    verify_release_archive(archive, version, commit, distro, arch, repo, audit=files)
    return archive_name, files



def verify_release_archive(archive, version, commit, distro, arch, repo, *, audit=None):
    """Verify release contents and return only validated regular files."""
    root = f"anbai-{version}-ros-{distro}-linux-{arch}"
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
        members = tar.getmembers()
        names = [member.name for member in members]
        if len(set(names)) != len(names):
            raise ValueError("Duplicate TAR members")
        for member in members:
            parts = member.name.split("/")
            if parts[0] != root or any(part in ("", ".", "..") for part in parts):
                raise ValueError("Unexpected TAR path")
            if not (member.isdir() or member.isfile()):
                raise ValueError("Unexpected TAR member type")
        entries = {m.name[len(root) + 1:]: m for m in members if m.isfile()}

        def content(name):
            member = entries.get(name)
            if member is None:
                raise ValueError(f"Missing package file: {name}")
            return tar.extractfile(member).read()

        payload = {name: content(name) for name in entries}
        if audit is not None:
            if payload["BUILD-INFO.json"] != audit["build-info.json"]:
                raise ValueError("Internal build-info differs from audit record")
            if payload["LICENSE-INVENTORY.json"] != audit["license-inventory.json"]:
                raise ValueError("Internal license inventory differs from audit record")
        info = json.loads(content("BUILD-INFO.json"))
        identity = {"version": version, "source_commit": commit,
                    "ros_distribution": distro, "architecture": arch}
        if any(info.get(key) != value for key, value in identity.items()):
            raise ValueError(f"Candidate build identity mismatch: {root}")
        if not re.fullmatch(r"(?:docker.io/library/)?ros@sha256:[0-9a-f]{64}", info.get("ros_image") or ""):
            raise ValueError(f"Candidate ROS image mismatch: {root}")
        for name in ("LICENSE", "Cargo.lock"):
            if content(name) != (repo / name).read_bytes():
                raise ValueError(f"Package {name} does not match main")
        if not content("README.txt"):
            raise ValueError("Empty package README")
        binary = content("anbai")
        expected_machine = {"amd64": 62, "arm64": 183}[arch]
        if (binary[:7] != b"\x7fELF\x02\x01\x01" or len(binary) < 20
                or int.from_bytes(binary[18:20], "little") != expected_machine
                or entries["anbai"].mode & 0o111 == 0):
            raise ValueError("Package executable architecture or mode mismatch")
        if digest(binary) != info.get("executable_sha256"):
            raise ValueError("Package executable digest mismatch")
        if audit is not None:
            verify_checksum(audit["binary.sha256"], "anbai", binary)
        inventory = json.loads(content("LICENSE-INVENTORY.json"))
        notices = inventory["notice_files"]
        if not notices or not inventory["cargo_dependencies"] or not inventory["generated_ros_interfaces"]:
            raise ValueError("Missing dependency licensing inventory")
        base_files = {"anbai", "LICENSE", "Cargo.lock", "README.txt",
                      "BUILD-INFO.json", "LICENSE-INVENTORY.json"}
        if set(entries) != base_files | set(notices) or any(
            not name.startswith("THIRD_PARTY/") for name in notices
        ):
            raise ValueError("Missing or unexpected package notice files")
        for name, value in notices.items():
            if digest(content(name)) != value:
                raise ValueError(f"Notice checksum mismatch: {name}")
    return payload

def prepare(repo, run_id):
    if git(repo, "branch", "--show-current") != "main" or git(repo, "status", "--porcelain"):
        raise ValueError("Release preparation requires a clean main checkout")
    git(repo, "fetch", "origin", "main")
    commit = git(repo, "rev-parse", "HEAD")
    if commit != git(repo, "rev-parse", "FETCH_HEAD"):
        raise ValueError("Local main must match fetched origin/main")
    with (repo / "Cargo.toml").open("rb") as f:
        version = tomllib.load(f)["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Expected a stable release version")
    notes = repo / "packaging" / "release-notes" / f"v{version}.md"
    if not notes.is_file():
        raise ValueError(f"Missing release notes: {notes}")
    out = repo / "target" / "release-packages" / f"v{version}"
    if out.exists():
        raise ValueError(f"Refusing to overwrite {out}")

    endpoint = f"repos/{REPOSITORY}/actions/runs/{run_id}"
    run = json.loads(gh(repo, endpoint))
    if run.get("id") != run_id:
        raise ValueError("Workflow run ID mismatch")
    validate_run(run, commit)
    artifacts = validate_artifacts(json.loads(gh(repo, endpoint + "/artifacts?per_page=100")))
    verified = []
    for distro in DISTRIBUTIONS:
        for arch in ARCHITECTURES:
            artifact = artifacts[artifact_name(distro, arch)]
            data = gh(repo, f"repos/{REPOSITORY}/actions/artifacts/{artifact['id']}/zip")
            archive_name, files = verify_candidate(data, artifact, version, commit, distro, arch, repo)
            verified.append((artifact, archive_name, files))
            print(f"{archive_name}: OK")

    # Only write the release output after every candidate passes verification.
    if git(repo, "rev-parse", "HEAD") != commit or git(repo, "status", "--porcelain"):
        raise ValueError("Checkout changed during preparation")
    out.mkdir(parents=True, exist_ok=False)
    checksums = []
    for artifact, archive_name, files in verified:
        archive = files[archive_name]
        (out / archive_name).write_bytes(archive)
        checksums.append(f"{digest(archive)}  {archive_name}\n")
        audit = out / "audit" / artifact["name"]
        audit.mkdir(parents=True)
        for name in sorted(AUDIT_FILES):
            (audit / name).write_bytes(files[name])
    (out / "SHA256SUMS").write_text("".join(checksums))
    (out / "source-commit").write_text(commit + "\n")
    (out / "release-notes.md").write_bytes(notes.read_bytes())
    (out / "source-run.json").write_text(json.dumps({
        "repository": REPOSITORY, "workflow": WORKFLOW, "run_id": run_id,
        "run_attempt": run["run_attempt"], "source_commit": commit,
        "artifacts": [{k: artifact[k] for k in ("id", "name", "digest")}
                      for artifact, _, _ in verified],
    }, indent=2) + "\n")
    print(f"Prepared v{version} from {commit}\nAssets and notes: {out}\nNo tag or release was created.")
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run_id", type=int, help="Successful release-check workflow run on main")
    args = parser.parse_args()
    if args.run_id <= 0:
        parser.error("run_id must be positive")
    try:
        prepare(Path(__file__).resolve().parents[1], args.run_id)
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError, tarfile.TarError,
            zipfile.BadZipFile) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
