# Installation

## Supported environments

| ROS 2 | Ubuntu | Architecture |
| --- | --- | --- |
| Jazzy | 24.04 (Noble) | AMD64, ARM64 |
| Lyrical | 26.04 (Resolute) | AMD64, ARM64 |

CI builds and runs integration tests on AMD64 and ARM64 against the official ROS base images for both distributions. The v0.2.0 release targets both architectures; the older v0.1.0 release has AMD64 archives only. Build against the ROS distribution in which the binary will run. Other ROS 2 distributions and additional middleware configurations have not been validated.

## Install a release binary

Download the archive for your installed ROS 2 distribution from
[GitHub Releases](https://github.com/teruyamato0731/anbai/releases).
The binary uses the shared libraries of that ROS distribution; install and
source the matching ROS environment first. Minimal installations must provide
rclcpp as well as the ROS C libraries. The official ROS base images already
include rclcpp. Rust is not required.

For v0.2.0 on Jazzy (change `distro` to `lyrical` for Lyrical and
`arch` to `arm64` on ARM64), use a fresh
download directory and verify the archive before extracting:

```sh
version=0.2.0
distro=jazzy
arch=amd64
archive="anbai-$version-ros-$distro-linux-$arch.tar.gz"
base="https://github.com/teruyamato0731/anbai/releases/download/v$version"
cd "$(mktemp -d)"
curl -fLO "$base/$archive"
curl -fLO "$base/SHA256SUMS"
sha256sum --ignore-missing -c SHA256SUMS && tar -xzf "$archive"
cd "${archive%.tar.gz}"
source "/opt/ros/$distro/setup.bash"
./anbai --help
install -Dm755 anbai "$HOME/.local/bin/anbai"
```

Make sure `$HOME/.local/bin` is on your PATH. Source the matching ROS
environment before running anbai. Keep the downloaded archive or its
extracted `LICENSE` and `THIRD_PARTY/` materials for reference.

## Use the binary carrier in a Docker build

The versioned binary carrier (starting with releases that publish it) is intended
for copying anbai into your existing ROS 2 image. It is **not** a runnable
container: it contains no shell or ROS shared libraries. Select the same ROS
distribution on both stages and use a matching Ubuntu/ROS runtime. For example,
once v0.3.0's carrier is published:

```dockerfile
FROM ghcr.io/teruyamato0731/anbai:v0.3.0-jazzy AS anbai
FROM ros:jazzy-ros-base-noble
COPY --from=anbai /anbai /usr/local/bin/anbai
COPY --from=anbai /usr/share/doc/anbai/ /usr/share/doc/anbai/
```

For Lyrical, use the `-lyrical` carrier tag and `ros:lyrical-ros-base-resolute`.
Both carrier tags select the matching AMD64 or ARM64 binary automatically.
Source the matching ROS environment before running anbai, and keep the
license and notices with the installed binary. See the [release packaging guide](../packaging/README.md)
for the verification and publication process.

## Build from source

Use a sourced ROS 2 environment that provides the generated Rust interfaces,
ROS C parser and rclcpp headers and libraries. Install the pinned Rust toolchain
listed in [rust-toolchain.toml](../rust-toolchain.toml) via Rustup, C/C++ build
tools and CMake (for example Ubuntu's `build-essential` and `cmake`).

```sh
git clone https://github.com/teruyamato0731/anbai.git
cd anbai
source /opt/ros/jazzy/setup.bash  # or /opt/ros/lyrical/setup.bash
cargo build --locked --release
./target/release/anbai --help
```

For use from any directory, install the same binary into your local PATH:

```sh
install -Dm755 target/release/anbai "$HOME/.local/bin/anbai"
```

Make sure `$HOME/.local/bin` is on your PATH. Source the matching ROS
environment before starting anbai. Use the ROS domain and discovery
configuration intended for your system.

For a debug build, use `cargo build --locked` and `target/debug/anbai`.
The [native example](../examples/README.md) uses the debug build.

## Docker demo

Try the [disposable demo](../examples/docker/README.md) without host ROS or
Rust. It is not a general-purpose runtime for connecting to real ROS systems.

## Development

Use the pinned Rust toolchain's formatter (`cargo fmt --all`) and run
`cargo test --locked` from the sourced ROS environment. CI also checks
formatting and exercises each command against isolated ROS fixture nodes.
With Docker and mise, `mise run demo` builds and starts the local demo;
`mise run demo:check` runs its automated tests.
