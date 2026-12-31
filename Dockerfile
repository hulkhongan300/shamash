# syntax=docker/dockerfile:1.7
# Holds no models and no secrets: models download into /data on the first start, settings come from .env through compose.

ARG RUST_VERSION=1.98
ARG DEBIAN_RELEASE=trixie

# ---------------------------------------------------------------- build ----
FROM rust:${RUST_VERSION}-${DEBIAN_RELEASE} AS build

# cmake builds transcribe.cpp; libvulkan-dev, glslc and spirv-headers are its Vulkan backend; libopus-dev is songbird's codec.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      cmake pkg-config libopus-dev libvulkan-dev glslc spirv-headers \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src

# A fixed AVX2 build: left alone, ggml tunes itself for the build machine and crashes on others. Set it empty to build for this machine only.
ARG TRANSCRIBE_CMAKE_ARGS=-DGGML_NATIVE=OFF

# Stub sources, so the dependencies get a layer only these two files can invalidate: CI's cache keeps layers, not `--mount=type=cache` folders.
COPY Cargo.toml Cargo.lock ./
# `cargo clean` is what keeps the stub out of the image: cargo takes sources older than the stub's build for already built.
RUN mkdir src && touch src/lib.rs && echo 'fn main() {}' > src/main.rs \
 && cargo build --release --locked \
 && cargo clean --release --locked -p shamash \
 && rm -rf src target/release/build/transcribe-cpp-sys-*/out/build

COPY . .
# The commit `/version` reports; declared after the dependencies so a new commit does not rebuild the dependencies.
ARG GIT_SHA=
RUN cargo build --release --locked \
 && cp target/release/shamash /usr/local/bin/shamash

# ---------------------------------------------------------------- tools ----
# Fetched in a stage of their own, so curl and unzip stay out of the image.
FROM debian:${DEBIAN_RELEASE}-slim AS tools
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl unzip \
 && rm -rf /var/lib/apt/lists/*

# yt-dlp solves YouTube's JavaScript challenges with deno; Debian's Node.js is too old for it, and without a runtime formats go missing.
ARG DENO_VERSION=2.9.8
RUN curl -fsSL -o /tmp/deno.zip \
      "https://github.com/denoland/deno/releases/download/v${DENO_VERSION}/deno-x86_64-unknown-linux-gnu.zip" \
 && unzip -q /tmp/deno.zip -d /usr/local/bin \
 && chmod 0755 /usr/local/bin/deno

# The standalone build bundles its Python; pinned so the image builds the same way twice, and updated at every start by the entrypoint.
ARG YTDLP_VERSION=2026.10.26
RUN curl -fsSL -o /usr/local/bin/yt-dlp \
      "https://github.com/yt-dlp/yt-dlp/releases/download/${YTDLP_VERSION}/yt-dlp_linux" \
 && chmod 0755 /usr/local/bin/yt-dlp

# -------------------------------------------------------------- runtime ----
FROM debian:${DEBIAN_RELEASE}-slim

# ffmpeg is for yt-dlp's fixups, libopus0 the voice codec, mesa-vulkan-drivers the AMD and Intel drivers; NVIDIA's comes from its container toolkit.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates ffmpeg libopus0 libvulkan1 mesa-vulkan-drivers \
 && rm -rf /var/lib/apt/lists/* \
 # Lavapipe is Vulkan on the CPU: with no GPU it would be picked as one, and is slower than ggml's own CPU backend.
 && rm -f /usr/share/vulkan/icd.d/lvp_icd*.json

# `--link` and the binary last: a new binary then builds and pushes without unpacking the layers under it.
COPY --link --from=tools /usr/local/bin/deno /usr/local/bin/yt-dlp /usr/local/bin/
COPY --link --chmod=0755 docker/entrypoint.sh /usr/local/bin/entrypoint.sh

# Everything that must survive a restart lives under /data: the models, the song cache and the song memory.
ENV HF_HOME=/data/models \
    XDG_CACHE_HOME=/data/cache \
    LIBRARY_PATH=/data/library.json
WORKDIR /data
VOLUME ["/data"]
COPY --link --from=build /usr/local/bin/shamash /usr/local/bin/shamash

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
CMD ["shamash"]
