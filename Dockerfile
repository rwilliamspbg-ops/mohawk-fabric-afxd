# syntax=docker/dockerfile:1

# Build stage: compile the release binary with the MSRV toolchain and the
# committed Cargo.lock. No network access is needed beyond crates.io.
FROM rust:1.82-slim-bookworm AS build

WORKDIR /build

COPY . .

RUN cargo build --release --locked

# Runtime stage: minimal Debian image with a dedicated unprivileged user and a
# private runtime directory for the Unix socket.
FROM debian:bookworm-slim AS runtime

RUN groupadd --system --gid 1001 afxd \
 && useradd --system --uid 1001 --gid afxd --no-create-home --shell /usr/sbin/nologin afxd \
 && mkdir -p /run/mohawk-fabric-afxd \
 && chown afxd:afxd /run/mohawk-fabric-afxd \
 && chmod 0750 /run/mohawk-fabric-afxd

COPY --from=build /build/target/release/mohawk-fabric-afxd /usr/local/bin/mohawk-fabric-afxd

USER afxd
ENV XDG_RUNTIME_DIR=/run/mohawk-fabric-afxd
ENTRYPOINT ["/usr/local/bin/mohawk-fabric-afxd"]
