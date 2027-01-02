# Release packaging

These scripts build and validate the Linux AMD64 or ARM64 binary for a matching ROS 2
distribution. They do not publish a release. The Docker build environment is
shared with ROS integration CI (`.github/ci/Dockerfile`). Supplemental
license and notice texts live in [`licenses/`](licenses/README.md).
The executable dynamically links the installed ROS libraries, including
rclcpp, rather than bundling their shared objects. The release should be
checked in the matching unmodified ROS base image.

From a clean checkout with Docker and Python 3 available:

```sh
out=$(mktemp -d)
bash packaging/build.sh jazzy ros:jazzy-ros-base-noble "$out"
bash packaging/verify.sh "$out"
```

For Lyrical use `lyrical ros:lyrical-ros-base-resolute` with a new empty output
directory. Run on a native AMD64 or ARM64 host; the architecture is detected and verified. The output contains
the archive, checksums, build information and the third-party inventory.
The release-candidate workflow builds both native architectures, checks a scratch binary carrier and downstream ROS image using the same archive, and uploads each verified candidate archive and audit records as a separate artifact. These candidates are not GitHub Release assets.


## Prepare a release

From clean, up-to-date main, run the release candidate workflow once for the
source commit to release. This is deliberately on demand, rather than
building four release archives on every push to main.

```sh
git switch main
git pull --ff-only
gh workflow run release-check.yml --ref main
gh run list --workflow release-check.yml --branch main --commit "$(git rev-parse HEAD)"
```

After the run completes successfully, use its run ID:

```sh
gh run watch RUN_ID --exit-status
mise run release:prepare -- RUN_ID
```

The preparation requires Git, authenticated GitHub CLI, Python 3.11+, and mise.
Docker, Rust, and a native ARM64 machine are not needed locally. The script
accepts only a successful main push or workflow dispatch for the exact source
commit, never pull-request artifacts. It downloads all four CI ZIPs and
verifies their recorded SHA-256 digests, internal archive/build manifests,
executable hashes and ELF architectures, and every packaged license notice.
The four original tar.gz files remain byte-for-byte unchanged (no local rebuild).

The output directory is `target/release-packages/v<VERSION>/`. It contains
the four archives, SHA256SUMS, source-commit, release-notes.md, source-run.json,
and per-artifact audit records. Review those records and the CI logs. An
existing preparation is never overwritten. No tag or release is created.
Artifacts expire after 14 days; run the workflow again if necessary.

For local native development or diagnostic packaging, the previous script is
still available as `bash packaging/prepare.sh` (Docker required; local host
architecture only).

## Publish the verified archives

After explicitly approving a release, create a **draft** GitHub Release
targeting the recorded source commit. These commands require the GitHub CLI
authenticated with release permissions. Only use them for a new version
when the tag and release do not already exist; replace VERSION with the
prepared stable version.

```sh
out=target/release-packages/vVERSION
commit=$(cat "$out/source-commit")
tag=$(basename "$out")
existing=$(git ls-remote --tags origin "refs/tags/$tag") &&
test -z "$existing" &&
(cd "$out" && sha256sum -c SHA256SUMS) &&
gh release create "$tag" --target "$commit" --draft \
  --title "$tag" --notes-file "$out/release-notes.md" \
  "$out"/*.tar.gz "$out/SHA256SUMS"
```

Review the draft in GitHub, including the target commit, notes and all five
assets; publish it only after that review. Download the published assets into
a new directory and compare the checksum file to the locally prepared one:

```sh
download=$(mktemp -d)
gh release download "$tag" --dir "$download" \
  --pattern 'anbai-*-linux-*.tar.gz' --pattern SHA256SUMS
cmp "$out/SHA256SUMS" "$download/SHA256SUMS" &&
  (cd "$download" && sha256sum -c SHA256SUMS)
```


## Publish the binary carrier images

The carrier is a separate distribution format, not the disposable demo or a ROS runtime.
It contains the exact release executable at `/anbai` and the original archive's
license, third-party notices and build records at `/usr/share/doc/anbai/`, with
no shell, ROS libraries or package manager.

After publishing and verifying the GitHub Release archives, explicitly run:

```sh
gh workflow run binary-image.yml --ref main -f tag=vVERSION
```

The workflow accepts a published stable release only. It checks out the release
tag's commit, downloads the four published archives and SHA256SUMS, verifies
each archive's source, binary, architecture and notices, then builds and tests
the carrier on both native architectures. It publishes the exact tested
architecture images and creates one two-platform manifest per ROS distribution.
It does not recompile the release binary, create a GitHub Release, or publish a
floating latest tag. Review the first package's GHCR visibility and verify anonymous
pulls before announcing these images. The tags are `vVERSION-jazzy` and
`vVERSION-lyrical`. Do not republish an existing version with modified release assets.
