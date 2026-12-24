.PHONY: check fmt lint test eval eval-baseline eval-model corrections integration run worker register env up traces guide down

check: fmt lint test eval ## Run everything CI runs

fmt:
	cargo fmt --all -- --check

lint:
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --locked

eval: ## Score the recorded answers and fail below the committed baseline
	cargo run -q --locked -p docflow-eval -- run --baseline fixtures/eval-baseline.json

eval-baseline: ## Accept the current score as the baseline (commit the result)
	cargo run -q --locked -p docflow-eval -- run --write-baseline fixtures/eval-baseline.json

EVAL_ARGS ?=
eval-model: ## Score the model at VLM_BASE_URL and put the results in the README
	cargo run -q --locked -p docflow-eval -- run --extractor vlm --update-readme README.md $(EVAL_ARGS)

corrections: ## Export reviewer corrections as labelled pages in data/corrections
	set -a && . ./.env && set +a && cargo run -q --locked -p docflow-eval -- export-corrections

run: ## Run the API on :8080
	set -a && . ./.env && set +a && cargo run -p docflow-api

worker: ## Run the worker on :9080 (needs a model server, see the README)
	set -a && . ./.env && set +a && cargo run -p docflow-worker

register: ## Register the running worker with Restate
	curl -fsS --retry 10 --retry-connrefused --retry-delay 1 \
		-X POST localhost:9070/deployments -H 'content-type: application/json' \
		-d '{"uri": "http://host.docker.internal:9080", "force": true}'

env: ## Create .env with generated local passwords
	./scripts/make-env.sh

up: ## Start Postgres, MinIO and Restate, and create the bucket
	docker compose up -d --wait
	set -a && . ./.env && set +a && cargo run -q -p docflow-store --example create_bucket

integration: ## Run the Postgres, MinIO and Restate tests (needs `make up` and .env)
	set -a && . ./.env && set +a && WORKER_HOST=host.docker.internal cargo test --locked -- --ignored

traces: ## Start Jaeger; then set OTEL_EXPORTER_OTLP_ENDPOINT in .env
	docker compose --profile observability up -d jaeger
	@echo "Set OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318 in .env and restart the API and worker."
	@echo "Traces: http://localhost:16686"

guide: ## Rebuild docs/guide/index.html from the committed code
	python3 scripts/build-guide.py

down:
	docker compose --profile observability down
