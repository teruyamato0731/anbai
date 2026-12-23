ARG ROS_IMAGE=ros:lyrical-ros-base-resolute
FROM ${ROS_IMAGE} AS build
RUN apt-get update && apt-get install -y --no-install-recommends build-essential curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain 1.95.0
ENV PATH="/root/.cargo/bin:${PATH}"
WORKDIR /build
COPY Cargo.toml Cargo.lock rust-toolchain.toml build.rs ./
COPY src/ src/
COPY native/ native/
RUN bash -ec 'source "/opt/ros/$ROS_DISTRO/setup.bash"; cargo build --locked --release'

FROM ${ROS_IMAGE}
LABEL org.opencontainers.image.source="https://github.com/teruyamato0731/anbai" \
      org.opencontainers.image.description="Disposable anbai ROS 2 parameter synchronization demo"
COPY --from=build /build/target/release/anbai /usr/local/bin/anbai
COPY examples/demo_node.py examples/robot.yaml /opt/anbai-demo/
COPY --chmod=755 examples/docker/demo.sh /usr/local/bin/anbai-demo
ENV HOME=/tmp
USER 65534:65534
CMD ["/usr/local/bin/anbai-demo"]
