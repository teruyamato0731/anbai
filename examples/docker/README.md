# Docker demo (AMD64)

Try anbai with ROS 2 Lyrical and a disposable parameter node, without
installing ROS 2 or Rust on your host.

Authenticate to the private GHCR package
([GitHub documentation](https://docs.github.com/en/packages/working-with-a-github-packages-registry/working-with-the-container-registry)):

```sh
docker login ghcr.io
docker run --rm -it --network none --pull always ghcr.io/teruyamato0731/anbai-demo:main-lyrical
```

| Key | Action |
| --- | --- |
| `d` | Toggle differences |
| `a` | Apply YAML values to the node |
| `s` | Save node values to YAML |
| `y` / `n` | Confirm / cancel a proposed change |
| `r` | Refresh |
| `q` | Quit |

The demo starts with fresh temporary files and prints the final YAML on exit.
No host mounts or ROS network access are required.

To run an exact commit, use the tag `sha-<full commit SHA>-lyrical`.

## Build locally

```sh
bash examples/docker/check.sh
docker run --rm -it --network none anbai-demo
```
