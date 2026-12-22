# syntax=docker/dockerfile:1.7
# Holds no models and no secrets: models download into /data on the first start, settings come from .env through compose.

ARG RUST_VERSION=1.98
ARG DEBIAN_RELEASE=trixie

# ---------------------------------------------------------------- build ----
# cargo-chef compiles the dependencies in a layer of their own: CI's cache keeps layers, not `--mount=type=cache` folders.
FROM rust:${RUST_VERSION}-${DEBIAN_RELEASE} AS chef

# cmake builds transcribe.cpp; libvulkan-dev, glslc and spirv-headers are its Vulkan backend; libopus-dev is songbird's codec.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      cmake pkg-config libopus-dev libvulkan-dev glslc spirv-headers \
 && rm -rf /var/lib/apt/lists/*

ARG CARGO_CHEF_VERSION=0.1.78
RUN cargo install cargo-chef --locked --version ${CARGO_CHEF_VERSION}
WORKDIR /src

# The recipe is the dependency graph without the code, so a code-only edit keeps the layer below cached.
FROM chef AS plan
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build

# SOURCE_DATE_EPOCH stops ggml tuning itself for the build machine, which crashes older CPUs; PORTABLE=0 is for a CPU-only box you build on.
ARG PORTABLE=1

COPY --from=plan /src/recipe.json recipe.json
RUN if [ "$PORTABLE" = "1" ]; then export SOURCE_DATE_EPOCH=0; fi \
 && cargo chef cook --release --locked --recipe-path recipe.json

COPY . .
# The commit `/version` reports; declared after the cook so a new commit does not rebuild the dependencies.
ARG GIT_SHA=
# The same SOURCE_DATE_EPOCH as the cook, or ggml is built again.
RUN if [ "$PORTABLE" = "1" ]; then export SOURCE_DATE_EPOCH=0; fi \
 && cargo build --release --locked \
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

COPY --from=tools /usr/local/bin/deno /usr/local/bin/yt-dlp /usr/local/bin/

COPY --from=build /usr/local/bin/shamash /usr/local/bin/shamash
COPY --chmod=0755 docker/entrypoint.sh /usr/local/bin/entrypoint.sh

# Everything that must survive a restart lives under /data: the models, the song cache and the song memory.
ENV HF_HOME=/data/models \
    XDG_CACHE_HOME=/data/cache \
    LIBRARY_PATH=/data/library.json
WORKDIR /data
VOLUME ["/data"]

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
CMD ["shamash"]
