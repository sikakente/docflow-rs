# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p docflow-api \
    && cp target/release/docflow-api /docflow-api

# Distroless, non-root: no shell or package manager in the runtime image.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /docflow-api /usr/local/bin/docflow-api
ENV DOCFLOW_BIND_ADDR=0.0.0.0:8080 DOCFLOW_LOG_FORMAT=json
EXPOSE 8080
USER nonroot
ENTRYPOINT ["/usr/local/bin/docflow-api"]
