# Supplemental upstream licensing material

These files supplement the exact published crates named by their directories.
Cargo metadata declares Apache-2.0 for all three, but their registry
archives lack standalone license texts.

- **rclrs 0.8.0**: original [LICENSE](https://github.com/ros2-rust/ros2_rust/blob/c36e7a3040c3a2e299521591747b23b7e8b62a18/LICENSE)
  and [NOTICE](https://github.com/ros2-rust/ros2_rust/blob/c36e7a3040c3a2e299521591747b23b7e8b62a18/NOTICE)
  from the crate's recorded VCS commit. The published `src/logging.rs`
  includes code adapted from r2r with an Apache-2.0 AND MIT notice:
  [original license](https://github.com/sequenceplanner/r2r/blob/89cec03d07a1496a225751159cbc7bfb529d9dd1/LICENSE)
  is preserved as LICENSE-r2r. The cited
  [rules_ros2 adaptation](https://github.com/mvukov/rules_ros2/pull/371)
  has the same Apache license text as LICENSE at merge commit
  `1d58e9818fa097fc1eddcf15c1311e6dcbb1f05f`.
- **ros-env 0.3.0**: Apache-2.0 as explicitly declared by the published crate
  and its [recorded VCS revision](https://github.com/ros2-rust/ros-env/tree/a4b79552082f8f3437e722643249302a311c6c18).
  No separate license or NOTICE was present in that source tree.
- **rosidl_runtime_rs 0.7.0**: Apache-2.0 declared by the published crate
  (recorded VCS `21def427689fda0156dd4b0dff28d8d0318af03b`).
  NOTICE-source preserves the existing copyright and license header of
  the crate's `src/traits.rs`. The upstream VCS commit was not available
  through the public GitHub endpoint.

For the latter two, LICENSE is the unmodified
[Apache License 2.0 text](https://www.apache.org/licenses/LICENSE-2.0.txt),
not a fabricated project-specific copyright statement.
Supplemental material must be reviewed when any of these versions changes.

## Generated ROS interfaces

Bloom's Debian copyright files for these interfaces point to the upstream
repository rather than containing complete license text. The
`ros-upstream/manifest.json` therefore identifies every reviewed interface
package version in Jazzy and Lyrical, its pinned upstream commit, declared
license, actual upstream license/NOTICE paths, and SHA256 of the preserved
texts. Identical texts are stored once. BSD texts retain their distinct
copyright holders, and the rosbag2 upstream NOTICE is included. The package
builder requires a matching reviewed version and license declaration,
verifies the text hashes, and includes the exact used manifest and texts
in the archive. New interface versions require a new license review.
