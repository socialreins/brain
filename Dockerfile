# Base images are pinned by digest (the multi-arch index) so a rebuild runs the same bytes. The tag
# stays in front so Dependabot's docker ecosystem can see the version and bump both.
FROM rust:1.100-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS builder
WORKDIR /src
# Dependencies first, against stub sources: this layer is reused until a manifest or the lock changes.
COPY Cargo.toml Cargo.lock ./
COPY app/Cargo.toml app/Cargo.toml
COPY app/migration/Cargo.toml app/migration/Cargo.toml
COPY crates/core/Cargo.toml crates/core/Cargo.toml
COPY laravel/Cargo.toml laravel/Cargo.toml
RUN mkdir -p app/src/bin app/migration/src crates/core/src laravel/src \
    && echo 'fn main() {}' > app/src/bin/main.rs \
    && echo 'fn main() {}' > laravel/src/main.rs \
    && touch app/src/lib.rs app/migration/src/lib.rs crates/core/src/lib.rs laravel/src/lib.rs \
    && cargo build --release -p socialreins-brain --bin socialreins-brain -p socialreins-brain-laravel --bin brain-laravel
COPY . .
# Newer mtimes than the stub build, so cargo recompiles the workspace crates.
RUN find app crates laravel -name '*.rs' -exec touch {} + \
    && cargo build --release -p socialreins-brain --bin socialreins-brain -p socialreins-brain-laravel --bin brain-laravel

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home brain \
    && mkdir -p /var/lib/brain/media && chown brain /var/lib/brain/media
# Both binaries ship: `brain-laravel` (brain behind the Laravel Rust front router, decision 0049) runs by
# default; `socialreins-brain` (the same code without the front) stays as the rollback, one CMD away.
COPY --from=builder /src/target/release/socialreins-brain /src/target/release/brain-laravel /usr/local/bin/
USER brain
# The commit /version reports in published images (Railway sets RAILWAY_GIT_COMMIT_SHA instead).
ARG GIT_COMMIT
# Post media lives here only while a post publishes; mount a volume to keep it across restarts.
ENV PORT=8080 GIT_COMMIT=$GIT_COMMIT MEDIA_DIR=/var/lib/brain/media
EXPOSE 8080
CMD ["brain-laravel"]
