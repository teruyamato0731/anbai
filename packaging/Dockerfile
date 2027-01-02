FROM scratch
ARG VERSION
ARG SOURCE_COMMIT
ARG ROS_DISTRO
LABEL org.opencontainers.image.source="https://github.com/teruyamato0731/anbai" \
      org.opencontainers.image.description="anbai binary carrier (requires matching ROS 2 runtime)" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${SOURCE_COMMIT}" \
      io.github.teruyamato0731.anbai.ros-distro="${ROS_DISTRO}"
COPY --chmod=755 anbai /anbai
COPY notices/ /usr/share/doc/anbai/
