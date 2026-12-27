# Release packaging

These scripts build and validate the Linux AMD64 or ARM64 binary for a matching ROS 2
distribution. They do not publish a release. The Docker build environment is
shared with ROS integration CI (`.github/ci/Dockerfile`). Supplemental
license and notice texts live in [`licenses/`](licenses/README.md).

From a clean checkout with Docker and Python 3 available:

```sh
out=$(mktemp -d)
bash packaging/build.sh jazzy ros:jazzy-ros-base-noble "$out"
bash packaging/verify.sh "$out"
```

For Lyrical use `lyrical ros:lyrical-ros-base-resolute` with a new empty output
directory. Run on a native AMD64 or ARM64 host; the architecture is detected and verified. The output contains
the archive, checksums, build information and the third-party inventory.
The release-candidate workflow builds both native architectures and uploads each verified candidate archive and audit records as a separate artifact. These candidates are not GitHub Release assets.


## Prepare a release

On a native AMD64 or ARM64 Linux host with Docker, Git, Bash, Python 3.11+ and mise:

```sh
git switch main
git pull --ff-only
mise run release:prepare
```

This builds and tests both distro archives for the local host architecture using the existing scripts and records the
exact commit and checksums. The output directory is
`target/release-packages/v<VERSION>/`, where VERSION is read from Cargo.toml.
An existing directory is not overwritten; if a preparation failed, inspect its
logs and move that directory aside before retrying. No tag or release is made.
Review the release notes and the per-distribution logs before publication.

## Publish the verified archives

The following is the historical AMD64-only v0.1.0 publishing example. For a future release, review all four distro/architecture candidates at the same commit instead. After explicitly approving a release, create a **draft** GitHub
Release targeting the recorded commit. These commands require the GitHub CLI
authenticated with release permissions. Only use them when the tag and the
release do not already exist.

```sh
out=target/release-packages/v0.1.0
commit=$(cat "$out/source-commit")
# Check that this prints no matching tag before creating a draft.
git ls-remote --tags origin refs/tags/v0.1.0
(cd "$out" && sha256sum -c SHA256SUMS) &&
gh release create v0.1.0 --target "$commit" --draft \
  --title v0.1.0 --notes-file "$out/release-notes.md" \
  "$out/anbai-0.1.0-ros-jazzy-linux-amd64.tar.gz" \
  "$out/anbai-0.1.0-ros-lyrical-linux-amd64.tar.gz" \
  "$out/SHA256SUMS"
```

Review the draft in GitHub, including the target commit, notes and all three
assets; publish it only after that review. Download the published assets into
a new directory and compare the checksum file to the locally prepared one:

```sh
download=$(mktemp -d)
gh release download v0.1.0 --dir "$download" \
  --pattern 'anbai-*-linux-amd64.tar.gz' --pattern SHA256SUMS
cmp "$out/SHA256SUMS" "$download/SHA256SUMS" &&
  (cd "$download" && sha256sum -c SHA256SUMS)
```
