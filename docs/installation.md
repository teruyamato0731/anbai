# Installation

## Supported environments

| ROS 2 | Ubuntu | Architecture |
| --- | --- | --- |
| Jazzy | 24.04 (Noble) | AMD64 |
| Lyrical | 26.04 (Resolute) | AMD64 |

CI builds and runs integration tests against the official ROS base images for
both distributions. Build against the ROS distribution in which the binary
will run. ARM64, other ROS 2 distributions and additional middleware
configurations have not been validated.

## Build from source

Use a sourced ROS 2 environment that provides the generated Rust interfaces,
ROS C parser headers and libraries. Install the pinned Rust toolchain listed
in [rust-toolchain.toml](../rust-toolchain.toml) via Rustup and standard C
build tools (for example Ubuntu's `build-essential`).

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
