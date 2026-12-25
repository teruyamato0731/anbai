# Release packaging

These scripts build and validate the Linux AMD64 binary for a matching ROS 2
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
directory. Run on an AMD64 host for native verification. The output contains
the archive, checksums, build information and the third-party inventory.
The release-candidate workflow uploads only the audit records, not binaries.
