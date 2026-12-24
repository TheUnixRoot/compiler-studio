# syntax=docker/dockerfile:1

# --- Compilación -------------------------------------------------------------
FROM rust:1-slim-bookworm AS builder
WORKDIR /src

# Primero solo los manifiestos, con fuentes vacías: las dependencias quedan en su
# propia capa y no se recompilan mientras no cambie Cargo.lock.
COPY Cargo.toml Cargo.lock ./
COPY crates/compiler-core/Cargo.toml crates/compiler-core/
COPY crates/compiler-server/Cargo.toml crates/compiler-server/
RUN mkdir -p crates/compiler-core/src crates/compiler-server/src \
    && touch crates/compiler-core/src/lib.rs crates/compiler-server/src/lib.rs \
    && echo 'fn main() {}' > crates/compiler-server/src/main.rs \
    && cargo build --release --locked

COPY crates crates
COPY web web
# COPY conserva las fechas del contexto: sin este touch, cargo podría dar por
# buenos los objetos compilados a partir de las fuentes vacías.
RUN find crates web -type f -exec touch {} + \
    && cargo build --release --locked

# --- Ejecución ---------------------------------------------------------------
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=builder /src/target/release/compiler-studio /usr/local/bin/compiler-studio
USER nonroot
EXPOSE 8080
# La imagen no tiene shell ni curl: el propio binario consulta /api/health.
HEALTHCHECK --interval=30s --timeout=3s --start-period=2s --retries=3 \
    CMD ["/usr/local/bin/compiler-studio", "healthcheck", "--port", "8080"]
ENTRYPOINT ["/usr/local/bin/compiler-studio"]
CMD ["serve", "--host", "0.0.0.0", "--port", "8080"]
