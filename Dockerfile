# syntax=docker/dockerfile:1
# One build, two images: `docker build --target worker` for the Restate
# worker, and the default (last) stage for the API.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p docflow-api -p docflow-worker \
    && cp target/release/docflow-api target/release/docflow-worker /

# Distroless, non-root: no shell or package manager in the runtime images.
FROM gcr.io/distroless/cc-debian12:nonroot AS worker
COPY --from=build /docflow-worker /usr/local/bin/docflow-worker
ENV DOCFLOW_WORKER_BIND_ADDR=0.0.0.0:9080
EXPOSE 9080
USER nonroot
ENTRYPOINT ["/usr/local/bin/docflow-worker"]

FROM gcr.io/distroless/cc-debian12:nonroot AS api
COPY --from=build /docflow-api /usr/local/bin/docflow-api
ENV DOCFLOW_BIND_ADDR=0.0.0.0:8080 DOCFLOW_LOG_FORMAT=json
EXPOSE 8080
USER nonroot
ENTRYPOINT ["/usr/local/bin/docflow-api"]
