# Try anbai with only Docker (AMD64)

The private preview image contains ROS 2 Lyrical, a compiled anbai binary,
and a disposable parameter-only node. You do **not** need ROS 2, Rust, or
a checkout on your host. There is no hardware, host file mount, or network
access. The image is not a public release.

After the first successful private preview publication, authenticate to GHCR
with an account allowed to read the package (a classic PAT with only
`read:packages`; see [GitHub's guide](https://docs.github.com/en/packages/working-with-a-github-packages-registry/working-with-the-container-registry)).
Use Docker's interactive login and enter the token at the password prompt;
do not place it on a command line.

```sh
docker login ghcr.io
docker run --rm -it --network none --pull always ghcr.io/teruyamato0731/anbai-demo-preview:lyrical-preview
```

- Use `d` to filter differences and `a` to preview File → ROS (Apply).
- Press `n` to cancel or `y` to confirm. Use `r` to refresh if needed.
- Press `q` to quit; the final disposable YAML is printed. It is unchanged
  after Apply.
- Run the same command again for a fresh demo; press `s` and `y` to test
  ROS → File (Save). The final YAML changes, preserving the comment.

Every run starts fresh and removes its temporary files and node when finished.
No host network or ROS domain is required; do not use `--network host`.

For developers changing the image, build from the repository root:

```sh
bash examples/docker/check.sh
docker run --rm -it --network none anbai-demo
```

GitHub Actions builds and tests the actual runtime image before private
preview publication, using a commit-specific tag as well as the moving
`lyrical-preview` tag. To use an exact tested commit, replace
`lyrical-preview` with `lyrical-<full commit SHA>`. Public visibility and
formal releases are separate decisions.
