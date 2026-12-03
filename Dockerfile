# The board, the CPU, the video chip and the sound chip are portable Rust with **no dependencies**, so
# they build and test inside a plain Rust container. The macOS app cannot: it is Objective-C + Metal.
#
#   docker build -t neogeo-mvs .
#   docker run --rm neogeo-mvs                      # 91 board tests
#   docker run --rm -v "$PWD/roms:/roms" neogeo-mvs \
#       kof98 verify /roms                          # any of the CLI subcommands
#
# Put your own cartridge ROMs (and optionally a `bios/` folder) in the mounted directory; nothing of that
# kind is in the image.
FROM rust:1.83-slim AS build
WORKDIR /src
COPY Cargo.toml ./
COPY crates ./crates
COPY games ./games
# `--offline` is safe: the crate has no dependencies.
RUN cargo test --release --offline \
 && cargo build --release --offline \
 && strip target/release/neogeo-mvs target/release/kof98 target/release/kof97 || true

FROM debian:bookworm-slim
WORKDIR /app
COPY --from=build /src/target/release/neogeo-mvs /src/target/release/kof98 /src/target/release/kof97 /app/
# The 4K CPU path and the WAV/PNG writers are libc-only; nothing else is needed.
ENTRYPOINT ["/app/neogeo-mvs"]
