<h1 align="center">anbai</h1>

<p align="center">
  Compare and synchronize ROS 2 parameters between YAML and live nodes.
</p>

<p align="center">
  <a href="https://github.com/teruyamato0731/anbai/actions/workflows/ci.yml"><img src="https://github.com/teruyamato0731/anbai/actions/workflows/ci.yml/badge.svg" alt="ROS 2 CI"></a>
  <a href="https://github.com/teruyamato0731/anbai/releases/latest"><img src="https://img.shields.io/github/v/release/teruyamato0731/anbai" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-67ac09.svg" alt="MIT"></a>
</p>

anbai (塩梅) is a file-first ROS 2 parameter tool for interactive tuning. It uses
standard ROS parameter services and the installed ROS YAML parser and rclcpp
parameter-map API, so no companion node is required.

- Inspect YAML and live parameters side by side in a terminal UI.
- Browse multiple files and nodes, find parameter names, compare details, and open the YAML in your editor.
- Apply validated file values to a live node or save live values back to YAML,
  with an explicit preview and confirmation for all parameters or a single parameter.
- Compare and synchronize through CLI commands, or use a read-only dry run.

## Try it

Try the isolated demo without installing ROS 2 or Rust on your host:

```sh
docker run --rm -it --network none --pull always ghcr.io/teruyamato0731/anbai-demo:main-lyrical
```

The demo uses a disposable parameter node and temporary YAML. See the
[demo guide](examples/docker/README.md) for its controls and local builds.

## Usage

Install anbai for ROS 2 Jazzy or Lyrical on Linux AMD64 or ARM64 using the
[installation guide](docs/installation.md).

```sh
anbai tui robot.yaml /robot/controller
anbai compare robot.yaml /robot/controller
anbai apply robot.yaml /robot/controller --dry-run
anbai save robot.yaml /robot/controller --dry-run
```

Apply and Save are explicit operations targeting one file and one exact node.
Anbai never writes automatically. Review the proposed changes, supported YAML
subset, and concurrency limitations before using it with real hardware.

## Documentation

- [Installation and development](docs/installation.md)
- [CLI commands and write semantics](docs/cli.md)
- [Interactive TUI and editor integration](docs/tui.md)
- [Examples](examples/)

## License

MIT — see [LICENSE](LICENSE).
