# Base images are pinned by digest (the multi-arch index) so a rebuild runs the same bytes. The tag
# stays in front so Dependabot's docker ecosystem can see the version and bump both.
FROM rust:1.100-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS builder
WORKDIR /src
# Dependencies first, against stub sources: this layer is reused until a manifest or the lock changes.
COPY Cargo.toml Cargo.lock ./
COPY app/Cargo.toml app/Cargo.toml
COPY crates/core/Cargo.toml crates/core/Cargo.toml
RUN mkdir -p app/src crates/core/src \
    && echo 'fn main() {}' > app/src/main.rs \
    && touch app/src/lib.rs crates/core/src/lib.rs \
    && cargo build --release -p socialreins-brain --bin brain-laravel
COPY . .
# Newer mtimes than the stub build, so cargo recompiles the workspace crates.
RUN find app crates -name '*.rs' -exec touch {} + \
    && cargo build --release -p socialreins-brain --bin brain-laravel

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home brain \
    && mkdir -p /var/lib/brain/media && chown brain /var/lib/brain/media
# The one binary: brain on the Laravel Rust router (decision 0049).
COPY --from=builder /src/target/release/brain-laravel /usr/local/bin/
USER brain
# The commit /version reports in published images (Railway sets RAILWAY_GIT_COMMIT_SHA instead).
ARG GIT_COMMIT
# The release tag /version reports (vX.Y.Z in a release image, empty otherwise, which reports dev).
ARG APP_VERSION
# Post media and uploads live here: uploads stay while a draft, scheduled or queued post names them,
# so mount a volume to keep them across restarts and upgrades.
ENV PORT=8080 GIT_COMMIT=$GIT_COMMIT APP_VERSION=$APP_VERSION MEDIA_DIR=/var/lib/brain/media
EXPOSE 8080
CMD ["brain-laravel"]
